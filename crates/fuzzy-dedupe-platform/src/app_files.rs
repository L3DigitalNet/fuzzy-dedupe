// SPDX-FileCopyrightText: 2026 L3Digital LLC
// SPDX-License-Identifier: GPL-3.0-only

//! The app-owned writer (C-07, C-09): the only place in the workspace that
//! creates directories, creates files or renames, and only inside the
//! application's own [`AppDirs`] configuration and state directories.
//!
//! Callers are the preferences store (`preferences.toml`, DR-009) and the
//! daily log writer ([`crate::log_writer`]), which appends to the day's log
//! file through `AppFiles::open_append`. Reading is not a C-09 route, but
//! [`AppFiles::read_bounded`] applies the same confinement to reads of the
//! app's own files: `std::fs::read` follows a link at the name, blocks on a
//! FIFO and reads a device such as `/dev/zero` until memory runs out.
//!
//! Confinement policy (owner decision 2026-11-23, "trust the root, no links
//! below"):
//!
//! - **Trusted:** the XDG base directories and the two app roots
//!   (`<config>/fuzzy-dedupe`, `<state>/fuzzy-dedupe`) are the user's own
//!   configuration and may be symbolic links, so dotfile managers such as
//!   GNU Stow keep working. A root is created with `create_dir_all`, which
//!   follows such links.
//! - **Below a root, no link is followed.** A target must first pass a
//!   lexical check: an absolute path with no `.` or `..` component, strictly
//!   below a root, so no spelling of the path can climb out. Then every
//!   directory component under the root, and the target file itself, is
//!   inspected with `symlink_metadata` (which describes the entry, never what
//!   it points to) immediately before each create, write and rename. A link
//!   or wrong file type there is refused with [`AppFileError::UnsafePath`]
//!   and nothing further is created or written. The temporary file and its
//!   rename stay in that one checked parent directory.
//! - **The temporary file is new by construction.** It is opened with
//!   `create_new` (`O_CREAT | O_EXCL`), which fails on any existing entry,
//!   a dangling symbolic link included, so the open itself is the no-follow
//!   guarantee for it. The bytes are then written through that handle, never
//!   by path, and the path is re-checked no-follow before the rename.
//! - **An existing file is used only when it is plain:** a regular file by
//!   its own type with exactly one hard link. A second link means another
//!   name, possibly outside the app directory, shares the data, so appending
//!   to or reading it would act on that other file too. After the open, the
//!   handle's own metadata is checked again and, on Unix, must name the same
//!   device and inode the path check saw. The link count and identity are
//!   Unix-only checks: stable `std` exposes neither on Windows, where only
//!   the file type is checked.
//!
//! Threat model: these checks stop a link that is already in place, such as
//! one left by another tool or a restored backup. They do not stop another
//! process running as the same user from swapping a checked directory for a
//! link between the check and the operation. That is out of scope: such a
//! process can already modify these files, and the user's own files,
//! directly. Closing the race would need operations anchored on directory
//! handles (`openat` and `renameat`), which `std` lacks and no approved spec
//! §8.3 crate provides.
//!
//! C-09 allowlists this file for the write, create, open and rename entries
//! only; each function that reaches one carries its own item-level
//! `expect`, so an entry used anywhere else in the file fails Clippy. The
//! writer's own temporary files are removed by `log_retention.rs`, which
//! C-09 lets delete, through two crate-private functions that accept only
//! names in the writer's temporary-file pattern.

use std::ffi::OsString;
use std::io::{self, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, SystemTime};

use crate::dirs::AppDirs;

/// Age past which [`AppFiles::write_atomic`] removes a leftover temporary
/// file of the target it writes. A write holds its temporary file for the
/// time one `fsync` takes, so anything this old was left by a write that
/// crashed or failed without cleaning up; younger ones may belong to a
/// write in progress in another instance and are kept. Judged by the file's
/// modification time, so one dated in the future is kept too.
pub const STALE_TEMP_AGE: Duration = Duration::from_mins(10);

