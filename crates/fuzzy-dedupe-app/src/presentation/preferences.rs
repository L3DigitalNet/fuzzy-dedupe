// SPDX-FileCopyrightText: 2026 L3Digital LLC
// SPDX-License-Identifier: GPL-3.0-only

//! Versioned `preferences.toml` through the platform adapter (C-08, DR-009).
//!
//! The file is [`FILE_NAME`] in [`AppDirs::config_dir`], read with the
//! app-owned writer's [`AppFiles::read_bounded`] (at most [`MAX_FILE_SIZE`]
//! bytes) and written only through [`AppFiles::write_atomic`]. This module is the whole mapping between
//! [`PreferencesState`] and the file, so `presentation/state.rs` never
//! changes for it; `app.rs` decides when to load and when to store.
//!
//! Version 1 layout (key names are this module's choice within C-08):
//!
//! ```toml
//! version = 1
//! [window]                  # absent until a size was recorded; no position
//! width = 1440.0
//! height = 870.0
//! maximized = false
//! [view]
//! zoom_percent = 110
//! theme = "system"          # "system", "light" or "dark"
//! rail_collapsed = false
//! [findings.column_widths]  # only columns the user resized
//! file_name = 312.5
//! [compare]
//! split_ratio = 0.5
//! wrap = false
//! linked_scroll = true
//! [scan_setup]
//! file_types = ["txt", "md"]
//! [[scan_setup.folders]]
//! path = "/srv/notes"       # or path_os = { Unix = [..] } when not UTF-8
//! protect = true
//! [matching_rules]          # absent until the user saves a set (OQ-005)
//! mode = "exact_and_fuzzy"  # or "exact_only"
//! minimum_similarity = 850  # per mille
//! revision = 3
//! [matching_rules.ignore]
//! whitespace = true
//! line_endings = true
//! letter_case = false
//! punctuation = false
//! ```
//!
//! SCOPE: the file never holds scan results, the queue or review decisions
//! (DR-009); [`PreferencesState`] has no field for them, and the file
//! structs below mirror only its fields.
//!
//! Error rules (C-08). The file is *unreadable* when it cannot be read for
//! any reason but absence, including a link, a directory, a FIFO, a device
//! or a second hard link at its name, or a size above [`MAX_FILE_SIZE`]; or
//! when it is not TOML, has a missing or non-integer
//! `version`, or has a key of the wrong TOML type (a string `zoom_percent`,
//! an integer `theme`); it is *newer* when `version` is above
//! [`PreferencesState::VERSION`]. Both give the defaults with a warning, and
//! `app.rs` does not overwrite the file until a preference changes, because
//! it compares against what [`load`] returned. A missing file is the first
//! start and is silent.
//!
//! Within a readable version 1 file, a missing key takes its default and a
//! well-typed but invalid value falls back for that preference alone, with
//! a warning, so one hand-edited value cannot discard the rest. Invalid
//! means out of range or unknown: an off-grid or out-of-range zoom such as
//! `zoom_percent = 70000`, an unknown `theme` or `mode` string, a
//! non-finite or non-positive width, a split outside 0 to 1, a similarity
//! above 1000, a negative revision. Unknown keys are ignored. Two
//! preferences are one record each, not independent keys, so a missing or
//! invalid part drops the whole record with a warning:
//!
//! - `[window]` without a usable `width` and `height` is no remembered
//!   window; the window opens at the default size. A missing `maximized`
//!   alone is `false`.
//! - `[matching_rules]` with any key missing or invalid, its `ignore` table
//!   included, is no saved rule set, as if the user had never saved one.
//!   Rejected: filling the gap per key. There is no default rule set to fill
//!   it from (OQ-005), and a set mixing stored keys with invented ones is a
//!   set the user never saved, under a revision that claims they did.
//!
//! Integers are read as TOML's own `i64` and narrowed here, not by serde:
//! a narrowing failure inside serde is a type error, which would make the
//! whole file unreadable for one out-of-range value.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::io;
use std::path::PathBuf;

