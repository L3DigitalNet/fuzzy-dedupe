// SPDX-FileCopyrightText: 2026 L3Digital LLC
// SPDX-License-Identifier: GPL-3.0-only

//! The UI root (spec §11.8): window options, logging, engine startup,
//! bounded event ingestion and the per-frame order.
//!
//! Frame order. eframe calls [`FuzzyDedupeApp::run_logic`] (through
//! `App::logic`) before each UI pass; it never draws. It runs log expiry
//! when the injected clock's date changes, records a window resize into
//! the preferences, drains at most [`EVENT_BATCH`] engine events, collects
//! finished opens and folder picks, mirrors a newer validation view, writes
//! changed preferences (throttled) and reports to the measurement hook.
//! Then [`FuzzyDedupeApp::draw`] (through `App::ui`) restores focus,
//! applies the theme and zoom preferences, reads the global chords, draws
//! the shell and then the dialog host, and only after the whole UI pass
//! dispatches the frame's intents, plus the bounded follow-ups their
//! dispatch queues (plan D-008). Drawing therefore never calls the engine,
//! a platform adapter or the filesystem (spec §5.2).
//!
//! Logging (spec §18.5, NFR-009, plan D-015): daily files from the
//! platform's [`DailyLogWriter`] in the platform-resolved `logs/` directory,
//! behind `tracing-appender`'s non-blocking worker, at info unless
//! `RUST_LOG` says otherwise. The writer has no file-count cap; age expiry
//! is the retention rule and runs only through the C-07 [`expire_logs`], at
//! startup and at each change of date, outside the UI pass. This crate
//! holds no delete call.
//!
//! Rejected: `tracing-appender`'s own daily roller. It opens the day's
//! predictable file name with a plain append-or-create, so a symbolic or
//! hard link planted there had the app append its log to the link's
//! target. [`DailyLogWriter`] opens every file through the app-owned
//! writer, which refuses a link at the name or at the log directory.
//!
//! Cross-file contract with `fuzzy-dedupe-platform/src/log_retention.rs`:
//! the writer names each file with
//! [`log_file_name`](fuzzy_dedupe_platform::log_retention::log_file_name)
//! for the UTC date, and expiry must be given the date in the same UTC time
//! base ([`LogDate::today_utc`]). Any other naming makes every log "not
//! ours" to the expiry, so logs would silently never expire;
//! `tests/shell.rs` pins the file name.

use std::sync::Arc;
use std::time::{Duration, Instant};

use egui::{Context, ThemePreference, Vec2};
use fuzzy_dedupe_domain::QueueOrigin;
use fuzzy_dedupe_engine::fixtures::{self, ScenarioKind, SeededDecision};
use fuzzy_dedupe_engine::service::{Engine, EngineConfig, ReviewCommand, ReviewStatus};
use fuzzy_dedupe_platform::app_files::{AppFileError, AppFiles};
use fuzzy_dedupe_platform::dirs::AppDirs;
use fuzzy_dedupe_platform::fonts::{FontLookup, SystemFontLookup};
use fuzzy_dedupe_platform::log_retention::{LogDate, expire_logs};
use fuzzy_dedupe_platform::log_writer::DailyLogWriter;
use fuzzy_dedupe_platform::open::{Location, OpenError, OpenHandle, Opener, SystemOpener};
use fuzzy_dedupe_platform::picker::{FolderPicker, PortalPicker};
use tracing_subscriber::filter::{LevelFilter, Targets};
use tracing_subscriber::layer::{Layer as _, SubscriberExt as _};

use crate::measure::{FrameEvents, FrameHook, FrameReport, ScanEnd, StartupScenario};
use crate::presentation::commands::{self, IntentQueue, Services};
use crate::presentation::events;
use crate::presentation::preferences;
use crate::presentation::state::{
    PreferencesState, PresentationState, ScanStage, ThemeOverride, TimeOfDay, WindowPreference,
};
use crate::ui::theme::{self, Zoom};
use crate::ui::widgets::dialog_host;
use crate::ui::{glyphs, shell};

/// The native window title (spec §11.3); the app draws no title bar itself.
pub const APP_TITLE: &str = "Fuzzy DeDupe";
/// The window cannot shrink below this (spec §11.3, frames 01d and 02b).
pub const MIN_WINDOW_SIZE: Vec2 = Vec2::new(1024.0, 600.0);
/// The reference client area, the size of a first start (spec §11.3).
pub const DEFAULT_WINDOW_SIZE: Vec2 = Vec2::new(1600.0, 960.0);
/// Engine events taken per frame at most. A burst larger than this spreads
/// over later frames instead of stalling one (spec §11.9).
pub const EVENT_BATCH: usize = 256;

/// The native window: title, default size and minimum size.
#[must_use]
pub fn viewport() -> egui::ViewportBuilder {
    egui::ViewportBuilder::default()
        .with_title(APP_TITLE)
        .with_inner_size(DEFAULT_WINDOW_SIZE)
        .with_min_inner_size(MIN_WINDOW_SIZE)
}