/// Why the app-owned writer refused or failed a request.
#[derive(Debug)]
pub enum AppFileError {
    /// The path is relative, contains a `.` or `..` component, or does not
    /// lie below the configuration or state directory. Nothing was touched.
    OutsideAppDirs(PathBuf),
    /// An existing entry below the app root, either a directory on the way
    /// or the target itself, is a symbolic link or the wrong file type, so
    /// using it could leave the app directory. The entry was not followed
    /// and no further entry was created or written.
    UnsafePath(PathBuf),
    /// The filesystem rejected an operation on this path.
    Io { path: PathBuf, source: io::Error },
    /// [`AppFiles::read_bounded`]: the file holds more than `limit` bytes.
    /// Nothing beyond `limit + 1` bytes was read.
    TooLarge { path: PathBuf, limit: u64 },
}

impl std::fmt::Display for AppFileError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::OutsideAppDirs(p) => write!(
                f,
                "{} is outside the application's own directories",
                p.display()
            ),
            Self::UnsafePath(p) => write!(
                f,
                "{} is a link or not a folder, so it was not followed",
                p.display()
            ),
            Self::Io { path, source } => write!(f, "{}: {source}", path.display()),
            Self::TooLarge { path, limit } => write!(
                f,
                "{} is larger than {limit} bytes, so it was not read",
                path.display()
            ),
        }
    }
}

impl std::error::Error for AppFileError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Io { source, .. } => Some(source),
            _ => None,
        }
    }
}

fn io_err(path: &Path) -> impl FnOnce(io::Error) -> AppFileError + '_ {
    move |source| AppFileError::Io {
        path: path.to_path_buf(),
        source,
    }
}

/// Writer confined to one [`AppDirs`]' configuration and state directories.
#[derive(Debug, Clone)]
pub struct AppFiles {
    roots: [PathBuf; 2],
}

impl AppFiles {
    #[must_use]
    pub fn new(dirs: &AppDirs) -> Self {
        Self {
            roots: [
                dirs.config_dir().to_path_buf(),
                dirs.state_dir().to_path_buf(),
            ],
        }
    }

    /// Replace `path` with `contents` atomically, creating missing parent
    /// directories inside the app directory.
    ///
    /// The bytes go to a new temporary file beside the target, are flushed
    /// to disk, and the temporary file is then renamed over the target, so a
    /// reader sees either the whole old file or the whole new one, never a
    /// partial write. The target must be absent or a regular file; a link
    /// or directory there is refused, not replaced.
    ///
    /// # Errors
    ///
    /// [`AppFileError::OutsideAppDirs`] or [`AppFileError::UnsafePath`]
    /// before anything is written; [`AppFileError::Io`] when the filesystem
    /// fails.
    ///
    /// Temporary files (`.<name>.<pid>.<n>.tmp`) do not accumulate. A
    /// failure after this call created its temporary file removes that file
    /// again, so repeated failing writes leave none behind. A leftover from
    /// an earlier run that crashed mid-write is removed by the next write of
    /// the same target once it is older than [`STALE_TEMP_AGE`]. Both
    /// removals are best effort and go through `log_retention.rs`, the only
    /// module C-09 lets delete: they remove only a plain regular file whose
    /// name matches the pattern for this target, in the checked parent
    /// directory, and never a link planted at such a name.
    pub fn write_atomic(&self, path: &Path, contents: &[u8]) -> Result<(), AppFileError> {
        self.write_atomic_at(path, contents, SystemTime::now(), |_| Ok(()))
    }

