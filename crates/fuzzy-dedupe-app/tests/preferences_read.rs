// SPDX-FileCopyrightText: 2026 L3Digital LLC
// SPDX-License-Identifier: GPL-3.0-only

//! How `preferences::load` reads `preferences.toml` (C-08 error rules): an
//! absent file is a silent first start, a plain file within
//! `MAX_FILE_SIZE` loads, and an oversize file or a link at the name is
//! unreadable, giving the defaults with one warning and leaving the file
//! (or the link's target) untouched.
//!
//! The module is named `preferences_read` so `-E 'test(preferences)'` still
//! selects it with the rest of the preferences suite. Scratch directories
//! live under `CARGO_TARGET_TMPDIR`, files are placed through the app-owned
//! writer (C-09 bars `std::fs` writes in tests), and the link case reads the
//! platform crate's committed `linked-config` fixture, because no test may
//! create a link.

mod preferences_read {
    use std::io::{self, Write};
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};
    use std::time::{SystemTime, UNIX_EPOCH};

    use fuzzy_dedupe_app::presentation::preferences::{self, FILE_NAME, MAX_FILE_SIZE};
    use fuzzy_dedupe_app::presentation::state::PreferencesState;
    use fuzzy_dedupe_app::ui::theme::Zoom;
    use fuzzy_dedupe_platform::app_files::AppFiles;
    use fuzzy_dedupe_platform::dirs::AppDirs;

    /// A `tracing` writer that keeps everything written to it.
    #[derive(Clone, Default)]
    struct Captured(Arc<Mutex<Vec<u8>>>);

    impl Write for Captured {
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    /// `preferences::load` under a capturing subscriber: the result and
    /// every warning line it logged.
    fn load_logged(dirs: &AppDirs) -> (PreferencesState, Vec<String>) {
        let log = Captured::default();
        let writer = log.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_ansi(false)
            .with_writer(move || writer.clone())
            .finish();
        let loaded = tracing::subscriber::with_default(subscriber, || preferences::load(dirs));
        let text = String::from_utf8_lossy(&log.0.lock().unwrap()).into_owned();
        let warnings = text
            .lines()
            .filter(|line| line.contains("WARN"))
            .map(str::to_owned)
            .collect();
        (loaded, warnings)
    }

    fn config_dirs(config: PathBuf, home: &Path) -> AppDirs {
        AppDirs::resolve(
            move |var| (var == "XDG_CONFIG_HOME").then(|| config.clone().into_os_string()),
            home,
        )
    }

    /// Fresh directories, unique per run because tests may not delete what
    /// an earlier run left behind.
    fn dirs_for(name: &str) -> AppDirs {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after 1970")
            .as_nanos();
        let root = Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join("preferences-read")
            .join(format!("{name}-{nanos}"));
        config_dirs(root.join("config"), &root.join("home"))
    }

    fn file_path(dirs: &AppDirs) -> PathBuf {
        dirs.config_dir().join(FILE_NAME)
    }

    fn place_file(dirs: &AppDirs, contents: &[u8]) {
        AppFiles::new(dirs)
            .write_atomic(&file_path(dirs), contents)
            .expect("fixture file written");
    }

    /// A valid version 1 file at 110 % zoom, padded with a TOML comment to
    /// exactly `len` bytes, so the size cap is tested on a file that would
    /// otherwise load.
    fn padded_file(len: u64) -> Vec<u8> {
        let mut bytes = b"version = 1\n[view]\nzoom_percent = 110\n#".to_vec();
        let len = usize::try_from(len).expect("fits in memory");
        bytes.resize(len - 1, b'x');
        bytes.push(b'\n');
        bytes
    }

    fn zoom_110() -> PreferencesState {
        PreferencesState {
            zoom: Zoom::from_percent(110).expect("on the grid"),
            ..PreferencesState::default()
        }
    }

    #[test]
    fn preferences_read_absent_file_is_a_silent_first_start() {
        let dirs = dirs_for("absent");
        let (loaded, warnings) = load_logged(&dirs);
        assert_eq!(loaded, PreferencesState::default());
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    #[test]
    fn preferences_read_a_file_at_the_cap_loads() {
        let dirs = dirs_for("at-cap");
        place_file(&dirs, &padded_file(MAX_FILE_SIZE));
        let (loaded, warnings) = load_logged(&dirs);
        assert_eq!(loaded, zoom_110());
        assert!(warnings.is_empty(), "{warnings:?}");
    }

    #[test]
    fn preferences_read_an_oversize_file_is_unreadable_and_kept() {
        let dirs = dirs_for("oversize");
        // One byte over: the same valid content, so only the cap rejects it.
        let contents = padded_file(MAX_FILE_SIZE + 1);
        place_file(&dirs, &contents);
        let (loaded, warnings) = load_logged(&dirs);
        assert_eq!(loaded, PreferencesState::default());
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        assert!(
            warnings[0].contains("preferences unreadable") && warnings[0].contains("larger than"),
            "{warnings:?}"
        );
        assert_eq!(
            std::fs::read(file_path(&dirs)).expect("file still there"),
            contents
        );
    }

    #[test]
    fn preferences_read_a_link_at_the_file_name_is_not_followed() {
        // Spelled through `parent`, not `..`: the app-owned writer refuses a
        // path with a `..` component, so the root must be spelled without.
        let fixtures = Path::new(env!("CARGO_MANIFEST_DIR"))
            .parent()
            .expect("crates/")
            .join("fuzzy-dedupe-platform/fixtures/linked-config");
        let dirs = config_dirs(fixtures.join("config"), &fixtures.join("home"));
        let link = file_path(&dirs);
        let meta = std::fs::symlink_metadata(&link).expect("fixture present");
        assert!(
            meta.file_type().is_symlink(),
            "{} must be a symbolic link; was the checkout dereferenced?",
            link.display()
        );
        let decoy = fixtures.join("decoy-dir/target.toml");
        let before = std::fs::read(&decoy).expect("read decoy");

        let (loaded, warnings) = load_logged(&dirs);
        assert_eq!(loaded, PreferencesState::default());
        assert_eq!(warnings.len(), 1, "{warnings:?}");
        // The refusal's own wording, not the "no version" a followed read of
        // the decoy would report: the decoy is TOML without a version, so a
        // bare "unreadable" would pass even if the link were followed.
        assert!(
            warnings[0].contains("preferences unreadable") && warnings[0].contains("not followed"),
            "{warnings:?}"
        );
        assert_eq!(std::fs::read(&decoy).expect("read decoy"), before);
    }
}