/// [`viewport`] with the remembered size and maximized state, never below
/// the minimum (DR-009; no position is remembered).
///
/// The remembered size is zoom-independent (see [`unzoomed_size`]) and is
/// passed on unscaled. `egui_winit::create_winit_window_attributes`
/// multiplies it by the context's zoom factor, and eframe 0.37 creates the
/// window from a fresh context at zoom 1.0, before the app creator runs and
/// long before `apply_preferences` restores the saved zoom. Rejected:
/// storing egui's `inner_rect` size as reported, which is in points at the
/// current zoom, so any zoom but 100% reopened the window at 1/zoom of its
/// size.
#[must_use]
pub fn viewport_for(preferences: &PreferencesState) -> egui::ViewportBuilder {
    match preferences.window {
        Some(window) => viewport()
            .with_inner_size(Vec2::new(window.width, window.height).max(MIN_WINDOW_SIZE))
            .with_maximized(window.maximized),
        None => viewport(),
    }
}

/// eframe's options: [`viewport`] with eframe's own persistence left off,
/// because `preferences.toml` is the only persisted state (DR-009).
#[must_use]
pub fn native_options() -> eframe::NativeOptions {
    native_options_for(&PreferencesState::default())
}

/// [`native_options`] restoring the window from `preferences`.
#[must_use]
pub fn native_options_for(preferences: &PreferencesState) -> eframe::NativeOptions {
    eframe::NativeOptions {
        viewport: viewport_for(preferences),
        persist_window: false,
        ..Default::default()
    }
}

/// The preferences a launch starts from: `preferences.toml`, or the
/// defaults when `isolate` (measurement mode), so a run's window size
/// and every other preference are the reference ones, not the owner's.
#[must_use]
pub fn launch_preferences(dirs: &AppDirs, isolate: bool) -> PreferencesState {
    if isolate {
        PreferencesState::default()
    } else {
        preferences::load(dirs)
    }
}

/// The current date in the log writer's time base (UTC). Injected so tests can
/// move the date across a rollover.
pub trait Clock {
    fn today(&self) -> LogDate;
}

/// Today's UTC date, matching [`DailyLogWriter`]'s daily file names.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemClock;

impl Clock for SystemClock {
    fn today(&self) -> LogDate {
        LogDate::today_utc()
    }
}

/// One log-expiry pass for the given current date.
pub type LogExpiry = Box<dyn FnMut(LogDate)>;

/// Expiry through the C-07 [`expire_logs`]. Never panics: an
/// [`fuzzy_dedupe_platform::log_retention::ExpiryError`] or a file that
/// could not be deleted is logged and retried at the next pass.
#[must_use]
pub fn platform_log_expiry(dirs: AppDirs) -> LogExpiry {
    Box::new(move |today| match expire_logs(&dirs, today) {
        Ok(report) => {
            for (name, err) in &report.failed {
                tracing::warn!(file = %name, %err, "expired log not deleted");
            }
            if !report.deleted.is_empty() {
                tracing::info!(deleted = ?report.deleted, "expired logs deleted");
            }
        }
        Err(err) => tracing::warn!(%err, "log expiry skipped"),
    })
}

/// Why logging could not be set up.
#[derive(Debug)]
pub enum LogSetupError {
    /// The log directory could not be created through the app-owned writer.
    Directory(AppFileError),
    /// Today's file could not be opened. A link or a non-plain file at
    /// its name is refused with [`std::io::ErrorKind::PermissionDenied`],
    /// and nothing was written to it.
    File(std::io::Error),
}

impl std::fmt::Display for LogSetupError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Directory(err) => write!(f, "log directory: {err}"),
            Self::File(err) => write!(f, "log file: {err}"),
        }
    }
}

impl std::error::Error for LogSetupError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Directory(err) => Some(err),
            Self::File(err) => Some(err),
        }
    }
}

/// The level filter for a `RUST_LOG` value: info when unset, empty or
/// unparseable (the last also reported in the returned flag), otherwise the
/// value in `tracing-subscriber`'s target-directive syntax, such as `debug`
/// or `fuzzy_dedupe_engine=trace`.
fn level_filter(rust_log: Option<&str>) -> (Targets, bool) {
    let default = Targets::new().with_default(LevelFilter::INFO);
    match rust_log.map(str::trim).filter(|v| !v.is_empty()) {
        None => (default, true),
        Some(value) => match value.parse::<Targets>() {
            Ok(targets) => (targets, true),
            Err(_) => (default, false),
        },
    }
}

/// A configured log subscriber and what owns its writer.
pub struct LogSetup<S> {
    pub subscriber: S,
    /// Keep alive for the program's life: dropping it flushes and stops the
    /// writer thread.
    pub guard: tracing_appender::non_blocking::WorkerGuard,
    /// The `RUST_LOG` value when it could not be parsed and info applies
    /// instead; the caller logs it once the subscriber is installed.
    pub ignored_rust_log: Option<String>,
}

/// A subscriber writing daily files into `dirs`' log directory, filtered by
/// `rust_log` (the `RUST_LOG` value, passed in rather than read so tests
/// never touch the process environment).
///
/// # Errors
///
/// [`LogSetupError`] when the directory or today's file cannot be opened,
/// a link at either included.
pub fn log_subscriber(
    dirs: &AppDirs,
    rust_log: Option<&str>,
) -> Result<LogSetup<impl tracing::Subscriber + Send + Sync + 'static>, LogSetupError> {
    log_subscriber_dated(dirs, rust_log, LogDate::today_utc)
}