    /// [`AppFiles::write_atomic`] with the clock that ages leftover
    /// temporary files injected, and a step run just before the rename.
    /// Both are parameters only so the unit tests can age a leftover
    /// without changing its timestamp (C-09 bars that) and fail a write
    /// after its temporary file exists; production passes the real clock
    /// and a step that does nothing.
    fn write_atomic_at(
        &self,
        path: &Path,
        contents: &[u8],
        now: SystemTime,
        before_rename: impl FnOnce(&Path) -> Result<(), AppFileError>,
    ) -> Result<(), AppFileError> {
        let (root, rel) = self.locate(path)?;
        let (Some(name), Some(parent)) = (rel.file_name(), path.parent()) else {
            // `locate` returned a non-empty relative part of Normal
            // components, so both exist; refusing keeps this total anyway.
            return Err(AppFileError::OutsideAppDirs(path.to_path_buf()));
        };
        let rel_parent = rel.parent().unwrap_or(Path::new(""));
        create_within(root, rel_parent)?;
        // Checked before the temporary file exists, so a refused target
        // leaves nothing behind.
        check_target(path)?;
        check_below(root, rel_parent)?;

        // Only after the parent chain passed its no-follow check, so the
        // sweep never lists a directory reached through a link. A leftover
        // younger than the cutoff may belong to a write still in progress
        // in another instance, so it is kept for a later write to collect.
        if let Some(cutoff) = now.checked_sub(STALE_TEMP_AGE) {
            crate::log_retention::sweep_writer_temps(parent, name, cutoff);
        }

        let temp_file = temp_name(name);
        let temp = parent.join(&temp_file);
        // A failure here created nothing of ours: `create_new` fails on an
        // existing entry, which this call must then neither use nor remove.
        let file = create_new(&temp)?;
        let published = publish(
            file,
            contents,
            &temp,
            path,
            (root, rel_parent),
            before_rename,
        );
        if published.is_err() {
            // The file at `temp` is the one this call created, unless the
            // tree changed under us; the removal re-checks the directory
            // and the entry no-follow, so a link swapped in is kept.
            let _ = crate::log_retention::remove_writer_temp(parent, name, &temp_file);
        }
        published?;
        sync_dir(parent);
        Ok(())
    }

    /// Read the whole of `path`, a file inside the app directories, when it
    /// holds at most `limit` bytes.
    ///
    /// `Ok(None)` means the file does not exist, or a directory on the way
    /// to it does not (a first start); every other outcome is an error. The
    /// target must be a plain file (see the module documentation): a link,
    /// a directory, a FIFO, a device or a file with a second hard link is
    /// refused without being opened, so a planted link to `/dev/zero` or a
    /// FIFO can neither exhaust memory nor block the caller. The size is
    /// checked before the open and enforced again while reading, so a file
    /// that grows in between still yields at most `limit + 1` bytes read.
    ///
    /// # Errors
    ///
    /// [`AppFileError::OutsideAppDirs`] for a path outside the app
    /// directories; [`AppFileError::UnsafePath`] for a link or a non-plain
    /// entry at the target or on the way to it; [`AppFileError::TooLarge`]
    /// above `limit`; [`AppFileError::Io`] when the filesystem fails.
    pub fn read_bounded(&self, path: &Path, limit: u64) -> Result<Option<Vec<u8>>, AppFileError> {
        use std::io::Read;

        let (root, rel) = self.locate(path)?;
        let rel_parent = rel.parent().unwrap_or(Path::new(""));
        let mut current = root.to_path_buf();
        for component in rel_parent.components() {
            current.push(component);
            match std::fs::symlink_metadata(&current) {
                Ok(meta) if meta.is_dir() => {}
                Ok(_) => return Err(AppFileError::UnsafePath(current)),
                Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
                Err(e) => return Err(io_err(&current)(e)),
            }
        }
        let before = match std::fs::symlink_metadata(path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(io_err(path)(e)),
        };
        require_plain_file(path, &before)?;
        if before.len() > limit {
            return Err(AppFileError::TooLarge {
                path: path.to_path_buf(),
                limit,
            });
        }
        // `File::open` reads only; the check above is what keeps it from
        // ever being handed a FIFO, which an open for reading would block
        // on. A same-user swap between the check and the open is the
        // module's declared out-of-scope race; the identity check below
        // still refuses whatever was opened instead.
        let file = match std::fs::File::open(path) {
            Ok(file) => file,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(io_err(path)(e)),
        };
        let after = file.metadata().map_err(io_err(path))?;
        require_plain_file(path, &after)?;
        if !same_entry(&before, &after) {
            return Err(AppFileError::UnsafePath(path.to_path_buf()));
        }
        // `limit + 1` so a file that grew past the cap after the size check
        // is reported as too large rather than silently truncated.
        let capacity = usize::try_from(before.len()).unwrap_or(0);
        let mut bytes = Vec::with_capacity(capacity);
        file.take(limit.saturating_add(1))
            .read_to_end(&mut bytes)
            .map_err(io_err(path))?;
        if !u64::try_from(bytes.len()).is_ok_and(|n| n <= limit) {
            return Err(AppFileError::TooLarge {
                path: path.to_path_buf(),
                limit,
            });
        }
        Ok(Some(bytes))
    }