use fuzzy_dedupe_domain::{
    IgnoreOptions, MatchMode, MatchingRules, Permille, RulesRevision, ScanFolder, ScanSetup,
};
use fuzzy_dedupe_platform::app_files::{AppFileError, AppFiles};
use fuzzy_dedupe_platform::dirs::AppDirs;
use serde::{Deserialize, Serialize};

use crate::presentation::state::{ColumnId, PreferencesState, ThemeOverride, WindowPreference};
use crate::ui::theme::Zoom;

/// The file's name inside [`AppDirs::config_dir`].
pub const FILE_NAME: &str = "preferences.toml";

/// The largest `preferences.toml` [`load`] reads. A real file is a few
/// kilobytes even with many scan folders and resized columns, so a larger
/// one is not a preferences file this app wrote and is unreadable.
///
/// Rejected: an unbounded read. `load` runs on the main thread before the
/// window opens, so a link to `/dev/zero` or a huge file at the name would
/// exhaust memory, and a FIFO would block startup, before the user saw
/// anything. `read_bounded` also refuses links and non-regular files
/// without opening them.
pub const MAX_FILE_SIZE: u64 = 1024 * 1024;

/// The most characters a [`FileText`] field puts in a log line.
///
/// Every legitimate value it carries is a short key or keyword (the longest,
/// `exact_and_fuzzy`, is 15 characters), and 120 still keeps the first line
/// of a TOML parse error ("TOML parse error at line N, column M") with the
/// start of the line it quotes, which is what locates the fault. Anything
/// longer is file content no log reader needs, repeated on every start.
pub const LOGGED_TEXT_MAX: usize = 120;

/// Text taken from `preferences.toml`, as a log field: control characters
/// and other non-printable characters escaped (`\n`, `\u{1b}`), at most
/// [`LOGGED_TEXT_MAX`] characters, ending in `…` when cut.
///
/// INVARIANT: every log field in this module whose text can come from the
/// file (a key, a string value, a rejection reason, a TOML error's text,
/// which quotes the offending line) goes through this wrapper. The log
/// formatter writes a `%` field raw, so an unescaped newline in a hand-made
/// file would forge whole lines in the daily log, and an uncapped value
/// could add up to [`MAX_FILE_SIZE`] to it on every start. Rejected: `?`
/// formatting, which escapes but does not cap. Paths and the platform's
/// read errors are not file content and are logged as they are.
struct FileText<'a>(&'a str);

impl std::fmt::Display for FileText<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        use std::fmt::Write as _;
        // `escape_debug` escapes every control character, the Unicode line
        // and paragraph separators and the backslash, so an escaped value
        // cannot be mistaken for a raw one.
        let total: usize = self.0.chars().map(|c| c.escape_debug().len()).sum();
        if total <= LOGGED_TEXT_MAX {
            return self
                .0
                .chars()
                .try_for_each(|c| write!(f, "{}", c.escape_debug()));
        }
        // Cut between escapes, never inside one, leaving room for the mark.
        let mut written = 0;
        for c in self.0.chars() {
            let escaped = c.escape_debug();
            if written + escaped.len() > LOGGED_TEXT_MAX - 1 {
                break;
            }
            written += escaped.len();
            write!(f, "{escaped}")?;
        }
        f.write_char('…')
    }
}

/// Why a file was set aside for the defaults.
#[derive(Debug)]
enum Rejected {
    Unreadable(String),
    Newer(i64),
}

