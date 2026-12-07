// SPDX-FileCopyrightText: 2026 L3Digital LLC
// SPDX-License-Identifier: GPL-3.0-only

//! Requests the engine refuses (ledger 15): what Review cleanup shows when
//! its plan request or its confirmed run is not admitted, and that a
//! refused Start scan leaves the current review's decisions alone.
//!
//! The rig runs the app's frame order over its public seams, as
//! `cleanup_dialog.rs` does: drain engine events into `events::apply`, poll
//! the services, draw the dialog host, then dispatch the frame's intents and
//! their follow-ups through `commands::dispatch`, on the real `Engine` with
//! the design scenario adopted. While `refuse` is set, every intent that
//! submits an engine request is answered with that refusal through
//! `commands::settle_submit`, the dispatcher's own handling of a submit
//! answer, instead of reaching the engine: the facade has no injectable busy
//! state, and its dispatcher drains the job channel too fast for a test to
//! hold it full.

mod refused_requests {
    use std::path::Path;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    use egui::Vec2;
    use egui::accesskit::Role;
    use egui_kittest::Harness;
    use egui_kittest::kittest::{NodeT, Queryable};
    use fuzzy_dedupe_app::app::adopt_scenario;
    use fuzzy_dedupe_app::presentation::commands::{self, IntentQueue, Services, UiIntent};
    use fuzzy_dedupe_app::presentation::events;
    use fuzzy_dedupe_app::presentation::state::{
        CleanupPhase, DialogKind, DialogSubject, PresentationState,
    };
    use fuzzy_dedupe_app::ui::widgets::dialog_host;
    use fuzzy_dedupe_app::ui::{glyphs, theme};
    use fuzzy_dedupe_domain::{MemberDecision, PlanRevision, ScanFolder, ScanSetup};
    use fuzzy_dedupe_engine::fixtures::ScenarioKind;
    use fuzzy_dedupe_engine::service::{
        Engine, EngineConfig, EngineRequest, ExecuteApprovedPlan, SubmitError,
    };
    use fuzzy_dedupe_platform::dirs::AppDirs;
    use fuzzy_dedupe_platform::open::{Location, OpenHandle, Opener};
    use fuzzy_dedupe_platform::picker::{FolderPicker, PickHandle, PickOutcome, PickRequest};

    /// Step bound for every `Harness::run` here; see `cleanup_dialog.rs`
    /// for why it is 16, not kittest's default of 4. Keep the copies equal.
    const SETTLE_STEPS: u64 = 16;
    /// Outer bound on any wait for engine events.
    const TIMEOUT: Duration = Duration::from_secs(30);
    const BUILDING: &str = "Building the cleanup plan…";
    const NOT_BUILT: &str = "The cleanup plan was not built.";
    const NOT_STARTED: &str = "The move to Trash did not start; nothing was moved.";
    /// The design scenario's plan: three targets, none blocked.
    const CONFIRM: &str = "Move 3 files to Trash";

    struct NoOpener;

    impl Opener for NoOpener {
        fn open(&self, _: Location, notify: Box<dyn FnOnce() + Send>) -> OpenHandle {
            notify();
            OpenHandle::ready(Ok(()))
        }
    }

    struct DismissPicker;

    impl FolderPicker for DismissPicker {
        fn pick_folders(&self, _: PickRequest, notify: Box<dyn FnOnce() + Send>) -> PickHandle {
            PickHandle::spawn(|| PickOutcome::Dismissed, notify)
        }
    }

    struct Rig {
        state: PresentationState,
        services: Services,
        intents: IntentQueue,
        /// The answer every submitting intent gets instead of the engine's.
        refuse: Option<SubmitError>,
        /// Every `ExecuteApprovedPlan` that reached the engine, in order.
        executed: Vec<PlanRevision>,
        /// The harness runs a frame while it is built, before the theme is
        /// installed; the rig draws nothing until then.
        ready: bool,
    }

    impl Rig {
        fn frame(&mut self, ui: &egui::Ui) {
            if !self.ready {
                return;
            }
            let ctx = ui.ctx().clone();
            for event in self.services.engine.drain_events(256) {
                events::apply(&mut self.state, event);
            }
            self.services.poll(&mut self.state);
            dialog_host::begin_frame(&ctx, &mut self.state.dialog);
            dialog_host::show(&ctx, &mut self.state, &mut self.intents);
            let mut intents = self.intents.drain();
            for _ in 0..4 {
                if intents.is_empty() {
                    break;
                }
                let mut followups = IntentQueue::default();
                for intent in intents {
                    match self.refuse {
                        Some(err) if intent.engine_request().is_some() => {
                            commands::settle_submit(
                                &intent,
                                Err(err),
                                &mut self.state,
                                &mut self.services,
                                &mut followups,
                            );
                        }
                        _ => {
                            if let Some(EngineRequest::ExecuteApprovedPlan(ExecuteApprovedPlan {
                                plan,
                            })) = intent.engine_request()
                            {
                                self.executed.push(plan);
                            }
                            commands::dispatch(
                                intent,
                                &mut self.state,
                                &mut self.services,
                                &ctx,
                                &mut followups,
                            );
                        }
                    }
                }
                intents = followups.drain();
                ctx.request_repaint();
            }
        }
    }