    /// Open `path`, a file inside the app directories, for appending,
    /// creating it and any missing directory on the way when absent.
    ///
    /// An existing file must be plain (see the module documentation); a
    /// link, a non-regular entry or a file with a second hard link at the
    /// name is refused without being opened for writing, so no byte is ever
    /// written through one. An absent file is created with `create_new`
    /// (`O_CREAT | O_EXCL`), which also fails on a dangling link, so the
    /// create itself cannot follow a link planted after the check.
    ///
    /// # Errors
    ///
    /// As [`AppFiles::write_atomic`]; a refused file is
    /// [`AppFileError::UnsafePath`].
    #[expect(
        clippy::disallowed_methods,
        reason = "app-owned writer: opens or creates the app's own daily log file for appending inside the log directory (C-09 allowlist)"
    )]
    pub(crate) fn open_append(&self, path: &Path) -> Result<std::fs::File, AppFileError> {
        let (root, rel) = self.locate(path)?;
        create_within(root, rel.parent().unwrap_or(Path::new("")))?;
        // Two rounds: the second runs only when another writer created or
        // removed the file between this round's check and its open (two app
        // instances starting together, or expiry of a file at the name).
        // A third such change in a row is treated as interference.
        for _ in 0..2 {
            let before = match std::fs::symlink_metadata(path) {
                Ok(meta) => {
                    require_plain_file(path, &meta)?;
                    Some(meta)
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => None,
                Err(e) => return Err(io_err(path)(e)),
            };
            let opened = std::fs::OpenOptions::new()
                .append(true)
                .create_new(before.is_none())
                .open(path);
            let file = match opened {
                Ok(file) => file,
                Err(e)
                    if matches!(
                        (before.is_some(), e.kind()),
                        (false, io::ErrorKind::AlreadyExists) | (true, io::ErrorKind::NotFound)
                    ) =>
                {
                    continue;
                }
                Err(e) => return Err(io_err(path)(e)),
            };
            let after = file.metadata().map_err(io_err(path))?;
            require_plain_file(path, &after)?;
            if before.as_ref().is_some_and(|b| !same_entry(b, &after)) {
                return Err(AppFileError::UnsafePath(path.to_path_buf()));
            }
            return Ok(file);
        }
        Err(AppFileError::UnsafePath(path.to_path_buf()))
    }

    /// Create `dir`, and any missing directory between it and the app
    /// directory it lies in. `dir` may be the configuration or state
    /// directory itself.
    ///
    /// # Errors
    ///
    /// As [`AppFiles::write_atomic`], except that nothing is left behind.
    pub fn ensure_dir(&self, dir: &Path) -> Result<(), AppFileError> {
        let (root, rel) = self.locate_dir(dir)?;
        create_within(root, rel)
    }

    /// The root `path` lies strictly below, and `path` relative to it.
    fn locate<'p>(&self, path: &'p Path) -> Result<(&Path, &'p Path), AppFileError> {
        match self.locate_dir(path)? {
            (_, rel) if rel.as_os_str().is_empty() => {
                Err(AppFileError::OutsideAppDirs(path.to_path_buf()))
            }
            found => Ok(found),
        }
    }

    /// The root `path` lies at or below, and `path` relative to it.
    fn locate_dir<'p>(&self, path: &'p Path) -> Result<(&Path, &'p Path), AppFileError> {
        // `Path::starts_with` compares whole components, so `config-other`
        // is not inside `config`. Rejecting `.` and `..` first is what makes
        // that comparison sufficient: `starts_with` is lexical and would
        // accept `config/../elsewhere`.
        let clean = path.is_absolute()
            && path
                .components()
                .all(|c| !matches!(c, Component::CurDir | Component::ParentDir));
        clean
            .then(|| {
                self.roots
                    .iter()
                    .find_map(|root| Some((root.as_path(), path.strip_prefix(root).ok()?)))
            })
            .flatten()
            .ok_or_else(|| AppFileError::OutsideAppDirs(path.to_path_buf()))
    }
}