/// The preferences at startup: the stored ones, or the defaults when the
/// file is absent, unreadable or newer (see the module's error rules).
/// Never fails, so a broken file never prevents startup.
#[must_use]
pub fn load(dirs: &AppDirs) -> PreferencesState {
    let path = dirs.config_dir().join(FILE_NAME);
    let bytes = match AppFiles::new(dirs).read_bounded(&path, MAX_FILE_SIZE) {
        Ok(Some(bytes)) => bytes,
        Ok(None) => return PreferencesState::default(),
        Err(err) => {
            tracing::warn!(path = %path.display(), %err, "preferences unreadable; using the defaults");
            return PreferencesState::default();
        }
    };
    match parse(&bytes) {
        Ok(preferences) => preferences,
        Err(Rejected::Unreadable(reason)) => {
            let reason = FileText(&reason);
            tracing::warn!(path = %path.display(), %reason, "preferences unreadable; using the defaults");
            PreferencesState::default()
        }
        Err(Rejected::Newer(version)) => {
            tracing::warn!(
                path = %path.display(),
                version,
                supported = PreferencesState::VERSION,
                "preferences from a newer version; using the defaults"
            );
            PreferencesState::default()
        }
    }
}

/// Writes `preferences` as a version 1 file, replacing the old one
/// atomically, so a crash leaves either the old file or the new one.
///
/// # Errors
///
/// The writer's error; `app.rs` logs it and retries on the next change.
pub fn store(
    files: &AppFiles,
    dirs: &AppDirs,
    preferences: &PreferencesState,
) -> Result<(), AppFileError> {
    let path = dirs.config_dir().join(FILE_NAME);
    let text = toml::to_string(&FileV1::from_state(preferences)).map_err(|err| {
        // Unreachable for these types (string keys, no unsupported values);
        // reported as a write failure rather than a panic all the same.
        AppFileError::Io {
            path: path.clone(),
            source: io::Error::new(io::ErrorKind::InvalidData, err),
        }
    })?;
    files.write_atomic(&path, text.as_bytes())
}

fn parse(bytes: &[u8]) -> Result<PreferencesState, Rejected> {
    let text = std::str::from_utf8(bytes).map_err(|err| Rejected::Unreadable(err.to_string()))?;
    let table: toml::Table =
        toml::from_str(text).map_err(|err| Rejected::Unreadable(err.to_string()))?;
    // The version is read on its own before the body: a newer file may use
    // a layout this build cannot deserialize, and must be reported as newer,
    // not as malformed.
    let version = match table.get("version") {
        Some(toml::Value::Integer(version)) => *version,
        Some(_) => return Err(Rejected::Unreadable("version is not an integer".into())),
        None => return Err(Rejected::Unreadable("no version".into())),
    };
    if version > i64::from(PreferencesState::VERSION) {
        return Err(Rejected::Newer(version));
    }
    if version != i64::from(PreferencesState::VERSION) {
        return Err(Rejected::Unreadable(format!("unknown version {version}")));
    }
    let file: FileV1 = table
        .try_into()
        .map_err(|err: toml::de::Error| Rejected::Unreadable(err.to_string()))?;
    Ok(file.into_state())
}

// ── Version 1 file structs ──────────────────────────────────────────────
//
// Mirrors of the state types rather than serde derives on them: the domain
// types are frozen (C-01, T4) and serde-free, and a separate layer keeps
// the file's key names stable when a state type is renamed.

#[derive(Serialize, Deserialize)]
struct FileV1 {
    version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    window: Option<WindowV1>,
    #[serde(default)]
    view: ViewV1,
    #[serde(default)]
    findings: FindingsV1,
    #[serde(default)]
    compare: CompareV1,
    #[serde(default)]
    scan_setup: ScanSetupV1,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    matching_rules: Option<RulesV1>,
}

/// Width and height are optional only so a hand-edited file missing one
/// still parses; [`FileV1::from_state`] always writes both.
#[derive(Serialize, Deserialize)]
struct WindowV1 {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    width: Option<f32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    height: Option<f32>,
    #[serde(default)]
    maximized: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(default)]
struct ViewV1 {
    zoom_percent: i64,
    /// A [`theme_key`]; a string, not an enum, so an unknown value falls
    /// back alone instead of failing the whole file.
    theme: String,
    rail_collapsed: bool,
}