    type Popup = Harness<'static, Rig>;

    fn launch(name: &str) -> Popup {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("clock after 1970")
            .as_nanos();
        let root = Path::new(env!("CARGO_TARGET_TMPDIR"))
            .join("refused_requests")
            .join(format!("{name}-{nanos}"));
        let engine = Engine::new(EngineConfig::default()).expect("engine starts");
        let mut services = Services::new(
            engine,
            Box::new(NoOpener),
            Box::new(DismissPicker),
            AppDirs::resolve(|_| None, &root.join("home")),
        );
        let mut state = PresentationState::default();
        adopt_scenario(&mut services, &mut state, ScenarioKind::Design);
        let rig = Rig {
            state,
            services,
            intents: IntentQueue::default(),
            refuse: None,
            executed: Vec::new(),
            ready: false,
        };
        let mut harness = Harness::builder()
            .with_max_steps(SETTLE_STEPS)
            .with_size(Vec2::new(1280.0, 800.0))
            .build_ui_state(|ui, rig: &mut Rig| rig.frame(ui), rig);
        theme::install(&harness.ctx, Vec::new());
        glyphs::install(&harness.ctx);
        harness.state_mut().ready = true;
        harness.run();
        harness
    }

    fn open(h: &mut Popup, kind: DialogKind) {
        h.state_mut().intents.push(UiIntent::OpenDialog {
            kind,
            subject: DialogSubject::None,
            invoker: None,
        });
        h.run();
        assert_eq!(
            h.state().state.dialog.dialog().map(|d| d.kind),
            Some(kind),
            "the popup opened"
        );
    }

    /// Steps until `done` holds, draining engine events each frame.
    fn step_until(h: &mut Popup, what: &str, done: impl Fn(&PresentationState) -> bool) {
        let deadline = Instant::now() + TIMEOUT;
        while !done(&h.state().state) {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            h.step();
        }
    }

    #[test]
    fn refused_requests_a_refused_plan_says_so_and_try_again_builds_it() {
        let mut h = launch("plan-busy");
        h.state_mut().refuse = Some(SubmitError::Busy);
        open(&mut h, DialogKind::Cleanup);

        // Nothing was admitted, so nothing is being built.
        assert_ne!(h.state().state.operation.phase, CleanupPhase::Building);
        assert!(
            h.query_by_label(BUILDING).is_none(),
            "a refused plan request is shown as building"
        );
        h.get_by_label(NOT_BUILT);
        h.get_by_label(commands::submit_error_text(SubmitError::Busy));

        // The queue drained: asking again goes through Building to Review.
        h.state_mut().refuse = None;
        h.get_by_role_and_label(Role::Button, "Try again").click();
        // The frame that dispatches the admitted request ends Building: the
        // plan can only be applied by a later frame's event drain.
        step_until(&mut h, "the admitted request", |s| {
            s.operation.refused.is_none()
        });
        assert_eq!(h.state().state.operation.phase, CleanupPhase::Building);
        step_until(&mut h, "the plan", |s| {
            s.operation.phase == CleanupPhase::Review
        });
        h.run();
        assert!(h.query_by_label(NOT_BUILT).is_none());
        assert!(h.query_by_label(BUILDING).is_none());
        assert!(
            h.query_by_role_and_label(Role::Button, "Try again")
                .is_none(),
            "Try again belongs to the refused state only"
        );
    }

    #[test]
    fn refused_requests_a_refused_start_scan_keeps_every_review_decision() {
        let mut h = launch("start-busy");
        // An existing folder, so Start scan's own checks pass and only the
        // engine can refuse it.
        let folder = Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        h.state_mut().state.preferences.scan_setup = ScanSetup {
            folders: vec![ScanFolder {
                path: folder,
                protect: false,
            }],
            file_types: Vec::new(),
        };
        let before = h.state().state.clone();
        assert!(before.queue.queued_count() > 0, "the design queue");
        assert!(
            before
                .queue
                .decisions
                .values()
                .any(|d| *d == MemberDecision::Kept),
            "the design scenario holds a Kept decision"
        );

        h.state_mut().refuse = Some(SubmitError::Busy);
        open(&mut h, DialogKind::NewScan);
        h.get_by_role_and_label(Role::Button, "Start scan").click();
        h.run();
        let s = &h.state().state;
        assert_eq!(s.dialog.dialog(), None, "Start scan closed the popup");
        assert_eq!(s.queue.entries, before.queue.entries, "the queue is kept");
        assert_eq!(s.queue.decisions, before.queue.decisions, "decisions kept");
        let view = s.queue.view.as_ref().expect("view");
        assert_eq!(
            view.queue.len(),
            before.queue.queued_count(),
            "the review service's queue is kept"
        );
        assert_eq!(s.scan.scan, before.scan.scan, "no scan was started");
        assert_eq!(
            s.status.as_ref().map(|m| m.text.as_str()),
            Some(commands::submit_error_text(SubmitError::Busy)),
            "the status bar says why nothing started"
        );
        // The form input is kept for the next try; it is not a decision.
        assert_eq!(
            s.preferences.scan_setup, before.preferences.scan_setup,
            "the setup is stored"
        );

        // Admitted, Start scan clears the replaced scan's decisions as
        // before.
        h.state_mut().refuse = None;
        open(&mut h, DialogKind::NewScan);
        h.get_by_role_and_label(Role::Button, "Start scan").click();
        h.run();
        let s = &h.state().state;
        assert_ne!(s.scan.scan, before.scan.scan, "a new scan was admitted");
        assert!(s.queue.entries.is_empty(), "the queue is cleared");
        assert!(
            !s.queue
                .decisions
                .values()
                .any(|d| matches!(d, MemberDecision::Kept | MemberDecision::Queued)),
            "the decisions are cleared"
        );
    }