/// Create the trusted `root` and then each component of `rel` below it,
/// checking each component no-follow immediately before it is used or
/// created, and refusing any existing entry that is not a real directory.
#[expect(
    clippy::disallowed_methods,
    reason = "app-owned writer: creates the app's own configuration and state directories (C-09 allowlist)"
)]
fn create_within(root: &Path, rel: &Path) -> Result<(), AppFileError> {
    std::fs::create_dir_all(root).map_err(io_err(root))?;
    let mut current = root.to_path_buf();
    for component in rel.components() {
        current.push(component);
        // `symlink_metadata` describes the entry itself, so a link reports
        // as a link here instead of as the directory it points to.
        match std::fs::symlink_metadata(&current) {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => return Err(AppFileError::UnsafePath(current)),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                match std::fs::create_dir(&current) {
                    Ok(()) => {}
                    // Another writer created it between the two calls; the
                    // next iteration's check would not see it, so check now.
                    Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                        let meta = std::fs::symlink_metadata(&current).map_err(io_err(&current))?;
                        if !meta.is_dir() {
                            return Err(AppFileError::UnsafePath(current));
                        }
                    }
                    Err(e) => return Err(io_err(&current)(e)),
                }
            }
            Err(e) => return Err(io_err(&current)(e)),
        }
    }
    Ok(())
}

/// Which file type [`check_entry`] requires.
#[derive(Clone, Copy, PartialEq, Eq)]
enum EntryKind {
    Dir,
    File,
}

/// Require `path` to exist as `kind`, judged by its own file type: a link
/// is never followed, so a link to a directory is not a directory here.
fn check_entry(path: &Path, kind: EntryKind) -> Result<(), AppFileError> {
    let file_type = std::fs::symlink_metadata(path)
        .map_err(|e| {
            if e.kind() == io::ErrorKind::NotFound {
                // It existed a moment ago (it was created or checked);
                // vanishing now means the tree changed under us.
                AppFileError::UnsafePath(path.to_path_buf())
            } else {
                io_err(path)(e)
            }
        })?
        .file_type();
    let ok = match kind {
        EntryKind::Dir => file_type.is_dir(),
        EntryKind::File => file_type.is_file(),
    };
    if ok {
        Ok(())
    } else {
        Err(AppFileError::UnsafePath(path.to_path_buf()))
    }
}

/// Re-check, no-follow, that every component of `rel` below the trusted
/// `root` is still a real directory.
fn check_below(root: &Path, rel: &Path) -> Result<(), AppFileError> {
    let mut current = root.to_path_buf();
    for component in rel.components() {
        current.push(component);
        check_entry(&current, EntryKind::Dir)?;
    }
    Ok(())
}

/// The rename target must be absent or a regular file. A link there would
/// otherwise be replaced silently, and a directory would fail the rename
/// only after a temporary file had been left beside it.
fn check_target(path: &Path) -> Result<(), AppFileError> {
    match std::fs::symlink_metadata(path) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(io_err(path)(e)),
        Ok(meta) if meta.file_type().is_file() => Ok(()),
        Ok(_) => Err(AppFileError::UnsafePath(path.to_path_buf())),
    }
}

/// Require `meta`, the entry at `path` or an opened handle's own metadata,
/// to describe a plain file: regular by its own type, with one hard link.
fn require_plain_file(path: &Path, meta: &std::fs::Metadata) -> Result<(), AppFileError> {
    if is_plain_file(meta.file_type().is_file(), link_count(meta)) {
        Ok(())
    } else {
        Err(AppFileError::UnsafePath(path.to_path_buf()))
    }
}

/// The plain-file rule on its inputs, apart from any filesystem, so the
/// hard-link refusal is testable: C-09 bars creating a hard link in test
/// code, and Git cannot commit one as a fixture.
fn is_plain_file(regular: bool, links: u64) -> bool {
    regular && links == 1
}

/// The entry's hard-link count. Stable `std` exposes it only on Unix, so
/// elsewhere every file counts as singly linked; see the module
/// documentation.
pub(crate) fn link_count(meta: &std::fs::Metadata) -> u64 {
    #[cfg(unix)]
    {
        std::os::unix::fs::MetadataExt::nlink(meta)
    }
    #[cfg(not(unix))]
    {
        let _ = meta;
        1
    }
}

/// Whether two metadata snapshots describe the same file: on Unix the same
/// device and inode, which tells a file swapped in between a path check and
/// an open apart from the one checked. Elsewhere stable `std` has no file
/// identity, so the caller's file-type checks are all that remain.
fn same_entry(before: &std::fs::Metadata, after: &std::fs::Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        before.dev() == after.dev() && before.ino() == after.ino()
    }
    #[cfg(not(unix))]
    {
        let _ = (before, after);
        true
    }
}