/// As [`log_subscriber`], with the file's date taken from `today` (called
/// once per write) instead of the UTC system clock, so tests can aim the
/// writer at a fixed day's file name.
///
/// # Errors
///
/// As [`log_subscriber`].
pub fn log_subscriber_dated(
    dirs: &AppDirs,
    rust_log: Option<&str>,
    today: impl FnMut() -> LogDate + Send + 'static,
) -> Result<LogSetup<impl tracing::Subscriber + Send + Sync + 'static>, LogSetupError> {
    // Kept although `open_today` would create the directory too: it keeps a
    // directory failure reported as one, distinct from a refused file.
    AppFiles::new(dirs)
        .ensure_dir(dirs.log_dir())
        .map_err(LogSetupError::Directory)?;
    // Opened eagerly: the writer itself opens lazily and retries every
    // write, so without this a refused file would never surface at startup
    // and the app would run with every event silently dropped by the
    // non-blocking worker. After a later failure (the file removed or
    // replaced by a link while the app runs) the writer keeps retrying on
    // each write; nothing reaches the link's target in the meantime.
    // No file-count cap: a count cap would delete by count, not age, and
    // intermittent use makes a few daily files span far more than 7 days
    // (plan D-015). Expiry by age is `expire_logs`' job alone.
    let mut file = DailyLogWriter::with_clock(dirs, today);
    file.open_today().map_err(LogSetupError::File)?;
    let (writer, guard) = tracing_appender::non_blocking(file);
    let (filter, parsed) = level_filter(rust_log);
    let layer = tracing_subscriber::fmt::layer()
        .with_ansi(false)
        .with_writer(writer);
    Ok(LogSetup {
        subscriber: tracing_subscriber::registry().with(layer.with_filter(filter)),
        guard,
        ignored_rust_log: (!parsed).then(|| rust_log.unwrap_or_default().to_owned()),
    })
}

/// An opener for when the system opener's worker could not start: every
/// open answers at once with the start-up failure, shown as status.
struct UnavailableOpener(String);

impl Opener for UnavailableOpener {
    fn open(&self, _location: Location, notify: Box<dyn FnOnce() + Send>) -> OpenHandle {
        notify();
        OpenHandle::ready(Err(OpenError::WorkerUnavailable(std::io::Error::other(
            self.0.clone(),
        ))))
    }
}

/// Everything the app is built from. Tests substitute each adapter.
pub struct AppDeps {
    pub dirs: AppDirs,
    pub opener: Box<dyn Opener>,
    pub picker: Box<dyn FolderPicker>,
    pub fonts: Box<dyn FontLookup>,
    pub clock: Box<dyn Clock>,
    pub log_expiry: LogExpiry,
    pub engine: EngineConfig,
    pub measure: Box<dyn FrameHook>,
}

impl AppDeps {
    /// The production adapters for `dirs`.
    #[must_use]
    pub fn system(dirs: AppDirs) -> Self {
        let opener: Box<dyn Opener> = match SystemOpener::start() {
            Ok(opener) => Box::new(opener),
            Err(err) => {
                tracing::warn!(%err, "opener unavailable");
                Box::new(UnavailableOpener(err.to_string()))
            }
        };
        Self {
            log_expiry: platform_log_expiry(dirs.clone()),
            dirs,
            opener,
            picker: Box::new(PortalPicker),
            fonts: Box::new(SystemFontLookup),
            clock: Box::new(SystemClock),
            engine: EngineConfig::default(),
            measure: crate::measure::configured(),
        }
    }
}

/// The application: presentation state plus the services it reaches.
pub struct FuzzyDedupeApp {
    pub state: PresentationState,
    services: Services,
    intents: IntentQueue,
    clock: Box<dyn Clock>,
    log_expiry: LogExpiry,
    /// The date expiry last ran for; a different date is a rollover.
    expiry_date: LogDate,
    measure: Box<dyn FrameHook>,
    intents_last_frame: usize,
    /// eframe's CPU time for the previous frame, for the measurement hook.
    cpu_usage: Option<f32>,
    /// The preferences as last written (or loaded); a difference is a
    /// change to write.
    saved_preferences: PreferencesState,
    /// When writes are due, and the failure streak's length.
    preferences_writes: WriteStreak,
    /// The window as `record_window` last saw it.
    observed_window: WindowObserver,
}

/// Preference writes happen at most this often while a value keeps
/// changing (a window drag resizes every frame), and once more on exit.
pub const PREFERENCES_WRITE_INTERVAL: Duration = Duration::from_secs(1);

/// The longest wait between retries of a failing preferences write.
pub const PREFERENCES_RETRY_CAP: Duration = Duration::from_mins(1);

/// How long after a write attempt the next may start, given the failed
/// writes in a row so far: [`PREFERENCES_WRITE_INTERVAL`] with none, then
/// doubling from it per failure (2 s, 4 s, 8 s, ...) up to
/// [`PREFERENCES_RETRY_CAP`].
///
/// A failed write leaves the preferences unsaved, so without a backoff the
/// throttle alone retried, and warned, every second for as long as the
/// disk stayed full or read-only.
#[must_use]
pub fn preferences_write_delay(failures: u32) -> Duration {
    // 2^16 s is far past the cap; the bound keeps the shift in range.
    let factor = 1_u32 << failures.min(16);
    PREFERENCES_WRITE_INTERVAL
        .saturating_mul(factor)
        .min(PREFERENCES_RETRY_CAP)
}

/// The bookkeeping of preference write attempts: when the last was tried
/// and how many have failed in a row. `write_preferences` owns the policy
/// (what to write, what to log); this owns only the timing and the count,
/// with the clock passed in so it can be tested without waiting.
#[derive(Debug, Default)]
struct WriteStreak {
    /// When the last write was tried, successful or not.
    last_attempt: Option<Instant>,
    /// Failed writes in a row: the backoff's exponent, and what keeps a
    /// failure streak to one warning.
    failures: u32,
}