    #[test]
    fn refused_requests_a_stopped_engine_offers_no_try_again() {
        let mut h = launch("plan-stopped");
        h.state_mut().refuse = Some(SubmitError::Stopped);
        open(&mut h, DialogKind::Cleanup);
        h.get_by_label(NOT_BUILT);
        h.get_by_label(commands::submit_error_text(SubmitError::Stopped));
        assert!(
            h.query_by_role_and_label(Role::Button, "Try again")
                .is_none(),
            "asking a stopped engine again cannot succeed"
        );
        h.get_by_role_and_label(Role::Button, "Cancel");
    }

    fn confirm_enabled(h: &Popup) -> bool {
        h.query_by_role_and_label(Role::Button, CONFIRM)
            .is_some_and(|b| !b.accesskit_node().is_disabled())
    }

    /// Opens Review cleanup on an admitting engine and waits for its plan.
    fn review_plan(h: &mut Popup) -> PlanRevision {
        open(h, DialogKind::Cleanup);
        step_until(h, "the plan", |s| s.operation.phase == CleanupPhase::Review);
        h.run();
        assert!(confirm_enabled(h), "the plan is offered for confirmation");
        h.state().state.operation.revision.expect("a plan")
    }

    #[test]
    fn refused_requests_a_refused_run_says_so_and_confirm_runs_it_once() {
        let mut h = launch("execute-busy");
        let plan = review_plan(&mut h);

        h.state_mut().refuse = Some(SubmitError::Busy);
        h.get_by_role_and_label(Role::Button, CONFIRM)
            .click_accesskit();
        h.run();
        // The popup is modal, so the status bar's copy of the reason sits
        // behind it: the popup itself must say nothing started, and why.
        h.get_by_label(NOT_STARTED);
        h.get_by_label(commands::submit_error_text(SubmitError::Busy));
        assert_eq!(h.state().state.operation.phase, CleanupPhase::Review);
        assert!(h.state().executed.is_empty(), "nothing reached the engine");
        assert!(
            confirm_enabled(&h),
            "a Busy refusal can pass, so the plan can be confirmed again"
        );

        // The queue drained: confirming again starts the run, once.
        h.state_mut().refuse = None;
        h.get_by_role_and_label(Role::Button, CONFIRM)
            .click_accesskit();
        h.step();
        assert_eq!(h.state().executed, [plan], "one admitted submission");
        assert!(h.state().state.operation.refused.is_none());
        // The frame that dispatched the click drew the popup before the
        // answer; the next frame draws what the answer left.
        h.step();
        assert!(
            h.query_by_label(NOT_STARTED).is_none(),
            "the refusal is not shown over the admitted run"
        );
        // A further press while the run is admitted reaches nothing: a
        // button still labelled for the plan is disabled; once the phase is
        // Running it reads "Moving…", and the simulated run may already
        // have ended and removed it.
        if let Some(again) = h.query_by_role_and_label(Role::Button, CONFIRM) {
            assert!(again.accesskit_node().is_disabled(), "single flight");
            again.click_accesskit();
        }
        step_until(&mut h, "the run's end", |s| {
            s.operation.phase == CleanupPhase::Finished
        });
        h.run();
        assert_eq!(h.state().executed, [plan], "the run started exactly once");
        assert_ne!(
            h.state().state.status.as_ref().map(|m| m.text.as_str()),
            Some("That plan was already run or replaced; nothing was moved."),
            "the engine never saw a second confirmation"
        );
    }

    #[test]
    fn refused_requests_a_stopped_engine_leaves_no_enabled_confirm() {
        let mut h = launch("execute-stopped");
        review_plan(&mut h);

        h.state_mut().refuse = Some(SubmitError::Stopped);
        h.get_by_role_and_label(Role::Button, CONFIRM)
            .click_accesskit();
        h.run();
        h.get_by_label(NOT_STARTED);
        h.get_by_label(commands::submit_error_text(SubmitError::Stopped));
        assert!(
            !confirm_enabled(&h),
            "confirming again with a stopped engine cannot succeed"
        );
        assert!(h.state().executed.is_empty());
        h.get_by_role_and_label(Role::Button, "Cancel");
    }
}