/// Create a file that must not exist yet, for writing.
#[expect(
    clippy::disallowed_methods,
    reason = "app-owned writer: creates its own temporary file inside the app directories (C-09 allowlist)"
)]
fn create_new(path: &Path) -> Result<std::fs::File, AppFileError> {
    // `create_new` fails instead of reusing an existing entry, so a link
    // planted at the temporary name is never written through.
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
        .map_err(io_err(path))
}

/// Write `contents` through `file`, the handle of the new temporary file at
/// `temp`, flush it to disk, re-check the tree and rename `temp` over
/// `target`. The flush comes first so the rename never publishes a file
/// whose data is still only in the page cache. `parent_chain` is the
/// trusted root and the target's parent relative to it.
#[expect(
    clippy::disallowed_methods,
    reason = "app-owned writer: the atomic replace renames its own temporary file over a file inside the app directories (C-09 allowlist)"
)]
fn publish(
    mut file: std::fs::File,
    contents: &[u8],
    temp: &Path,
    target: &Path,
    (root, rel_parent): (&Path, &Path),
    before_rename: impl FnOnce(&Path) -> Result<(), AppFileError>,
) -> Result<(), AppFileError> {
    file.write_all(contents).map_err(io_err(temp))?;
    file.sync_all().map_err(io_err(temp))?;
    drop(file);
    // Re-checked right before the rename, the step that publishes the file:
    // the parent chain, the target and the temporary file itself.
    check_below(root, rel_parent)?;
    check_target(target)?;
    check_entry(temp, EntryKind::File)?;
    before_rename(temp)?;
    std::fs::rename(temp, target).map_err(io_err(target))
}

/// A temporary name beside `name`, unique within this process and across
/// concurrent instances by process ID.
///
/// Cross-file contract: `log_retention::is_writer_temp_name` recognises
/// exactly this shape (`.<name>.<digits>.<digits>.tmp`) and is what lets a
/// leftover be removed; change both together, or leftovers in the new shape
/// are never collected.
fn temp_name(name: &std::ffi::OsStr) -> OsString {
    static SEQ: AtomicU64 = AtomicU64::new(0);
    let mut temp = OsString::from(".");
    temp.push(name);
    temp.push(format!(
        ".{}.{}.tmp",
        std::process::id(),
        SEQ.fetch_add(1, Ordering::Relaxed)
    ));
    temp
}

/// Flush the directory entry the rename changed, best effort.
///
/// Without it a crash shortly after the rename can bring back the old file
/// on some filesystems; the replace is still atomic either way, so a
/// failure here is not reported. Windows cannot open a directory as a file,
/// hence Unix only.
fn sync_dir(dir: &Path) {
    #[cfg(unix)]
    if let Ok(handle) = std::fs::File::open(dir) {
        let _ = handle.sync_all();
    }
    #[cfg(not(unix))]
    let _ = dir;
}

#[cfg(test)]
mod tests {
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::{Duration, SystemTime};

    use super::{AppFileError, AppFiles, is_plain_file};
    use crate::dirs::AppDirs;

    /// The build tree's scratch directory for this module, which
    /// `cargo clean` removes.
    ///
    /// Not `std::env::temp_dir()`: C-09 forbids test code from deleting
    /// files, so anything written outside the build tree stays forever. Not
    /// `CARGO_TARGET_TMPDIR`: Cargo sets it only for integration tests and
    /// benches. These tests cannot be integration tests because they inject
    /// the clock and a mid-write failure through the private
    /// `AppFiles::write_atomic_at`.
    ///
    /// The unit-test binary normally sits in `<profile>/deps/` (`target/debug`
    /// or `target/<triple>/debug`), so the scratch root is `<profile>/tmp/`.
    /// When its directory is not named `deps` (a nextest archive, a relocated
    /// binary), the binary's own directory is used instead of guessing at the
    /// layout. There is deliberately no fallback to the system temporary
    /// directory: a test that cannot place its files in the build tree fails
    /// rather than litters.
    fn scratch_root() -> PathBuf {
        let exe = std::env::current_exe()
            .expect("the test binary's path, to place scratch files in the build tree");
        let bin_dir = exe
            .parent()
            .expect("the directory holding the test binary, to place scratch files");
        let base = if bin_dir.file_name().is_some_and(|name| name == "deps") {
            bin_dir
                .parent()
                .expect("the profile directory above the test binary's deps directory")
        } else {
            bin_dir
        };
        let root = base.join("tmp").join("fuzzy-dedupe-platform-unit");
        assert!(
            !root.starts_with(std::env::temp_dir()),
            "scratch root {} would land in the system temporary directory",
            root.display()
        );
        root
    }