impl WriteStreak {
    /// Whether an unforced write may start at `now`.
    fn due(&self, now: Instant) -> bool {
        self.last_attempt.is_none_or(|at| {
            now.saturating_duration_since(at) >= preferences_write_delay(self.failures)
        })
    }

    /// Records an attempt starting at `now`.
    fn attempted(&mut self, now: Instant) {
        self.last_attempt = Some(now);
    }

    /// Ends the streak after a successful write; the failures it had.
    fn succeeded(&mut self) -> u32 {
        std::mem::take(&mut self.failures)
    }

    /// Counts a failed write; the streak's length including it.
    fn failed(&mut self) -> u32 {
        self.failures = self.failures.saturating_add(1);
        self.failures
    }

    /// Ends the streak because nothing is left to write: the preferences
    /// went back to the saved value. Without this, a streak the user undid
    /// carried over to the next, unrelated failure, which then logged its
    /// first failure at debug instead of warning and waited the old
    /// backoff (up to [`PREFERENCES_RETRY_CAP`]) for its first attempt.
    ///
    /// The last attempt's time is kept: the next change is then due at
    /// [`PREFERENCES_WRITE_INTERVAL`] after it, the normal throttle.
    /// Rejected: clearing it, which would let undo-and-redo toggling start
    /// a write on every change, unthrottled.
    fn settled(&mut self) {
        self.failures = 0;
    }
}

/// Rounds of follow-up intents dispatched per frame: an intent's dispatch
/// may queue more (a popup's `open` asking for its comparison), which may
/// in principle queue more; the bound stops a cycle from stalling a frame.
const FOLLOWUP_ROUNDS: usize = 4;

impl FuzzyDedupeApp {
    /// Installs the theme on `ctx`, starts the engine on the startup
    /// scenario (`measure::startup`: the design scenario unless a
    /// measurement run or `FUZZY_DEDUPE_SCENARIO` chose another), and runs
    /// the startup log expiry.
    ///
    /// # Errors
    ///
    /// The operating system's error when the engine thread cannot start.
    pub fn new(ctx: &Context, deps: AppDeps) -> std::io::Result<Self> {
        Self::with_startup(ctx, deps, crate::measure::startup())
    }

    /// [`FuzzyDedupeApp::new`] on `startup` instead of the process's own
    /// choice, so tests can start on a measurement scenario's data without
    /// setting the process environment.
    ///
    /// # Errors
    ///
    /// As [`FuzzyDedupeApp::new`].
    pub fn with_startup(
        ctx: &Context,
        deps: AppDeps,
        startup: StartupScenario,
    ) -> std::io::Result<Self> {
        // A measurement run starts on the defaults, not the saved file
        // (`FrameHook::isolates_preferences`); `write_preferences` keeps the
        // other half of that contract.
        let preferences = launch_preferences(&deps.dirs, deps.measure.isolates_preferences());
        Self::with_preferences(ctx, deps, startup, preferences)
    }

    /// [`FuzzyDedupeApp::with_startup`] on `preferences` already loaded,
    /// which it does not read again. [`run`] loads them once, before the
    /// window exists, to size the window, and hands the same value in here;
    /// a second `preferences::load` would repeat every warning it logs.
    ///
    /// `preferences` must be [`launch_preferences`]'s answer for
    /// `deps.measure`: the defaults while the hook isolates the preferences.
    /// `write_preferences` compares against them, so a value other than the
    /// file's would be written over it at the first change.
    ///
    /// # Errors
    ///
    /// As [`FuzzyDedupeApp::new`].
    pub fn with_preferences(
        ctx: &Context,
        deps: AppDeps,
        startup: StartupScenario,
        preferences: PreferencesState,
    ) -> std::io::Result<Self> {
        let AppDeps {
            dirs,
            opener,
            picker,
            fonts,
            clock,
            mut log_expiry,
            engine,
            measure,
        } = deps;

        let today = clock.today();
        log_expiry(today);

        let fallbacks = fonts
            .fallback_fonts()
            .into_iter()
            .map(|font| (font.family, egui::FontData::from_owned(font.data)))
            .collect();
        theme::install(ctx, fallbacks);
        // Before the first pass, so every icon draws on the first frame.
        glyphs::install(ctx);

        let mut state = PresentationState {
            preferences,
            ..PresentationState::default()
        };
        let saved_preferences = state.preferences.clone();
        let mut services = Services::new(Engine::new(engine)?, opener, picker, dirs);
        adopt_startup(&mut services, &mut state, startup);

        Ok(Self {
            state,
            services,
            intents: IntentQueue::default(),
            clock,
            log_expiry,
            expiry_date: today,
            measure,
            intents_last_frame: 0,
            cpu_usage: None,
            saved_preferences,
            preferences_writes: WriteStreak::default(),
            observed_window: WindowObserver::default(),
        })
    }