impl Default for ViewV1 {
    fn default() -> Self {
        let defaults = PreferencesState::default();
        Self {
            zoom_percent: i64::from(defaults.zoom.percent()),
            theme: theme_key(defaults.theme).to_owned(),
            rail_collapsed: defaults.rail_collapsed,
        }
    }
}

/// The stable file value of a theme override.
const fn theme_key(theme: ThemeOverride) -> &'static str {
    match theme {
        ThemeOverride::System => "system",
        ThemeOverride::Light => "light",
        ThemeOverride::Dark => "dark",
    }
}

fn theme_from_key(key: &str) -> Option<ThemeOverride> {
    [
        ThemeOverride::System,
        ThemeOverride::Light,
        ThemeOverride::Dark,
    ]
    .into_iter()
    .find(|theme| theme_key(*theme) == key)
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct FindingsV1 {
    /// Keyed by [`column_key`], not deserialized into [`ColumnId`]
    /// directly, so a column a later build drops or renames is skipped
    /// with a warning instead of making the whole file unreadable.
    column_widths: BTreeMap<String, f32>,
}

#[derive(Serialize, Deserialize)]
#[serde(default)]
struct CompareV1 {
    split_ratio: f32,
    wrap: bool,
    linked_scroll: bool,
}

impl Default for CompareV1 {
    fn default() -> Self {
        let defaults = PreferencesState::default();
        Self {
            split_ratio: defaults.compare_split_ratio,
            wrap: defaults.compare_wrap,
            linked_scroll: defaults.compare_linked_scroll,
        }
    }
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct ScanSetupV1 {
    folders: Vec<FolderV1>,
    file_types: Vec<String>,
}

/// One folder. A UTF-8 path is written as `path`; any other path as
/// `path_os`, because the spec requires paths to be stored losslessly (§9)
/// and a TOML string must be UTF-8.
///
/// `path_os` is serde's own `OsString` encoding, an externally tagged
/// `Unix` byte array or `Windows` UTF-16 array. Rejected: converting the
/// bytes here with `std::os::unix::ffi`, which the boundaries check (R5)
/// forbids outside `fuzzy-dedupe-platform`; serde's implementation keeps
/// the OS-specific code out of this crate's source. A path written on
/// another OS fails to deserialize, which makes the file unreadable.
#[derive(Serialize, Deserialize)]
struct FolderV1 {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    path: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    path_os: Option<OsString>,
    #[serde(default)]
    protect: bool,
}

/// Every key optional so a partial or out-of-range set parses and is then
/// dropped alone (module docs); [`FileV1::from_state`] writes every key.
#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct RulesV1 {
    #[serde(skip_serializing_if = "Option::is_none")]
    mode: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    minimum_similarity: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    revision: Option<i64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ignore: Option<IgnoreV1>,
}

/// The stable file value of a match mode.
const fn mode_key(mode: MatchMode) -> &'static str {
    match mode {
        MatchMode::ExactOnly => "exact_only",
        MatchMode::ExactAndFuzzy => "exact_and_fuzzy",
    }
}

fn mode_from_key(key: &str) -> Option<MatchMode> {
    [MatchMode::ExactOnly, MatchMode::ExactAndFuzzy]
        .into_iter()
        .find(|mode| mode_key(*mode) == key)
}

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct IgnoreV1 {
    #[serde(skip_serializing_if = "Option::is_none")]
    whitespace: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    line_endings: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    letter_case: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    punctuation: Option<bool>,
}

