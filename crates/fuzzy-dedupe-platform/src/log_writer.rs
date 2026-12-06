// SPDX-FileCopyrightText: 2026 L3Digital LLC
// SPDX-License-Identifier: GPL-3.0-only

//! The application's daily log file writer (C-07, NFR-009), a link-refusing
//! replacement for `tracing-appender`'s daily roller.
//!
//! [`DailyLogWriter`] implements [`std::io::Write`] and is `Send + 'static`,
//! so the app hands it to `tracing_appender::non_blocking`. Each write goes
//! to `<log dir>/fuzzy-dedupe.<YYYY-MM-DD>.log` for the current UTC date,
//! the exact name [`log_file_name`] gives and [`expire_logs`] parses, so
//! expiry keeps recognising every file this writer creates.
//!
//! Rejected: `tracing_appender::rolling` itself. Its daily roller opens the
//! day's file with `append(true).create(true)`, which follows a symbolic
//! link or writes into a hard-linked file planted at that predictable name,
//! and creates the log directory with `create_dir_all`, which follows a
//! link below the app root. Every open here goes through
//! [`AppFiles::open_append`] instead, under the app-owned writer's "trust
//! the root, no links below" policy: the log directory and the day's file
//! are checked without following links, an existing file must be a plain
//! regular file with one hard link, and an absent one is created
//! exclusively.
//!
//! Failure policy: a refused or failed open is returned from `write` as an
//! [`io::Error`], never a panic, and nothing is written anywhere else. The
//! next write retries the open, so a log directory repaired while the app
//! runs is picked up without a restart. A write error on an open file drops
//! that file, so the retry also re-runs the checks.
//!
//! Rotation: the date is read on every write from an injected clock
//! ([`DailyLogWriter::with_clock`]; [`LogDate::today_utc`] in production),
//! and a new date opens the new day's file under the same checks. Tests
//! cross a day boundary by advancing the clock, without sleeping.
//!
//! [`expire_logs`]: crate::log_retention::expire_logs

use std::fs::File;
use std::io::{self, Write};
use std::path::PathBuf;

use crate::app_files::{AppFileError, AppFiles};
use crate::dirs::AppDirs;
use crate::log_retention::{LogDate, log_file_name};

/// The source of the current UTC date for [`DailyLogWriter`].
type Clock = Box<dyn FnMut() -> LogDate + Send>;

/// Appends to the day's log file in the app's log directory; see the module
/// documentation.
pub struct DailyLogWriter {
    files: AppFiles,
    dir: PathBuf,
    today: Clock,
    // The open file and the date it belongs to; `None` before the first
    // write and after a failed open or write.
    current: Option<(LogDate, File)>,
}

impl std::fmt::Debug for DailyLogWriter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("DailyLogWriter")
            .field("dir", &self.dir)
            .field("date", &self.current.as_ref().map(|(date, _)| *date))
            .finish_non_exhaustive()
    }
}

impl DailyLogWriter {
    /// A writer into `dirs`' log directory, dated by the UTC system clock.
    /// Nothing is opened or created until the first write.
    #[must_use]
    pub fn new(dirs: &AppDirs) -> Self {
        Self::with_clock(dirs, LogDate::today_utc)
    }

    /// As [`DailyLogWriter::new`], with the current date taken from
    /// `today`, called once per write.
    #[must_use]
    pub fn with_clock(dirs: &AppDirs, today: impl FnMut() -> LogDate + Send + 'static) -> Self {
        Self {
            files: AppFiles::new(dirs),
            dir: dirs.log_dir().to_path_buf(),
            today: Box::new(today),
            current: None,
        }
    }

    /// Open today's file now rather than at the first write, so a caller
    /// can report a log directory that cannot be used at startup. A failure
    /// leaves the writer usable: the next write retries.
    ///
    /// # Errors
    ///
    /// As [`std::io::Write::write`] on this type.
    pub fn open_today(&mut self) -> io::Result<()> {
        self.file().map(|_| ())
    }

    /// The file for today's date, opening it when none is open or the date
    /// changed since the last write.
    fn file(&mut self) -> io::Result<&mut File> {
        let today = (self.today)();
        if self.current.as_ref().is_none_or(|(date, _)| *date != today) {
            // Dropped first: should the new day's open fail, nothing more
            // goes into the previous day's file under the new date.
            self.current = None;
            let path = self.dir.join(log_file_name(today));
            let file = self.files.open_append(&path).map_err(into_io)?;
            self.current = Some((today, file));
        }
        match &mut self.current {
            Some((_, file)) => Ok(file),
            // Set just above whenever it was empty.
            None => Err(io::Error::other("log file not open")),
        }
    }
}

impl Write for DailyLogWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let result = self.file()?.write(buf);
        if result.is_err() {
            self.current = None;
        }
        result
    }

    fn flush(&mut self) -> io::Result<()> {
        let result = match &mut self.current {
            Some((_, file)) => file.flush(),
            None => Ok(()),
        };
        if result.is_err() {
            self.current = None;
        }
        result
    }
}

/// The writer's refusal as an [`io::Error`], keeping the filesystem's own
/// error kind where there is one so callers can still match on it.
fn into_io(err: AppFileError) -> io::Error {
    let kind = match &err {
        AppFileError::Io { source, .. } => source.kind(),
        AppFileError::UnsafePath(_) => io::ErrorKind::PermissionDenied,
        AppFileError::OutsideAppDirs(_) | AppFileError::TooLarge { .. } => {
            io::ErrorKind::InvalidInput
        }
    };
    io::Error::new(kind, err)
}