    /// Work outside the UI pass; draws nothing (eframe `App::logic`).
    pub fn run_logic(&mut self, ctx: &Context) {
        let today = self.clock.today();
        if today != self.expiry_date {
            self.expiry_date = today;
            (self.log_expiry)(today);
        }

        record_window(ctx, &mut self.observed_window, &mut self.state);

        let batch = self.services.engine.drain_events(EVENT_BATCH);
        let drained = batch.len();
        let mut seen = FrameEvents::default();
        for event in batch {
            let observed = measured_event(&event);
            // Only events the presentation installed: a stale scan's or a
            // superseded request's event changes nothing on screen, so it
            // must not start a first_paint or end a cancel_ack.
            if events::apply(&mut self.state, event) == events::Applied::Installed {
                seen.merge(observed);
            }
        }
        // After the drain: a completed scan's results were installed into
        // the review service by `drain_events`, and its new view is mirrored.
        self.services.poll(&mut self.state);
        if drained == EVENT_BATCH {
            // More may be waiting; take them on the next frame, not this one.
            ctx.request_repaint();
        }

        self.write_preferences(false);
        self.measure.on_events(seen);
        self.measure.on_frame(FrameReport {
            events_drained: drained,
            intents_dispatched: self.intents_last_frame,
            cpu_usage: self.cpu_usage,
        });
        // Queued before this frame's UI pass, so they are dispatched after
        // it with the views' own intents (plan D-008).
        for intent in self.measure.take_intents() {
            self.intents.push(intent);
        }
    }

    /// One UI pass, then the dispatch of its intents (eframe `App::ui`).
    pub fn draw(&mut self, ui: &mut egui::Ui) {
        let ctx = ui.ctx().clone();
        dialog_host::begin_frame(&ctx, &mut self.state.dialog);
        apply_preferences(&ctx, &self.state);

        commands::read_global_chords(
            &ctx,
            &self.state,
            Some(shell::menu_entry_id()),
            &mut self.intents,
        );
        dialog_host::handle_menu_keys(&ctx, &mut self.state.dialog);
        shell::show(ui, &mut self.state, &mut self.intents);
        dialog_host::show(&ctx, &mut self.state, &mut self.intents);

        let mut intents = self.intents.drain();
        self.intents_last_frame = intents.len();
        let mut rounds = 0;
        while !intents.is_empty() && rounds < FOLLOWUP_ROUNDS {
            let mut followups = IntentQueue::default();
            for intent in intents {
                commands::dispatch(
                    intent,
                    &mut self.state,
                    &mut self.services,
                    &ctx,
                    &mut followups,
                );
            }
            intents = followups.drain();
            rounds += 1;
            ctx.request_repaint();
        }
        if !intents.is_empty() {
            tracing::warn!(
                dropped = intents.len(),
                "follow-up intents beyond the bound"
            );
        }
    }

    /// Writes changed preferences through T20's `preferences::store`, no
    /// sooner after the last attempt than [`preferences_write_delay`]
    /// allows, unless `force` (the exit write, always attempted). A failed
    /// write is retried with that backoff while the preferences still
    /// differ (C-08: a failure is never fatal); the first failure of a
    /// streak warns and later ones log at debug, so a read-only disk costs
    /// one warning, not one a second. A streak ends at a successful write
    /// or when the preferences return to the saved value, since either
    /// leaves nothing to retry. Writes nothing, not even on exit,
    /// while the hook isolates the preferences (a measurement run).
    fn write_preferences(&mut self, force: bool) {
        if self.measure.isolates_preferences() {
            return;
        }
        if self.state.preferences == self.saved_preferences {
            self.preferences_writes.settled();
            return;
        }
        let now = Instant::now();
        if !force && !self.preferences_writes.due(now) {
            return;
        }
        self.preferences_writes.attempted(now);
        let files = AppFiles::new(&self.services.dirs);
        match preferences::store(&files, &self.services.dirs, &self.state.preferences) {
            Ok(()) => {
                let failures = self.preferences_writes.succeeded();
                if failures > 0 {
                    tracing::info!(failures, "preferences written after failed attempts");
                }
                self.saved_preferences = self.state.preferences.clone();
            }
            Err(err) => {
                let failures = self.preferences_writes.failed();
                if failures == 1 {
                    tracing::warn!(%err, "preferences not written; retrying with backoff");
                } else {
                    tracing::debug!(%err, failures, "preferences still not written");
                }
            }
        }
    }

    /// Queues `intent` as if a view had pushed it this frame; it is
    /// dispatched after the next UI pass. For drivers (T23) and tests.
    pub fn push_intent(&mut self, intent: crate::presentation::commands::UiIntent) {
        self.intents.push(intent);
    }

    /// The application services, for inspection.
    #[must_use]
    pub const fn services(&self) -> &Services {
        &self.services
    }
}

impl eframe::App for FuzzyDedupeApp {
    fn logic(&mut self, ctx: &Context, frame: &mut eframe::Frame) {
        self.cpu_usage = frame.info().cpu_usage;
        self.run_logic(ctx);
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        self.draw(ui);
    }

    fn raw_input_hook(&mut self, ctx: &Context, raw_input: &mut egui::RawInput) {
        self.measure.raw_input(ctx, raw_input);
    }

    fn on_exit(&mut self) {
        self.write_preferences(true);
    }
}

/// Copies the window's size and maximized state into the preferences when
/// they change (DR-009; never its position). A minimized or not yet
/// reported window leaves them as they are. See [`observe_window`].
fn record_window(ctx: &Context, observer: &mut WindowObserver, state: &mut PresentationState) {
    let (inner, maximized, minimized) = ctx.input(|i| {
        let viewport = i.viewport();
        (
            viewport.inner_rect.map(|r| r.size()),
            viewport.maximized,
            viewport.minimized,
        )
    });
    let report = WindowReport {
        inner,
        maximized,
        minimized,
        zoom: ctx.zoom_factor(),
    };
    if let Some(next) = observe_window(observer, report, state.preferences.window) {
        state.preferences.window = Some(next);
    }
}

