// SPDX-FileCopyrightText: 2026 L3Digital LLC
// SPDX-License-Identifier: GPL-3.0-only

//! The New scan popup's "Folder not found" flag follows the folder list:
//! a folder added through the picker is checked as it is now, and a removed
//! folder takes its flag with it (issue #66, ledger 15).
//!
//! The popup is drawn alone, body then footer as the dialog host draws
//! them, headless through `egui_kittest`; a test hands it picked folders
//! the way the picker's delivery does: probed for existence by
//! `commands::probe_picked`, then through `DialogCx::picked_folders`, or,
//! to prove `show` never probes again, with a delivered result that
//! contradicts the disk. A folder that must exist is created under
//! `CARGO_TARGET_TMPDIR`; nothing else on disk is touched.

mod new_scan_folders {
    use std::path::{Path, PathBuf};
    use std::time::{SystemTime, UNIX_EPOCH};

    use egui::Vec2;
    use egui::accesskit::Role;
    use egui_kittest::Harness;
    use egui_kittest::kittest::Queryable;
    use fuzzy_dedupe_app::presentation::commands::{self, IntentQueue, UiIntent};
    use fuzzy_dedupe_app::presentation::state::{
        CompareState, DialogSubject, FindingsState, OperationState, PickedFolder, PreferencesState,
        QueueState, ScanState,
    };
    use fuzzy_dedupe_app::ui::dialogs::{DialogCx, new_scan};
    use fuzzy_dedupe_app::ui::{glyphs, theme};
    use fuzzy_dedupe_domain::{
        IgnoreOptions, MatchMode, MatchingRules, Permille, RulesRevision, ScanFolder, ScanSetup,
    };

    /// What the popup reads and writes, owned across frames.
    struct Rig {
        preferences: PreferencesState,
        scan: ScanState,
        queue: QueueState,
        findings: FindingsState,
        compare: CompareState,
        operation: OperationState,
        subject: DialogSubject,
        picked: Option<Vec<PickedFolder>>,
        intents: IntentQueue,
        draft: Option<new_scan::Draft>,
        /// The harness runs a frame while it is built, before the theme is
        /// installed; the rig draws nothing until then.
        ready: bool,
    }

    impl Rig {
        fn frame(&mut self, ui: &mut egui::Ui) {
            if !self.ready {
                return;
            }
            let mut cx = DialogCx {
                subject: &self.subject,
                findings: &self.findings,
                compare: &self.compare,
                queue: &self.queue,
                scan: &self.scan,
                operation: &self.operation,
                preferences: &self.preferences,
                picked_folders: &mut self.picked,
                intents: &mut self.intents,
            };
            let draft = self.draft.get_or_insert_with(|| new_scan::open(&mut cx));
            new_scan::show(ui, draft, &mut cx);
            new_scan::footer(ui, draft, &mut cx);
        }
    }

    type Popup = Harness<'static, Rig>;

    fn launch(folders: &[PathBuf]) -> Popup {
        // Saved rules, so the rules section can commit and a folder problem
        // is the only thing that could still refuse Start scan.
        let preferences = PreferencesState {
            scan_setup: ScanSetup {
                folders: folders
                    .iter()
                    .map(|path| ScanFolder {
                        path: path.clone(),
                        protect: false,
                    })
                    .collect(),
                file_types: Vec::new(),
            },
            saved_rules: Some(MatchingRules {
                mode: MatchMode::ExactOnly,
                minimum_similarity: Permille::FULL,
                ignore: IgnoreOptions {
                    whitespace: false,
                    line_endings: false,
                    letter_case: false,
                    punctuation: false,
                },
                revision: RulesRevision::new(1),
            }),
            ..PreferencesState::default()
        };
        let rig = Rig {
            preferences,
            scan: ScanState::default(),
            queue: QueueState::default(),
            findings: FindingsState::default(),
            compare: CompareState::default(),
            operation: OperationState::default(),
            subject: DialogSubject::None,
            picked: None,
            intents: IntentQueue::default(),
            draft: None,
            ready: false,
        };
        let mut harness = Harness::builder()
            .with_size(Vec2::new(640.0, 900.0))
            .build_ui_state(|ui, rig: &mut Rig| rig.frame(ui), rig);
        theme::install(&harness.ctx, Vec::new());
        glyphs::install(&harness.ctx);
        harness.state_mut().ready = true;
        harness.run();
        harness
    }