impl RulesV1 {
    /// The saved set, or why it is dropped as a whole (module docs).
    fn into_rules(self) -> Result<MatchingRules, String> {
        let mode = match self.mode {
            None => return Err("no mode".into()),
            Some(key) => mode_from_key(&key).ok_or_else(|| format!("unknown mode {key:?}"))?,
        };
        let minimum_similarity = match self.minimum_similarity {
            None => return Err("no minimum_similarity".into()),
            Some(value) => u16::try_from(value)
                .ok()
                .and_then(Permille::new)
                .ok_or_else(|| format!("minimum_similarity {value} out of range"))?,
        };
        let revision = match self.revision {
            None => return Err("no revision".into()),
            Some(value) => {
                u64::try_from(value).map_err(|_| format!("revision {value} out of range"))?
            }
        };
        let ignore = self.ignore.ok_or("no ignore table")?;
        let flag = |value: Option<bool>, key: &str| value.ok_or_else(|| format!("no ignore.{key}"));
        Ok(MatchingRules {
            mode,
            minimum_similarity,
            ignore: IgnoreOptions {
                whitespace: flag(ignore.whitespace, "whitespace")?,
                line_endings: flag(ignore.line_endings, "line_endings")?,
                letter_case: flag(ignore.letter_case, "letter_case")?,
                punctuation: flag(ignore.punctuation, "punctuation")?,
            },
            revision: RulesRevision::new(revision),
        })
    }
}

/// The stable file key of a Findings column.
const fn column_key(column: ColumnId) -> &'static str {
    match column {
        ColumnId::Queue => "queue",
        ColumnId::Group => "group",
        ColumnId::Match => "match",
        ColumnId::Unique => "unique",
        ColumnId::FileName => "file_name",
        ColumnId::Folder => "folder",
        ColumnId::Modified => "modified",
        ColumnId::Size => "size",
        ColumnId::Protected => "protected",
        ColumnId::Decision => "decision",
    }
}

fn column_from_key(key: &str) -> Option<ColumnId> {
    ColumnId::ALL.into_iter().find(|c| column_key(*c) == key)
}

/// A width or window extent the UI can use: finite and above zero.
fn usable_extent(value: f32) -> bool {
    value.is_finite() && value > 0.0
}

impl FileV1 {
    fn from_state(state: &PreferencesState) -> Self {
        Self {
            version: PreferencesState::VERSION,
            window: state.window.map(|w| WindowV1 {
                width: Some(w.width),
                height: Some(w.height),
                maximized: w.maximized,
            }),
            view: ViewV1 {
                zoom_percent: i64::from(state.zoom.percent()),
                theme: theme_key(state.theme).to_owned(),
                rail_collapsed: state.rail_collapsed,
            },
            findings: FindingsV1 {
                column_widths: state
                    .findings_column_widths
                    .iter()
                    .map(|(c, w)| (column_key(*c).to_owned(), *w))
                    .collect(),
            },
            compare: CompareV1 {
                split_ratio: state.compare_split_ratio,
                wrap: state.compare_wrap,
                linked_scroll: state.compare_linked_scroll,
            },
            scan_setup: ScanSetupV1 {
                folders: state
                    .scan_setup
                    .folders
                    .iter()
                    .map(FolderV1::from_folder)
                    .collect(),
                file_types: state.scan_setup.file_types.clone(),
            },
            matching_rules: state.saved_rules.map(|r| RulesV1 {
                mode: Some(mode_key(r.mode).to_owned()),
                minimum_similarity: Some(i64::from(r.minimum_similarity.get())),
                // TOML integers are i64. A revision past i64::MAX (never
                // reached by counting saves) is left out rather than failing
                // the whole write; the next load then drops the set.
                revision: i64::try_from(r.revision.get()).ok(),
                ignore: Some(IgnoreV1 {
                    whitespace: Some(r.ignore.whitespace),
                    line_endings: Some(r.ignore.line_endings),
                    letter_case: Some(r.ignore.letter_case),
                    punctuation: Some(r.ignore.punctuation),
                }),
            }),
        }
    }