/// One pass's window facts, as egui reports them.
#[derive(Clone, Copy, Debug, PartialEq)]
struct WindowReport {
    /// `ViewportInfo::inner_rect`'s size, in points.
    inner: Option<Vec2>,
    maximized: Option<bool>,
    minimized: Option<bool>,
    /// This pass's zoom factor (`Context::zoom_factor`).
    zoom: f32,
}

/// What [`observe_window`] carries from one pass to the next.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct WindowObserver {
    /// The previous pass's zoom factor: the one this pass's `inner` was
    /// measured at (see [`observe_window`]).
    previous_zoom: Option<f32>,
    /// The zoom-independent size and maximized state last seen.
    seen: Option<(Vec2, bool)>,
}

/// Two sizes closer than this, in logical pixels, are the same window size.
/// The point-to-logical round trip in `f32` drifts by about 1e-3 at window
/// sizes; a real resize moves at least one physical pixel, which is at
/// least 1/4 logical pixel at any common scale factor.
const SAME_SIZE_TOLERANCE: f32 = 0.01;

/// The window's size in points at zoom 1.0 (logical pixels), from `inner`
/// in points as measured at `zoom`: the size that keeps the window's
/// physical size whatever zoom the next start applies. Rounded to 1/100 so
/// the stored value is stable across zoom round trips.
#[must_use]
pub fn unzoomed_size(inner: Vec2, zoom: f32) -> Vec2 {
    let logical = inner * zoom;
    Vec2::new(
        (logical.x * 100.0).round() / 100.0,
        (logical.y * 100.0).round() / 100.0,
    )
}

/// The window preference to store after this pass, or `None` to leave
/// `current` as it is. Pure: [`record_window`] feeds it egui's report.
///
/// Measurement zoom. egui-winit measures `inner_rect` before the pass
/// begins, in points at the zoom then in effect, which is the previous
/// pass's: a zoom set during a pass is applied only at the start of the
/// next (`Context::set_zoom_factor`), after that measurement. So on the
/// pass a zoom change lands, `inner` is still in the old zoom's points.
/// Converting with the previous pass's zoom keeps a zoom change without a
/// resize from reading as one; converting with this pass's would record a
/// bogus size for that one pass and write it.
///
/// The first report only seeds the observer: the window opening at its
/// restored or default size is not a change, and C-08 forbids rewriting an
/// unreadable or newer `preferences.toml` until the user changes something.
fn observe_window(
    observer: &mut WindowObserver,
    report: WindowReport,
    current: Option<WindowPreference>,
) -> Option<WindowPreference> {
    // Updated on every pass, reported or not, so a zoom change while the
    // window is minimized is not mistaken for the measurement zoom later.
    let measured_zoom = observer
        .previous_zoom
        .replace(report.zoom)
        .unwrap_or(report.zoom);
    let (Some(inner), Some(maximized)) = (report.inner, report.maximized) else {
        return None;
    };
    if report.minimized == Some(true) {
        return None;
    }
    let size = unzoomed_size(inner, measured_zoom);
    let previous = observer.seen.replace((size, maximized));
    let unchanged = previous.is_none_or(|(seen, was_maximized)| {
        was_maximized == maximized
            && (seen.x - size.x).abs() < SAME_SIZE_TOLERANCE
            && (seen.y - size.y).abs() < SAME_SIZE_TOLERANCE
    });
    if unchanged {
        return None;
    }
    // A maximized window keeps the size it would restore to.
    let (width, height) = match current {
        Some(previous) if maximized => (previous.width, previous.height),
        _ => (size.x, size.y),
    };
    let next = WindowPreference {
        width,
        height,
        maximized,
    };
    (current != Some(next)).then_some(next)
}

/// Applies the theme override and zoom preferences, only when they differ
/// from what egui already holds. A system theme change needs no call here:
/// with [`ThemePreference::System`] egui reads it from each frame's input.
fn apply_preferences(ctx: &Context, state: &PresentationState) {
    let wanted = match state.preferences.theme {
        ThemeOverride::System => ThemePreference::System,
        ThemeOverride::Light => ThemePreference::Light,
        ThemeOverride::Dark => ThemePreference::Dark,
    };
    if ctx.options(|o| o.theme_preference) != wanted {
        ctx.set_theme(wanted);
    }
    let zoom: Zoom = state.preferences.zoom;
    if (ctx.zoom_factor() - zoom.factor()).abs() > f32::EPSILON {
        theme::apply_zoom(ctx, zoom);
    }
}

/// What a drained event tells the measurement hook; it counts once
/// `events::apply` has installed the event. Read before `apply`, which
/// consumes the event.
fn measured_event(event: &fuzzy_dedupe_engine::service::EngineEvent) -> FrameEvents {
    use fuzzy_dedupe_engine::service::{EngineEvent, ScanEvent};
    let mut seen = FrameEvents::default();
    match event {
        EngineEvent::Comparison { .. } => seen.comparison_ready = true,
        EngineEvent::Scan { scan, event } => match event {
            ScanEvent::Started => seen.scan_started = Some(*scan),
            ScanEvent::Completed(_) => seen.scan_ended = Some(ScanEnd::Completed),
            ScanEvent::Partial(_) => seen.scan_ended = Some(ScanEnd::Partial),
            ScanEvent::Progress(_) => {}
        },
        EngineEvent::Cleanup { .. } | EngineEvent::NotImplemented { .. } => {}
    }
    seen
}