    /// Writer over fresh directories below [`scratch_root`]. Every directory
    /// here is created by the writer under test itself, so this module needs
    /// no fixture-creation route of its own.
    fn fresh(tag: &str) -> (AppDirs, AppFiles) {
        static SEQ: AtomicU32 = AtomicU32::new(0);
        let nanos = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .map_or(0, |d| d.as_nanos());
        let root = scratch_root().join(format!(
            "fuzzy-dedupe-app-files-{tag}-{}-{nanos}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let config = root.join("config");
        let state = root.join("state");
        let dirs = AppDirs::resolve(
            move |name| match name {
                "XDG_CONFIG_HOME" => Some(config.clone().into_os_string()),
                "XDG_STATE_HOME" => Some(state.clone().into_os_string()),
                _ => None,
            },
            Path::new("/home/tester"),
        );
        let files = AppFiles::new(&dirs);
        (dirs, files)
    }

    fn listing(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(dir)
            .expect("read fixture directory")
            .map(|e| e.expect("entry").file_name().to_string_lossy().into_owned())
            .collect();
        names.sort();
        names
    }

    fn failing(_: &Path) -> Result<(), AppFileError> {
        Err(AppFileError::UnsafePath(PathBuf::from("injected failure")))
    }

    #[test]
    fn repeated_failing_writes_leave_no_temporary_file() {
        let (dirs, files) = fresh("fail");
        let target = dirs.config_dir().join("preferences.toml");
        files.write_atomic(&target, b"old").expect("first write");
        for _ in 0..5 {
            let err = files
                .write_atomic_at(&target, b"new", SystemTime::now(), failing)
                .expect_err("the injected step fails the write");
            assert!(matches!(err, AppFileError::UnsafePath(_)), "{err:?}");
        }
        assert_eq!(listing(dirs.config_dir()), ["preferences.toml"]);
        assert_eq!(std::fs::read(&target).expect("read target"), b"old");
    }

    #[test]
    fn a_stale_leftover_is_removed_and_a_fresh_one_kept() {
        let (dirs, files) = fresh("leftover");
        let target = dirs.config_dir().join("preferences.toml");
        // Leftovers in the writer's temporary shape for `preferences.toml`,
        // as a crashed earlier run would leave them, plus one for another
        // target and an unrelated file, which the sweep must not touch.
        let leftover = ".preferences.toml.999.0.tmp";
        for name in [leftover, ".other.toml.999.0.tmp", "notes.txt"] {
            files
                .write_atomic(&dirs.config_dir().join(name), b"partial")
                .expect("plant leftover");
        }

        // Just written, so younger than the cutoff: kept.
        files.write_atomic(&target, b"v1").expect("write");
        assert!(listing(dirs.config_dir()).contains(&leftover.to_owned()));

        // The clock moved past the cutoff, which C-09 forbids faking by
        // changing the file's timestamp, so the write's clock is injected.
        let later = SystemTime::now() + super::STALE_TEMP_AGE + Duration::from_mins(1);
        files
            .write_atomic_at(&target, b"v2", later, |_| Ok(()))
            .expect("write");
        assert_eq!(
            listing(dirs.config_dir()),
            [".other.toml.999.0.tmp", "notes.txt", "preferences.toml"]
        );
        assert_eq!(std::fs::read(&target).expect("read target"), b"v2");
    }

    #[test]
    fn a_hard_linked_file_is_not_plain() {
        // C-09 bars creating a hard link in test code and Git cannot commit
        // one, so the rule `open_append` and `read_bounded` apply to the
        // metadata they read is pinned on its inputs here.
        assert!(is_plain_file(true, 1));
        assert!(!is_plain_file(true, 2), "a second hard link is refused");
        assert!(!is_plain_file(true, 0));
        assert!(!is_plain_file(false, 1), "a non-regular entry is refused");
    }
}