    /// The state this file describes, each invalid value replaced by its
    /// default with a warning (the per-field rule in the module docs).
    fn into_state(self) -> PreferencesState {
        let defaults = PreferencesState::default();

        let window = self.window.and_then(|w| match (w.width, w.height) {
            (Some(width), Some(height)) if usable_extent(width) && usable_extent(height) => {
                Some(WindowPreference {
                    width,
                    height,
                    maximized: w.maximized,
                })
            }
            (width, height) => {
                tracing::warn!(?width, ?height, "stored window size ignored");
                None
            }
        });

        let zoom = u16::try_from(self.view.zoom_percent)
            .ok()
            .and_then(Zoom::from_percent)
            .unwrap_or_else(|| {
                tracing::warn!(
                    percent = self.view.zoom_percent,
                    "stored zoom off the grid; ignored"
                );
                defaults.zoom
            });

        let theme = theme_from_key(&self.view.theme).unwrap_or_else(|| {
            tracing::warn!(theme = %FileText(&self.view.theme), "unknown stored theme; ignored");
            defaults.theme
        });

        let mut findings_column_widths = BTreeMap::new();
        for (key, width) in self.findings.column_widths {
            match column_from_key(&key) {
                Some(column) if usable_extent(width) => {
                    findings_column_widths.insert(column, width);
                }
                Some(_) => {
                    tracing::warn!(column = %FileText(&key), width, "stored column width ignored");
                }
                None => {
                    tracing::warn!(column = %FileText(&key), "unknown column in preferences; ignored");
                }
            }
        }

        let split = self.compare.split_ratio;
        let compare_split_ratio = if split.is_finite() && (0.0..=1.0).contains(&split) {
            split
        } else {
            tracing::warn!(split, "stored compare split ignored");
            defaults.compare_split_ratio
        };

        let scan_setup = ScanSetup {
            folders: self
                .scan_setup
                .folders
                .into_iter()
                .filter_map(FolderV1::into_folder)
                .collect(),
            file_types: self.scan_setup.file_types,
        };

        let saved_rules = self.matching_rules.and_then(|r| match r.into_rules() {
            Ok(rules) => Some(rules),
            Err(reason) => {
                tracing::warn!(reason = %FileText(&reason), "stored matching rules ignored");
                None
            }
        });

        PreferencesState {
            version: PreferencesState::VERSION,
            window,
            zoom,
            theme,
            rail_collapsed: self.view.rail_collapsed,
            findings_column_widths,
            compare_split_ratio,
            compare_wrap: self.compare.wrap,
            compare_linked_scroll: self.compare.linked_scroll,
            scan_setup,
            saved_rules,
        }
    }
}

impl FolderV1 {
    fn from_folder(folder: &ScanFolder) -> Self {
        let (path, path_os) = match folder.path.to_str() {
            Some(text) => (Some(text.to_owned()), None),
            None => (None, Some(folder.path.clone().into_os_string())),
        };
        Self {
            path,
            path_os,
            protect: folder.protect,
        }
    }

    /// The folder, or `None` with a warning when it names no usable path;
    /// the rest of the setup is kept.
    fn into_folder(self) -> Option<ScanFolder> {
        let path = match (self.path, self.path_os) {
            (Some(text), _) => PathBuf::from(text),
            (None, Some(os)) => PathBuf::from(os),
            (None, None) => {
                tracing::warn!("stored scan folder without a path; ignored");
                return None;
            }
        };
        Some(ScanFolder {
            path,
            protect: self.protect,
        })
    }
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::sync::{Arc, Mutex};

    use fuzzy_dedupe_domain::{MatchMode, Permille};

    use super::{FileText, FileV1, LOGGED_TEXT_MAX, Rejected, parse};
    use crate::presentation::state::{PreferencesState, ThemeOverride, WindowPreference};
    use crate::ui::theme::Zoom;

    #[derive(Clone, Default)]
    struct Captured(Arc<Mutex<Vec<u8>>>);

    impl io::Write for Captured {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0
                .lock()
                .map_err(|_| io::Error::other("poisoned"))?
                .extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// `parse` of `text`, and the warnings it logged.
    fn parse_logged(text: &str) -> (Result<PreferencesState, Rejected>, String) {
        let log = Captured::default();
        let writer = log.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish();
        let parsed = tracing::subscriber::with_default(subscriber, || parse(text.as_bytes()));
        let text = String::from_utf8(log.0.lock().expect("log lock").clone()).expect("UTF-8");
        (parsed, text)
    }