/// Makes `kind` the current scenario through the facade and replays its
/// seeded decisions through the review service, so the shell starts on the
/// review frames' state for the design scenario. Real scans start from New
/// scan (T16).
///
/// Public so tests can adopt a scenario other than the startup one through
/// this same path; the app itself adopts its startup data once, from
/// [`FuzzyDedupeApp::new`], through the same body.
pub fn adopt_scenario(services: &mut Services, state: &mut PresentationState, kind: ScenarioKind) {
    adopt_startup(services, state, StartupScenario::Fixture(kind));
}

/// [`adopt_scenario`] for any startup data, the T2 large pair included,
/// built through [`StartupScenario::build`].
fn adopt_startup(services: &mut Services, state: &mut PresentationState, startup: StartupScenario) {
    let engine = &mut services.engine;
    let scan = engine.reserve_scan_id();
    let scenario = match startup.build(scan, fixtures::DEFAULT_SEED) {
        Ok(scenario) => Arc::new(scenario),
        Err(missing) => {
            tracing::warn!(?missing, ?startup, "scenario unavailable");
            return;
        }
    };
    if let Err(err) = engine.adopt_scenario(Arc::clone(&scenario)) {
        tracing::warn!(?err, "scenario refused");
        return;
    }
    events::install_results(state, Arc::clone(&scenario.results), ScanStage::Completed);
    // Group titles are design-scenario fixture data (spec §11.1, frame
    // `13:648`), installed here only, after `install_results` has cleared
    // any earlier ones; every other scenario and every scan shows each
    // header's reference name.
    if startup == StartupScenario::Fixture(ScenarioKind::Design) {
        let sample = fixtures::design::sample();
        state.scan.files_scanned = sample.files_scanned;
        state.scan.finished_at = Some(TimeOfDay {
            hour: sample.finished_at.hour,
            minute: sample.finished_at.minute,
        });
        state.findings.expanded = sample.expanded_groups.iter().copied().collect();
        state.findings.group_titles = sample.group_titles;
    }
    services.sync_view(state);

    for seed in &scenario.seeded_decisions {
        for command in seed_commands(*seed) {
            let mut outcome = services.engine.review(command.clone());
            if let (
                ReviewCommand::RequestQueue { .. },
                ReviewStatus::NeedsReview { file, counterpart },
            ) = (&command, outcome.status)
            {
                let ack = ReviewCommand::AcknowledgeUniqueText {
                    file,
                    counterpart,
                    reviewed: None,
                };
                let acked = services.engine.review(ack);
                events::apply_review(state, &acked);
                outcome = services.engine.review(command);
            }
            if let ReviewStatus::Refused { file, refusal } = outcome.status {
                tracing::warn!(?file, ?refusal, "seeded decision refused");
            }
            events::apply_review(state, &outcome);
        }
    }
    services.sync_view(state);
    state.status = None;
    state.queue.last_refusal = None;
}

/// The review command a seed replays as (fixtures `SeededDecision`).
fn seed_commands(seed: SeededDecision) -> Vec<ReviewCommand> {
    match seed {
        SeededDecision::Kept(file) => vec![ReviewCommand::MarkKept { file, kept: true }],
        SeededDecision::Protect(file) => vec![ReviewCommand::ProtectFile {
            file,
            protected: true,
        }],
        SeededDecision::MakeReference(file) => vec![ReviewCommand::MakeReference { file }],
        SeededDecision::Queue { file, counterpart } => vec![ReviewCommand::RequestQueue {
            file,
            counterpart,
            origin: QueueOrigin::Checkbox,
            reviewed: None,
        }],
    }
}

/// The binary's entry: logging, then the window. Logging that cannot start
/// is reported on stderr and the app runs without a log file rather than
/// not at all.
///
/// # Errors
///
/// eframe's error when the window or renderer cannot start.
pub fn run() -> eframe::Result {
    let dirs = AppDirs::from_system();
    // Held until `run` returns, so the log writer flushes on exit.
    let mut log_guard = None;
    if let Ok(dirs) = &dirs {
        let rust_log = std::env::var("RUST_LOG").ok();
        match log_subscriber(dirs, rust_log.as_deref()) {
            Ok(setup) => {
                if tracing::subscriber::set_global_default(setup.subscriber).is_ok() {
                    log_guard = Some(setup.guard);
                }
                if let Some(value) = setup.ignored_rust_log {
                    tracing::warn!(rust_log = %value, "RUST_LOG not understood; logging at info");
                }
            }
            Err(err) => eprintln!("fuzzy-dedupe: logging disabled: {err}"),
        }
    }
    let dirs = match dirs {
        Ok(dirs) => dirs,
        Err(err) => {
            eprintln!("fuzzy-dedupe: {err}");
            return Err(eframe::Error::AppCreation(Box::new(err)));
        }
    };
    tracing::info!(version = env!("CARGO_PKG_VERSION"), "starting");
    // Loaded once, here, because the window needs the size before the app
    // exists; the app is handed the same value. `measure::active()` is true
    // exactly when `AppDeps::system`'s hook isolates the preferences, which
    // is the contract `with_preferences` asks for.
    let preferences = launch_preferences(&dirs, crate::measure::active());
    let result = eframe::run_native(
        APP_TITLE,
        native_options_for(&preferences),
        Box::new(move |cc| {
            let app = FuzzyDedupeApp::with_preferences(
                &cc.egui_ctx,
                AppDeps::system(dirs),
                crate::measure::startup(),
                preferences,
            )?;
            Ok(Box::new(app))
        }),
    );
    drop(log_guard);
    result
}