    /// A path under this test binary's scratch directory that does not
    /// exist yet.
    fn scratch(name: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after 1970")
            .as_nanos();
        Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join("new_scan_folders")
            .join(format!("{name}-{nanos}"))
    }

    /// Creates `path`, which [`scratch`] placed under `CARGO_TARGET_TMPDIR`.
    #[expect(
        clippy::disallowed_methods,
        reason = "a scratch fixture directory under CARGO_TARGET_TMPDIR (C-09 tests/**)"
    )]
    fn create(path: &Path) {
        assert!(path.starts_with(env!("CARGO_TARGET_TMPDIR")));
        std::fs::create_dir_all(path).expect("scratch directory");
    }

    fn flagged(h: &Popup) -> bool {
        h.query_by_label(new_scan::MISSING_FOLDER).is_some()
    }

    fn pick(h: &mut Popup, folders: Vec<PathBuf>) {
        h.state_mut().picked = Some(commands::probe_picked(folders));
        h.run();
    }

    fn click(h: &mut Popup, label: &str) {
        h.get_by_role_and_label(Role::Button, label).click();
        h.run();
    }

    #[test]
    fn new_scan_a_folder_removed_and_added_back_is_checked_again() {
        let folder = scratch("readded");
        let mut h = launch(std::slice::from_ref(&folder));
        assert!(flagged(&h), "missing at open");

        click(&mut h, &format!("Remove {}", new_scan::shown_path(&folder)));
        assert!(!flagged(&h), "the flag left with its folder");

        // The folder now exists and the picker returns it.
        create(&folder);
        pick(&mut h, vec![folder.clone()]);
        h.get_by_label(&new_scan::shown_path(&folder));
        assert!(!flagged(&h), "an existing folder added back is not flagged");

        click(&mut h, "Start scan");
        let sent = h.state_mut().intents.drain();
        assert!(
            sent.iter().any(|i| matches!(i, UiIntent::StartNewScan(_))),
            "Start scan is no longer blocked: {sent:?}"
        );
    }

    #[test]
    fn new_scan_a_picked_folder_that_is_missing_is_flagged() {
        let mut h = launch(&[]);
        let folder = scratch("vanished");
        pick(&mut h, vec![folder.clone()]);
        h.get_by_label(&new_scan::shown_path(&folder));
        assert!(flagged(&h), "checked when added, as at open");

        click(&mut h, "Start scan");
        let sent = h.state_mut().intents.drain();
        assert!(
            !sent.iter().any(|i| matches!(i, UiIntent::StartNewScan(_))),
            "a missing folder still blocks Start scan: {sent:?}"
        );
    }

    /// Hands the popup a pick as delivered, without `probe_picked`, so the
    /// delivered `exists` can disagree with the disk.
    fn deliver(h: &mut Popup, path: &Path, exists: bool) {
        h.state_mut().picked = Some(vec![PickedFolder {
            path: path.to_path_buf(),
            exists,
        }]);
        h.run();
    }

    // The next two tests pin spec §5.2 (drawing never calls the
    // filesystem): every other test here delivers a pick through
    // `probe_picked`, whose answer always matches the disk, so a `show` that
    // probed the folder again would pass them. Here the delivered answer
    // contradicts the disk, and only the delivered one may win.

    #[test]
    fn new_scan_an_existing_folder_delivered_as_missing_is_flagged() {
        let mut h = launch(&[]);
        let folder = scratch("present");
        create(&folder);
        deliver(&mut h, &folder, false);
        h.get_by_label(&new_scan::shown_path(&folder));
        assert!(flagged(&h), "the delivered probe result is trusted");

        click(&mut h, "Start scan");
        let sent = h.state_mut().intents.drain();
        assert!(
            !sent.iter().any(|i| matches!(i, UiIntent::StartNewScan(_))),
            "a folder delivered as missing blocks Start scan: {sent:?}"
        );
    }

    #[test]
    fn new_scan_a_missing_folder_delivered_as_present_is_not_flagged() {
        let mut h = launch(&[]);
        let folder = scratch("absent");
        deliver(&mut h, &folder, true);
        h.get_by_label(&new_scan::shown_path(&folder));
        assert!(!flagged(&h), "the delivered probe result is trusted");

        click(&mut h, "Start scan");
        let sent = h.state_mut().intents.drain();
        assert!(
            sent.iter().any(|i| matches!(i, UiIntent::StartNewScan(_))),
            "a folder delivered as present does not block Start scan: {sent:?}"
        );
    }
}