    /// A readable file: the state, after checking a warning was logged.
    fn loaded_with_warning(text: &str) -> PreferencesState {
        let (parsed, log) = parse_logged(text);
        let Ok(state) = parsed else {
            panic!("whole file rejected for one value:\n{text}");
        };
        assert!(log.contains("WARN"), "no warning for:\n{text}");
        state
    }

    /// The other preferences the fixtures carry, so each test also proves
    /// the bad value did not discard the rest.
    const REST: &str = "[compare]\nwrap = true\n";

    #[test]
    fn a_window_without_a_height_is_no_remembered_window() {
        let state = loaded_with_warning(&format!(
            "version = 1\n{REST}[window]\nwidth = 1400.0\nmaximized = true\n"
        ));
        assert_eq!(state.window, None);
        assert!(state.compare_wrap);
    }

    #[test]
    fn a_window_without_a_width_is_no_remembered_window() {
        let state = loaded_with_warning(&format!("version = 1\n{REST}[window]\nheight = 800.0\n"));
        assert_eq!(state.window, None);
        assert!(state.compare_wrap);
    }

    #[test]
    fn a_window_without_maximized_is_not_maximized() {
        let (parsed, _) = parse_logged("version = 1\n[window]\nwidth = 1400.0\nheight = 800.0\n");
        let state = parsed.expect("readable");
        assert_eq!(
            state.window,
            Some(WindowPreference {
                width: 1400.0,
                height: 800.0,
                maximized: false,
            })
        );
    }

    #[test]
    fn an_unknown_theme_falls_back_alone() {
        let state = loaded_with_warning(&format!(
            "version = 1\n{REST}[view]\ntheme = \"sepia\"\nzoom_percent = 120\n"
        ));
        assert_eq!(state.theme, PreferencesState::default().theme);
        assert_eq!(state.zoom, Zoom::from_percent(120).expect("on the grid"));
        assert!(state.compare_wrap);
    }

    #[test]
    fn an_out_of_range_zoom_falls_back_alone() {
        let state = loaded_with_warning(&format!(
            "version = 1\n{REST}[view]\nzoom_percent = 70000\ntheme = \"dark\"\n"
        ));
        assert_eq!(state.zoom, PreferencesState::default().zoom);
        assert_eq!(state.theme, ThemeOverride::Dark);
        assert!(state.compare_wrap);
    }

    #[test]
    fn a_negative_zoom_falls_back_alone() {
        let state = loaded_with_warning(&format!("version = 1\n{REST}[view]\nzoom_percent = -5\n"));
        assert_eq!(state.zoom, PreferencesState::default().zoom);
        assert!(state.compare_wrap);
    }

    const IGNORE: &str = "[matching_rules.ignore]\nwhitespace = true\nline_endings = true\n\
                          letter_case = false\npunctuation = false\n";

    #[test]
    fn a_complete_rule_set_loads() {
        let (parsed, _) = parse_logged(&format!(
            "version = 1\n[matching_rules]\nmode = \"exact_only\"\nminimum_similarity = 850\n\
             revision = 3\n{IGNORE}"
        ));
        let rules = parsed.expect("readable").saved_rules.expect("a set");
        assert_eq!(rules.mode, MatchMode::ExactOnly);
        assert_eq!(
            rules.minimum_similarity,
            Permille::new(850).expect("in range")
        );
        assert_eq!(rules.revision.get(), 3);
        assert!(rules.ignore.whitespace && !rules.ignore.punctuation);
    }

    #[test]
    fn an_out_of_range_similarity_drops_only_the_rule_set() {
        let state = loaded_with_warning(&format!(
            "version = 1\n{REST}[matching_rules]\nmode = \"exact_only\"\n\
             minimum_similarity = 70000\nrevision = 3\n{IGNORE}"
        ));
        assert_eq!(state.saved_rules, None);
        assert!(state.compare_wrap);
    }