#[cfg(test)]
mod tests {
    use egui::Vec2;

    use super::{
        PREFERENCES_RETRY_CAP, PREFERENCES_WRITE_INTERVAL, WindowObserver, WindowReport,
        WriteStreak, observe_window, preferences_write_delay, unzoomed_size,
    };
    use crate::presentation::state::WindowPreference;

    /// A pass's report for a window `logical` logical pixels in size,
    /// measured at `measured_zoom` while the pass runs at `zoom`.
    fn report(logical: Vec2, measured_zoom: f32, zoom: f32) -> WindowReport {
        WindowReport {
            inner: Some(logical / measured_zoom),
            maximized: Some(false),
            minimized: Some(false),
            zoom,
        }
    }

    fn window(width: f32, height: f32) -> WindowPreference {
        WindowPreference {
            width,
            height,
            maximized: false,
        }
    }

    #[test]
    fn unzoomed_size_is_points_at_zoom_one() {
        assert_eq!(
            unzoomed_size(Vec2::new(1280.0, 768.0), 1.25),
            Vec2::new(1600.0, 960.0)
        );
        assert_eq!(
            unzoomed_size(Vec2::new(1600.0, 960.0), 1.0),
            Vec2::new(1600.0, 960.0)
        );
        // 1600 / 1.1 points back at 1.1 is 1600 again, not 1599.9999.
        assert_eq!(
            unzoomed_size(Vec2::new(1600.0, 960.0) / 1.1, 1.1),
            Vec2::new(1600.0, 960.0)
        );
    }

    /// The regression: at 150% a stored `inner_rect` size reopened the
    /// window at 2/3 of its size, and each zoom change was recorded as a
    /// resize. A zoom change without a resize must store nothing.
    #[test]
    fn a_zoom_change_without_a_resize_stores_nothing() {
        let size = Vec2::new(1600.0, 960.0);
        let mut observer = WindowObserver::default();
        let stored = Some(window(1600.0, 960.0));
        // Startup at 100%: seeds only.
        assert_eq!(
            observe_window(&mut observer, report(size, 1.0, 1.0), stored),
            None
        );
        // The pass the zoom lands on: measured at 1.0, running at 1.5.
        assert_eq!(
            observe_window(&mut observer, report(size, 1.0, 1.5), stored),
            None
        );
        // Steady at 150%, then back to 100% through the same transition.
        for (measured, zoom) in [(1.5, 1.5), (1.5, 1.5), (1.5, 1.0), (1.0, 1.0)] {
            assert_eq!(
                observe_window(&mut observer, report(size, measured, zoom), stored),
                None,
                "measured at {measured}, running at {zoom}"
            );
        }
    }

    #[test]
    fn a_resize_at_a_zoom_stores_the_unzoomed_size() {
        let mut observer = WindowObserver::default();
        let stored = Some(window(1600.0, 960.0));
        let start = Vec2::new(1600.0, 960.0);
        assert_eq!(
            observe_window(&mut observer, report(start, 1.5, 1.5), stored),
            None
        );
        let resized = Vec2::new(1800.0, 1000.0);
        assert_eq!(
            observe_window(&mut observer, report(resized, 1.5, 1.5), stored),
            Some(window(1800.0, 1000.0))
        );
    }

    #[test]
    fn a_maximized_window_keeps_its_restore_size() {
        let mut observer = WindowObserver::default();
        let stored = Some(window(1600.0, 960.0));
        let start = Vec2::new(1600.0, 960.0);
        assert_eq!(
            observe_window(&mut observer, report(start, 1.0, 1.0), stored),
            None
        );
        let mut maximized = report(Vec2::new(2560.0, 1400.0), 1.0, 1.0);
        maximized.maximized = Some(true);
        assert_eq!(
            observe_window(&mut observer, maximized, stored),
            Some(WindowPreference {
                width: 1600.0,
                height: 960.0,
                maximized: true,
            })
        );
    }

    #[test]
    fn preferences_retries_back_off_exponentially_to_the_cap() {
        assert_eq!(preferences_write_delay(0), PREFERENCES_WRITE_INTERVAL);
        let seconds: Vec<u64> = (1..=7)
            .map(|n| preferences_write_delay(n).as_secs())
            .collect();
        assert_eq!(seconds, [2, 4, 8, 16, 32, 60, 60]);
        assert_eq!(preferences_write_delay(u32::MAX), PREFERENCES_RETRY_CAP);
    }

    /// The regression: undoing a change during a failure streak left the
    /// count up, so the next, unrelated failure waited the old backoff and
    /// was not warned about. Settling returns to the normal interval and
    /// makes the next failure the first of a new streak.
    #[test]
    fn a_settled_streak_restarts_at_the_normal_interval() {
        let start = std::time::Instant::now();
        let mut streak = WriteStreak::default();
        assert!(streak.due(start));
        for _ in 0..5 {
            streak.attempted(start);
            streak.failed();
        }
        // Five failures: the next attempt waits 32 s.
        assert!(!streak.due(start + PREFERENCES_WRITE_INTERVAL));

        streak.settled();
        // Due one interval after the last attempt, not sooner.
        assert!(!streak.due(start));
        assert!(streak.due(start + PREFERENCES_WRITE_INTERVAL));
        streak.attempted(start + PREFERENCES_WRITE_INTERVAL);
        assert_eq!(streak.failed(), 1, "the next failure starts a new streak");
    }
}