    #[test]
    fn an_unknown_mode_drops_only_the_rule_set() {
        let state = loaded_with_warning(&format!(
            "version = 1\n{REST}[matching_rules]\nmode = \"telepathic\"\n\
             minimum_similarity = 850\nrevision = 3\n{IGNORE}"
        ));
        assert_eq!(state.saved_rules, None);
        assert!(state.compare_wrap);
    }

    #[test]
    fn a_rule_set_missing_a_key_drops_only_the_rule_set() {
        let state = loaded_with_warning(&format!(
            "version = 1\n{REST}[matching_rules]\nmode = \"exact_only\"\nrevision = 3\n{IGNORE}"
        ));
        assert_eq!(state.saved_rules, None);
        assert!(state.compare_wrap);
    }

    #[test]
    fn a_rule_set_missing_an_ignore_key_drops_only_the_rule_set() {
        let state = loaded_with_warning(&format!(
            "version = 1\n{REST}[matching_rules]\nmode = \"exact_only\"\n\
             minimum_similarity = 850\nrevision = 3\n[matching_rules.ignore]\nwhitespace = true\n"
        ));
        assert_eq!(state.saved_rules, None);
        assert!(state.compare_wrap);
    }

    #[test]
    fn a_negative_revision_drops_only_the_rule_set() {
        let state = loaded_with_warning(&format!(
            "version = 1\n{REST}[matching_rules]\nmode = \"exact_only\"\n\
             minimum_similarity = 850\nrevision = -1\n{IGNORE}"
        ));
        assert_eq!(state.saved_rules, None);
        assert!(state.compare_wrap);
    }

    /// The other half of the doc's rule: a value of the wrong TOML type
    /// still makes the whole file unreadable.
    #[test]
    fn a_wrong_typed_theme_is_unreadable() {
        let (parsed, _) = parse_logged("version = 1\n[view]\ntheme = 5\n");
        assert!(matches!(parsed, Err(Rejected::Unreadable(_))));
    }

    /// The cap counts escaped characters, so an escape cannot push a field
    /// past it, and a cut never splits an escape.
    #[test]
    fn file_text_escapes_and_caps() {
        let fits = "a".repeat(LOGGED_TEXT_MAX);
        assert_eq!(FileText(&fits).to_string(), fits);
        let over = format!("{}\nb", "a".repeat(LOGGED_TEXT_MAX - 2));
        let shown = FileText(&over).to_string();
        assert_eq!(shown.chars().count(), LOGGED_TEXT_MAX - 1);
        assert_eq!(shown, format!("{}…", "a".repeat(LOGGED_TEXT_MAX - 2)));
        assert_eq!(FileText("x\r\n\u{1b}").to_string(), "x\\r\\n\\u{1b}");
    }

    /// What `store` writes reads back unchanged, every optional key filled.
    #[test]
    fn a_written_file_reads_back() {
        let state = PreferencesState {
            window: Some(WindowPreference {
                width: 1440.0,
                height: 870.0,
                maximized: true,
            }),
            theme: ThemeOverride::Light,
            saved_rules: Some(fuzzy_dedupe_domain::MatchingRules {
                mode: MatchMode::ExactAndFuzzy,
                minimum_similarity: Permille::new(853).expect("in range"),
                ignore: fuzzy_dedupe_domain::IgnoreOptions {
                    whitespace: true,
                    line_endings: false,
                    letter_case: true,
                    punctuation: false,
                },
                revision: fuzzy_dedupe_domain::RulesRevision::new(7),
            }),
            ..PreferencesState::default()
        };
        let text = toml::to_string(&FileV1::from_state(&state)).expect("serializes");
        let (parsed, log) = parse_logged(&text);
        assert_eq!(parsed.ok(), Some(state), "{text}");
        assert!(!log.contains("WARN"), "{log}");
    }
}
