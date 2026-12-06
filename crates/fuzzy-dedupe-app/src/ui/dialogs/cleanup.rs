// SPDX-FileCopyrightText: 2026 L3Digital LLC
// SPDX-License-Identifier: GPL-3.0-only

//! The Review cleanup popup (spec §11.6, frames `16:886`, `27:1678`,
//! `27:1390`, `35:2416`, `27:1533`): one dialog hosting the review,
//! running, stopped and finished states of the simulated cleanup (plan T18).
//!
//! The dialog host (`ui/widgets/dialog_host.rs`) owns the title row, the close
//! control, Esc, Enter, sizing, focus restoration and the pinned footer slot;
//! this file draws the body and each phase's footer inside the 16-unit
//! content inset and supplies the phase's title through [`title`]. Enter
//! only dismisses this popup: its primary action moves files to Trash,
//! which no key may trigger (spec §11.10).
//!
//! Everything shown is read from `OperationState` (C-06 events applied by
//! `presentation/events.rs`) and the scan results; the only things this file
//! sends are `BuildCleanupPlan` when it opens (and from Try again after the
//! engine refused it), `ExecuteApprovedPlan` when the user confirms, and
//! `StopCleanup`. No control here, in any state, offers permanent deletion
//! (FR-021, WH-007).
//!
//! A refused plan request. The engine admits nothing then, so the phase
//! stays where it was; the dispatcher records the refusal in
//! `OperationState::refused`, and while it is set (outside a run) the
//! popup says the plan was not built and why, never "Building…". Asking
//! again is the user's Try again, offered only where it can succeed (Busy,
//! a scan not yet installed). Rejected: asking again by itself on every
//! frame while Busy, which would hammer a full queue at the frame rate and
//! needs a back-off this popup has no clock for.
//!
//! A refused confirmation. The same record names the revision whose
//! `ExecuteApprovedPlan` was refused; the plan stays in Review (or Stopped)
//! and the popup says the run did not start and why, since the status bar
//! sits behind this modal popup. The confirm button is offered again for
//! that revision when asking again can succeed (see `View::confirm_button`),
//! instead of staying disabled until the popup is reopened.
//!
//! Visibility across runs. A run that stops reports its items in
//! `RunReport`, but the revised plan that `OperationState` then holds keeps
//! only the items left to confirm (T8 `run.rs`): moved, failed and changed
//! files leave it. The draft therefore keeps every report seen while the
//! popup is open, and the table and journal merge them, so a failed or
//! changed file stays named with its reason after a retry (spec §11.6
//! Stopped, UI check 11).

use std::cell::RefCell;
use std::collections::HashMap;
use std::collections::hash_map::Entry;
use std::hash::Hash;
use std::sync::Arc;

use egui::{Align, Color32, Layout, Rect, RichText, Stroke, Ui, Vec2};
use fuzzy_dedupe_domain::{
    FileId, Measurement, Member, PlanItem, PlanItemReason, PlanItemStatus, PlanRevision,
};
use fuzzy_dedupe_engine::cleanup_sim::{DialogStatus, RunReport};
use fuzzy_dedupe_engine::service::{
    BuildCleanupPlan, EngineRequest, ExecuteApprovedPlan, SubmitError,
};

use crate::presentation::commands::{self, UiIntent};
use crate::presentation::state::{
    CleanupPhase, CleanupRefusal, OperationState, QueueState, RefusedRequest, ScanState,
};
use crate::ui::dialogs::{DialogCx, DialogResponse};
use crate::ui::theme::{self, CompactStyle, Palette, Token};
use crate::ui::widgets::dialog_host;

/// The popup's draft, created when it opens and dropped when it closes, so
/// closing never commits it (spec §11.6).
#[derive(Clone, Debug, PartialEq)]
pub struct Draft {
    /// Cancel still has to take the initial focus. Taken on the first frame
    /// the review is drawn: the plan arrives a few frames after the popup
    /// opens, and the host focuses its close control on the opening frame.
    focus_cancel: bool,
    /// The plan revision this popup confirmed. The confirm button stays
    /// disabled for it even before `ExecuteApprovedPlan` is dispatched and
    /// the phase turns to Running, so a second click in the same frame, or
    /// the frame before dispatch, cannot submit again (single flight). A
    /// revised plan has a new revision and needs its own confirmation, and
    /// a recorded refusal of this revision lifts the block (see
    /// [`execute_refusal`]).
    submitted: Option<PlanRevision>,
    /// Every run report seen while open, oldest first (see the module docs).
    runs: Vec<Arc<RunReport>>,
    /// Show journal replaces the table with the per-item journal.
    journal: bool,
    /// The merged table rows and what they were built for (see
    /// [`rows_for_pass`]).
    rows: Option<(RowsKey, Arc<[PlanItem]>)>,
}

/// The egui pass and the number of run reports a set of merged rows was
/// built from.
type RowsKey = (u64, usize);

impl Default for Draft {
    fn default() -> Self {
        Self {
            focus_cancel: true,
            submitted: None,
            runs: Vec::new(),
            journal: false,
            rows: None,
        }
    }
}

/// The draft for a newly opened popup. Asks for a fresh plan of the current
/// scan's queue, unless a run is in progress: reopening the popup then shows
/// that run rather than replacing its plan.
pub fn open(cx: &mut DialogCx<'_>) -> Draft {
    let running = matches!(
        cx.operation.phase,
        CleanupPhase::Running | CleanupPhase::Stopping
    );
    if !running && let Some(scan) = cx.scan.scan {
        cx.intents
            .push(UiIntent::Submit(EngineRequest::BuildCleanupPlan(
                BuildCleanupPlan { scan },
            )));
    }
    Draft::default()
}

/// The title for the current phase (spec §11.6; frames `27:1390`,
/// `35:2416`, `27:1533`). Called by the dialog host through
/// `DialogDraft::title` in `ui/dialogs/mod.rs`.
#[must_use]
pub fn title(cx: &DialogCx<'_>) -> &'static str {
    if refusal(cx.operation, cx.scan).is_some() {
        return "Review cleanup";
    }
    match cx.operation.phase {
        CleanupPhase::Idle | CleanupPhase::Building | CleanupPhase::Review => "Review cleanup",
        CleanupPhase::Running | CleanupPhase::Stopping => "Moving files to Trash",
        CleanupPhase::Stopped => "Cleanup stopped",
        CleanupPhase::Finished => "Cleanup finished",
    }
}

// Column widths and row heights of frame `16:886`.
const COLUMNS: [f32; 6] = [172.0, 164.0, 88.0, 204.0, 64.0, 128.0];
/// The narrowest each column shrinks to before the table scrolls sideways
/// (see [`column_widths`]). Only File, Folder and Kept copy may shrink.
const MIN_COLUMNS: [f32; 6] = [96.0, 88.0, 88.0, 112.0, 64.0, 128.0];
const COLUMN_GAP: f32 = 12.0;
const CELL_PAD: f32 = 8.0;
const HEADER_HEIGHT: f32 = 28.0;
const ROW_HEIGHT: f32 = 51.0;
/// Rows shown before the table scrolls. The table is virtualized: only the
/// visible rows are laid out, however large the plan (spec §11.6).
const VISIBLE_ROWS: f32 = 6.0;
const STOP_RULE: &str = "If a file or its kept copy changed since the scan, cleanup stops before \
                         it and asks you to confirm the rest.";
const NO_PERMANENT_DELETE: &str =
    "No permanent-delete fallback. Space is not reclaimed until Trash is emptied.";
const RUN_NOT_STARTED: &str = "The move to Trash did not start; nothing was moved.";
const NEVER_DELETES: &str =
    "Fuzzy DeDupe never deletes permanently. This file will be left in place.";

/// Draws the body of the current phase; [`footer`] draws its actions.
/// Never closes the popup itself.
pub fn show(ui: &mut Ui, draft: &mut Draft, cx: &mut DialogCx<'_>) -> DialogResponse {
    // The body records every run report it sees, so the footer, drawn after
    // it in the same frame, counts the same rows (see the module docs).
    if let Some(report) = &cx.operation.report
        && !draft.runs.iter().any(|seen| seen.plan == report.plan)
    {
        draft.runs.push(Arc::clone(report));
    }
    let rows = rows_for_pass(ui, draft, cx.operation);
    let view = View::new(ui, rows, cx);
    ui.spacing_mut().item_spacing.y = 12.0;
    if let Some(err) = refusal(view.op, view.scan) {
        view.refused(ui, err);
        view.send(cx);
        return DialogResponse::KeepOpen;
    }
    if let Some(err) = execute_refusal(view.op) {
        view.not_started(ui, err);
    }
    match view.op.phase {
        CleanupPhase::Idle | CleanupPhase::Building => view.preparing(ui),
        CleanupPhase::Review => view.review(ui),
        CleanupPhase::Running | CleanupPhase::Stopping => view.running(ui),
        CleanupPhase::Stopped | CleanupPhase::Finished => view.ended(ui, draft),
    }
    view.send(cx);
    DialogResponse::KeepOpen
}

/// The current phase's note and actions, in the footer slot the dialog
/// host pins below the body. Returns [`DialogResponse::Close`] when Cancel
/// or Close closed the popup.
pub fn footer(ui: &mut Ui, draft: &mut Draft, cx: &mut DialogCx<'_>) -> DialogResponse {
    let rows = rows_for_pass(ui, draft, cx.operation);
    let view = View::new(ui, rows, cx);
    let response = view.footer(ui, draft);
    view.send(cx);
    response
}

/// One frame's read of the state, and the intents its controls sent, which
/// [`show`] and [`footer`] hand to the dialog context once drawing is done.
struct View<'a> {
    op: &'a OperationState,
    scan: &'a ScanState,
    queue: &'a QueueState,
    palette: &'static Palette,
    /// Every item seen while the popup is open, newest state per file.
    rows: Arc<[PlanItem]>,
    out: RefCell<Vec<UiIntent>>,
}

/// The table rows, each newer state replacing the older one for its file
/// while keeping the order in which files first appeared.
///
/// Which source is newest depends on the phase. While a plan is reviewed or
/// runs, the live items are newer than any earlier report. Once a run has
/// ended, its report is the final word: the live items then hold either the
/// revised plan (the same states) or, after a finished run, whatever the
/// last `ItemChanged` left, which a report must never be overridden by.
fn merged_rows(op: &OperationState, runs: &[Arc<RunReport>]) -> Vec<PlanItem> {
    let reports = runs.iter().flat_map(|r| r.items.iter());
    let ended = matches!(op.phase, CleanupPhase::Stopped | CleanupPhase::Finished);
    if ended {
        newest_per_key(op.items.iter().chain(reports), |item| item.target)
    } else {
        newest_per_key(reports.chain(&op.items), |item| item.target)
    }
}

/// `items`, oldest first, reduced to one entry per `key`: the last item
/// seen for a key, in the position where that key first appeared.
///
/// Linear in the number of items: an index from key to row position
/// replaces a search of the rows. Rejected: finding each item's row by a
/// scan of the rows built so far, which is quadratic and, run on every
/// frame for a queue of 10,000 files, made on the order of 100 million
/// comparisons a frame. Generic over the key only so a test can count the
/// key comparisons this makes.
fn newest_per_key<'a, T, K>(items: impl IntoIterator<Item = &'a T>, key: impl Fn(&T) -> K) -> Vec<T>
where
    T: Copy + 'a,
    K: Hash + Eq,
{
    let mut rows: Vec<T> = Vec::new();
    let mut position: HashMap<K, usize> = HashMap::new();
    for item in items {
        match position.entry(key(item)) {
            Entry::Occupied(at) => rows[*at.get()] = *item,
            Entry::Vacant(slot) => {
                slot.insert(rows.len());
                rows.push(*item);
            }
        }
    }
    rows
}

/// The merged rows for the current pass, built at most once per pass.
///
/// The body and the footer both read the rows, in the same pass and from
/// the same `OperationState` (`DialogDraft::footer` runs after
/// `DialogDraft::show`), so the footer reuses what the body built. The
/// cache is keyed by the pass and by how many run reports the draft holds:
/// the reports only grow, and the operation state cannot change inside a
/// pass, so a hit is never stale. Any other pass, or a report recorded
/// after the rows were built, rebuilds them. Rejected: keeping the rows
/// across frames, which would need a change marker `OperationState` does
/// not carry, so a missed change would show stale statuses.
fn rows_for_pass(ui: &Ui, draft: &mut Draft, op: &OperationState) -> Arc<[PlanItem]> {
    let key = (ui.ctx().cumulative_pass_nr(), draft.runs.len());
    if let Some((built, rows)) = &draft.rows
        && *built == key
    {
        return Arc::clone(rows);
    }
    let rows: Arc<[PlanItem]> = merged_rows(op, &draft.runs).into();
    draft.rows = Some((key, Arc::clone(&rows)));
    rows
}

/// Why the plan this popup asked for was not built, while that is what the
/// popup must show.
///
/// A run in progress wins: reopening the popup during a run shows that run
/// and asks for no plan (see [`open`]), so a refusal recorded earlier is not
/// about it. With no scan loaded nothing was asked, and [`View::preparing`]
/// says so instead.
fn refusal(op: &OperationState, scan: &ScanState) -> Option<SubmitError> {
    let running = matches!(op.phase, CleanupPhase::Running | CleanupPhase::Stopping);
    match op.refused {
        Some(CleanupRefusal {
            request: RefusedRequest::Plan,
            error,
        }) if !running && scan.scan.is_some() => Some(error),
        _ => None,
    }
}

/// Why the engine refused to run the plan the popup now offers to confirm.
///
/// Only a refusal of the current revision, while it still awaits
/// confirmation, counts: a revised plan is a new confirmation, and once a
/// run is admitted the record is cleared by the dispatcher.
///
/// Invariant the confirm button relies on: while this is `Some`, no
/// `ExecuteApprovedPlan` for the revision is in flight. A click's intent is
/// dispatched later in the same frame (`app.rs` draws, then dispatches),
/// and `commands::settle_submit` then either clears the record (admitted)
/// or replaces it (refused again), so a record never outlives an answer.
fn execute_refusal(op: &OperationState) -> Option<SubmitError> {
    let awaiting = matches!(op.phase, CleanupPhase::Review | CleanupPhase::Stopped);
    match op.refused {
        Some(CleanupRefusal {
            request: RefusedRequest::Execute(plan),
            error,
        }) if awaiting && !op.authorized && op.revision == Some(plan) => Some(error),
        _ => None,
    }
}

/// Whether asking again can succeed: a full queue drains, and a scan the
/// review service does not hold yet is installed when its results arrive.
/// A stopped engine or a stub module answers the same way every time.
const fn retryable(err: SubmitError) -> bool {
    matches!(err, SubmitError::Busy | SubmitError::ScanMismatch { .. })
}

fn plural(count: usize, one: &str, many: &str) -> String {
    format!("{count} {}", if count == 1 { one } else { many })
}

/// A logical size in binary units with one truncated decimal: "12.8 KiB".
/// Truncation, so three targets that each read 12.8, 12.8 and 22.4 KiB also
/// total "48.0 KiB" as the frame shows. Deliberately not the shared
/// `projections::size_label`, which rounds to nearest and would break that
/// sum. The unit is chosen before truncating, so below TiB the value stays
/// under 1024.0 (1,048,575 bytes reads "1023.9 KiB").
fn truncated_size(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["KiB", "MiB", "GiB", "TiB"];
    if bytes < 1024 {
        return format!("{bytes} B");
    }
    let mut scale: u64 = 1024;
    let mut unit = 0;
    while unit + 1 < UNITS.len() && bytes / scale >= 1024 {
        scale *= 1024;
        unit += 1;
    }
    let tenths = u128::from(bytes) * 10 / u128::from(scale);
    format!("{}.{} {}", tenths / 10, tenths % 10, UNITS[unit])
}

/// Why an item left the plan or cannot run, in words.
const fn reason_text(reason: PlanItemReason) -> &'static str {
    match reason {
        PlanItemReason::NoTrash => "its volume has no usable Trash",
        PlanItemReason::TargetChanged => "the file changed since review",
        PlanItemReason::CounterpartChanged => "its kept copy changed since review",
        PlanItemReason::EvidenceChanged => "its review evidence changed",
        PlanItemReason::TrashMoveFailed => "the move to Trash failed",
        PlanItemReason::OutcomeUncertain => "the outcome of the move was uncertain",
    }
}

fn status_color(palette: &Palette, status: DialogStatus) -> Color32 {
    palette.color(match status {
        DialogStatus::Moved => Token::Green,
        DialogStatus::Moving => Token::Primary,
        DialogStatus::Failed | DialogStatus::StoppedChanged => Token::Red,
        DialogStatus::BlockedNoTrash | DialogStatus::NeedsCheck => Token::Amber,
        DialogStatus::Ready | DialogStatus::Waiting => Token::Muted,
    })
}

impl<'a> View<'a> {
    fn new(ui: &Ui, rows: Arc<[PlanItem]>, cx: &DialogCx<'a>) -> Self {
        Self {
            op: cx.operation,
            scan: cx.scan,
            queue: cx.queue,
            palette: theme::palette(dialog_host::mode_of(ui.ctx())),
            rows,
            out: RefCell::new(Vec::new()),
        }
    }

    /// Hands the intents this frame's controls sent to the dialog context.
    fn send(self, cx: &mut DialogCx<'_>) {
        for intent in self.out.into_inner() {
            cx.intents.push(intent);
        }
    }
}

impl View<'_> {
    fn member(&self, file: FileId) -> Option<&Member> {
        self.scan.results.as_ref()?.group_of(file)?.member(file)
    }

    fn name(&self, file: FileId) -> String {
        self.member(file)
            .map_or_else(|| format!("File {}", file.get()), |m| m.name.clone())
    }

    /// The full display path, which names a file unambiguously where two
    /// targets share a file name.
    fn path(&self, file: FileId) -> String {
        self.member(file)
            .map_or_else(|| self.name(file), |m| m.display_path.clone())
    }

    /// The folder as the cleanup frames print it, with a trailing slash.
    fn folder(&self, file: FileId) -> String {
        self.member(file).map_or_else(String::new, |m| {
            if m.folder.ends_with('/') {
                m.folder.clone()
            } else {
                format!("{}/", m.folder)
            }
        })
    }

    fn protected(&self, file: FileId) -> bool {
        self.member(file).is_some_and(|m| m.folder_protected)
            || self
                .queue
                .view
                .as_ref()
                .is_some_and(|view| view.is_protected(file))
    }

    /// The direct match between a target and the kept copy the plan names.
    /// Read from the group's edge, not the member's stored link: a later
    /// Make reference changes the counterpart, and the stored link then
    /// measures against a file this plan does not keep.
    fn measurement(&self, item: &PlanItem) -> Option<Measurement> {
        self.scan
            .results
            .as_ref()?
            .group_of(item.target)?
            .edge_between(item.target, item.counterpart)?
            .measurement_from(item.target)
    }

    fn match_label(&self, item: &PlanItem) -> String {
        match self.measurement(item) {
            Some(Measurement::Identical(_)) => "Identical".to_owned(),
            Some(Measurement::SameText) => "Same text".to_owned(),
            Some(Measurement::Similar(p)) => {
                format!("{}.{}% similar", p.get() / 10, p.get() % 10)
            }
            Some(Measurement::Containment { coverage, .. }) => {
                format!("{}.{}% contained", coverage.get() / 10, coverage.get() % 10)
            }
            None => "—".to_owned(),
        }
    }

    fn text(&self, text: impl Into<String>, style: CompactStyle, token: Token) -> RichText {
        RichText::new(text)
            .font(style.font_id())
            .color(self.palette.color(token))
    }

    fn supporting(&self, ui: &mut Ui, text: impl Into<String>) {
        ui.label(self.text(text, CompactStyle::Supporting, Token::Muted));
    }

    fn summary(&self, ui: &mut Ui, text: impl Into<String>) {
        ui.label(self.text(text, CompactStyle::Table, Token::Muted));
    }

    fn count(&self, status: PlanItemStatus) -> usize {
        self.rows.iter().filter(|r| r.status == status).count()
    }

    /// Idle or Building with no refusal recorded. Idle with a scan loaded
    /// means the plan request [`open`] pushed is still waiting for dispatch
    /// later in the same frame, so "Building" is true of both.
    fn preparing(&self, ui: &mut Ui) {
        if self.scan.scan.is_none() {
            self.summary(ui, "No scan results are loaded, so nothing is queued.");
        } else {
            self.summary(ui, "Building the cleanup plan…");
        }
    }

    /// The engine refused the plan request: nothing is being built, and the
    /// footer offers Try again when asking again can succeed.
    fn refused(&self, ui: &mut Ui, err: SubmitError) {
        self.summary(ui, "The cleanup plan was not built.");
        self.supporting(ui, commands::submit_error_text(err));
    }

    /// The engine refused the confirmed run: shown above the plan, which
    /// stays offered for confirmation.
    fn not_started(&self, ui: &mut Ui, err: SubmitError) {
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            self.summary(ui, RUN_NOT_STARTED);
            self.supporting(ui, commands::submit_error_text(err));
        });
    }

    fn review(&self, ui: &mut Ui) {
        let op = self.op;
        let blocked = op
            .items
            .iter()
            .filter(|i| i.status == PlanItemStatus::Blocked)
            .count();
        let mut parts = vec![plural(op.items.len(), "file queued", "files queued")];
        if blocked > 0 {
            parts.push(format!("{blocked} cannot be moved"));
        } else {
            let identical = op
                .items
                .iter()
                .all(|i| matches!(self.measurement(i), Some(Measurement::Identical(_))));
            if identical && !op.items.is_empty() {
                parts.push("all byte-identical".to_owned());
            }
            let mut kept: Vec<FileId> = op.items.iter().map(|i| i.counterpart).collect();
            kept.sort_unstable();
            kept.dedup();
            parts.push(plural(kept.len(), "kept copy", "kept copies"));
        }
        self.summary(ui, parts.join(" · "));
        self.table(ui);
        self.blocked_notices(ui);
        self.supporting(ui, STOP_RULE);
        self.destination(ui);
    }

    /// "Destination: system Trash · N logical size" for what the
    /// confirmation would move: blocked items stay in place and do not count.
    fn destination(&self, ui: &mut Ui) {
        let bytes: u64 = self
            .op
            .items
            .iter()
            .filter(|i| i.status == PlanItemStatus::Planned)
            .map(|i| i.size_bytes)
            .sum();
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            self.supporting(
                ui,
                format!(
                    "Destination: system Trash · {} logical size",
                    truncated_size(bytes)
                ),
            );
            self.supporting(ui, NO_PERMANENT_DELETE);
        });
    }

    /// Each blocked target, named, and what happens to it (frame `27:1678`).
    fn blocked_notices(&self, ui: &mut Ui) {
        let blocked: Vec<&PlanItem> = self
            .rows
            .iter()
            .filter(|r| r.status == PlanItemStatus::Blocked)
            .collect();
        if blocked.is_empty() {
            return;
        }
        self.notice(ui, |ui| {
            for item in blocked {
                let folder = self.folder(item.target);
                ui.label(self.text(
                    format!("{folder} is on a volume without a Trash folder."),
                    CompactStyle::Supporting,
                    Token::Ink,
                ));
            }
            ui.label(self.text(NEVER_DELETES, CompactStyle::Supporting, Token::Ink));
        });
    }

    fn notice(&self, ui: &mut Ui, body: impl FnOnce(&mut Ui)) {
        egui::Frame::new()
            .fill(self.palette.color(Token::AmberSoft))
            .corner_radius(theme::CORNER_RADIUS)
            .inner_margin(Vec2::new(12.0, 8.0))
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing.y = 2.0;
                body(ui);
            });
    }

    fn running(&self, ui: &mut Ui) {
        let live: Vec<&PlanItem> = self
            .op
            .items
            .iter()
            .filter(|i| i.status != PlanItemStatus::Blocked)
            .collect();
        let moved = live
            .iter()
            .filter(|i| i.status == PlanItemStatus::Succeeded)
            .count();
        self.summary(
            ui,
            format!("{moved} of {} moved", plural(live.len(), "file", "files")),
        );
        self.progress(ui, progress_fraction(moved, live.len()));
        self.table(ui);
        self.supporting(
            ui,
            "Each file and its kept copy are checked again just before the move.",
        );
        ui.vertical(|ui| {
            ui.spacing_mut().item_spacing.y = 0.0;
            self.supporting(ui, "Destination: system Trash");
            self.supporting(ui, "Stopping leaves the remaining files in place.");
        });
    }

    fn progress(&self, ui: &mut Ui, fraction: f32) {
        let (rect, _) =
            ui.allocate_exact_size(Vec2::new(ui.available_width(), 6.0), egui::Sense::hover());
        let painter = ui.painter();
        painter.rect_filled(rect, 3.0, self.palette.color(Token::Line));
        let mut done = rect;
        done.set_width(rect.width() * fraction.clamp(0.0, 1.0));
        painter.rect_filled(done, 3.0, self.palette.color(Token::Primary));
    }

    /// Stopped and finished: the summary counts, the table or the journal,
    /// and each file that left the plan named with its reason.
    fn ended(&self, ui: &mut Ui, draft: &Draft) {
        let moved = self.count(PlanItemStatus::Succeeded);
        // A Trash failure counts as failed, never as moved or stopped.
        let failed = self.count(PlanItemStatus::Failed);
        let stopped = self.count(PlanItemStatus::Stopped);
        let blocked = self.count(PlanItemStatus::Blocked);
        let left = self.count(PlanItemStatus::Planned);
        let mut parts = vec![format!("{moved} moved"), format!("{failed} failed")];
        if self.op.phase == CleanupPhase::Stopped {
            if stopped > 0 {
                parts.push(format!(
                    "stopped before {}",
                    plural(stopped, "changed file", "changed files")
                ));
            }
            if left > 0 {
                parts.push(format!("{left} left to confirm"));
            }
            if blocked > 0 {
                parts.push(format!("{blocked} blocked"));
            }
        }
        self.summary(ui, parts.join(" · "));
        if draft.journal {
            self.journal(ui, &draft.runs);
        } else {
            self.table(ui);
        }
        self.outcome_notices(ui, &draft.runs);
        if self.op.phase == CleanupPhase::Stopped {
            self.blocked_notices(ui);
            self.supporting(ui, STOP_RULE);
            self.destination(ui);
        } else {
            let total = self.rows.len() - blocked;
            if failed == 0 && stopped == 0 && left == 0 && moved > 0 {
                self.supporting(
                    ui,
                    format!(
                        "All {} moved to the system Trash.",
                        plural(moved, "file was", "files were")
                    ),
                );
            } else {
                self.supporting(
                    ui,
                    format!(
                        "{moved} of {} moved to the system Trash.",
                        plural(total, "file was", "files were")
                    ),
                );
            }
            self.supporting(ui, "Moved files can be restored from the system Trash.");
        }
    }

    /// Failed and changed files with their reasons, and every uncertain
    /// outcome with what reconciliation found, from every run's journal:
    /// the uncertain state itself never survives to a run's end (T8 settles
    /// it before reporting), so only the journal still shows it.
    fn outcome_notices(&self, ui: &mut Ui, runs: &[Arc<RunReport>]) {
        let mut lines = Vec::new();
        for row in self.rows.iter() {
            let reason = row.reason.map_or("", reason_text);
            match row.status {
                PlanItemStatus::Failed => lines.push(format!(
                    "{}: Failed, {reason}. It was taken out of the plan.",
                    self.path(row.target)
                )),
                PlanItemStatus::Stopped => lines.push(format!(
                    "{}: Changed since review, {reason}. It was taken out of the plan.",
                    self.path(row.target)
                )),
                _ => {}
            }
        }
        for run in runs {
            for (at, entry) in run.journal.iter().enumerate() {
                if entry.status != PlanItemStatus::NeedsReconciliation {
                    continue;
                }
                let found = run.journal[at + 1..]
                    .iter()
                    .find(|later| later.target == entry.target)
                    .map(|later| later.status);
                let outcome = match found {
                    Some(PlanItemStatus::Succeeded) => "it was found moved to Trash",
                    Some(PlanItemStatus::Planned) => {
                        "it was found not moved and returned to the plan"
                    }
                    _ => "it still needs a check",
                };
                lines.push(format!(
                    "{}: Needs check, {}; {outcome}.",
                    self.path(entry.target),
                    reason_text(PlanItemReason::OutcomeUncertain)
                ));
            }
        }
        if lines.is_empty() {
            return;
        }
        self.notice(ui, |ui| {
            for line in lines {
                ui.label(self.text(line, CompactStyle::Supporting, Token::Ink));
            }
        });
    }

    /// Show journal: every change of every run seen, in order.
    fn journal(&self, ui: &mut Ui, runs: &[Arc<RunReport>]) {
        egui::Frame::new()
            .fill(self.palette.color(Token::Code))
            .stroke(Stroke::new(
                theme::BORDER_WIDTH,
                self.palette.color(Token::Line),
            ))
            .corner_radius(theme::CORNER_RADIUS)
            .inner_margin(CELL_PAD)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                egui::ScrollArea::vertical()
                    .id_salt("fd.cleanup.journal")
                    .max_height(ROW_HEIGHT * VISIBLE_ROWS)
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        ui.spacing_mut().item_spacing.y = 2.0;
                        for (index, run) in runs.iter().enumerate() {
                            ui.label(self.text(
                                format!("Run {}", index + 1),
                                CompactStyle::GroupEmphasis,
                                Token::Ink,
                            ));
                            for entry in &run.journal {
                                let status = DialogStatus::of(entry.status);
                                let mut line =
                                    format!("{} — {}", self.path(entry.target), status.label());
                                if let Some(reason) = entry.reason {
                                    line.push_str(" — ");
                                    line.push_str(reason_text(reason));
                                }
                                ui.label(self.text(line, CompactStyle::PathDetail, Token::Ink));
                            }
                        }
                    });
            });
    }

    /// The File, Folder, Match, Kept copy, Size and Status table.
    ///
    /// The columns keep the frame's widths while they fit; under zoom or a
    /// narrow window the flexible ones shrink (see [`column_widths`]), and
    /// past their minimums the whole table, header included, scrolls
    /// sideways inside its own frame (spec §11.6, "grow or internally
    /// scroll"), so no column is ever drawn past the popup body.
    fn table(&self, ui: &mut Ui) {
        egui::Frame::new()
            .fill(self.palette.color(Token::Code))
            .stroke(Stroke::new(
                theme::BORDER_WIDTH,
                self.palette.color(Token::Line),
            ))
            .corner_radius(theme::CORNER_RADIUS)
            .show(ui, |ui| {
                ui.set_width(ui.available_width());
                ui.spacing_mut().item_spacing = Vec2::ZERO;
                let viewport = ui.available_width();
                let widths = column_widths(viewport - fixed_span());
                let width = viewport.max(widths.iter().sum::<f32>() + fixed_span());
                let revealed = RefCell::new(None);
                egui::ScrollArea::horizontal()
                    .id_salt("fd.cleanup.table.x")
                    .auto_shrink([false, true])
                    .show(ui, |ui| {
                        ui.set_width(width);
                        let header = row_rect(ui, width, HEADER_HEIGHT, egui::Sense::hover()).rect;
                        for (index, title) in
                            ["File", "Folder", "Match", "Kept copy", "Size", "Status"]
                                .into_iter()
                                .enumerate()
                        {
                            cell(
                                ui,
                                cell_rect(header, &widths, index),
                                [self.text(title, CompactStyle::GroupEmphasis, Token::Ink)],
                            );
                        }
                        egui::ScrollArea::vertical()
                            .id_salt("fd.cleanup.table")
                            .max_height(ROW_HEIGHT * VISIBLE_ROWS)
                            .auto_shrink([false, true])
                            .show_rows(ui, ROW_HEIGHT, self.rows.len(), |ui, range| {
                                let first = range.start;
                                let top = ui.cursor().top();
                                let pending = ui.data(|d| d.get_temp::<usize>(pending_row_id()));
                                let mut focused = None;
                                for (index, item) in range.clone().zip(&self.rows[range]) {
                                    let response = self.row(ui, width, &widths, item);
                                    let arrived = pending == Some(index);
                                    if arrived {
                                        response.request_focus();
                                        ui.data_mut(|d| d.remove::<usize>(pending_row_id()));
                                    }
                                    if response.gained_focus() || arrived {
                                        // Consumed by this vertical area, the
                                        // innermost one still open, so a row
                                        // Tab or a row key reaches at the
                                        // table's edge scrolls into view.
                                        response.scroll_to_me(None);
                                        revealed
                                            .replace(Some(response.rect.intersect(ui.clip_rect())));
                                    }
                                    if response.has_focus() {
                                        focused = Some((index, response.id));
                                    }
                                }
                                if let Some((current, id)) = focused {
                                    // A page is the table's own viewport,
                                    // not what the popup body leaves of it:
                                    // at 200% on 1024 × 600 the body shows
                                    // about one row, and Page Down would be
                                    // no more than Down. The body scrolls
                                    // to the target row instead.
                                    let page = rows_in(ROW_HEIGHT * VISIBLE_ROWS);
                                    if let Some(to) = self.row_keys(ui, id, current, page) {
                                        // The target may lie outside the drawn
                                        // range, so it cannot take focus yet:
                                        // scroll its slot into view now, without
                                        // animation, and focus it on the next
                                        // frame, when `show_rows` draws it.
                                        ui.data_mut(|d| d.insert_temp(pending_row_id(), to));
                                        let y = if to >= first {
                                            top + rows_span(to - first)
                                        } else {
                                            top - rows_span(first - to)
                                        };
                                        let slot = Rect::from_min_size(
                                            egui::pos2(ui.min_rect().left(), y),
                                            Vec2::new(width, ROW_HEIGHT),
                                        );
                                        ui.scroll_to_rect_animation(
                                            slot,
                                            None,
                                            egui::style::ScrollAnimation::none(),
                                        );
                                        ui.ctx().request_repaint();
                                    }
                                }
                            });
                    });
                // ORDER: after both table areas have closed, so the popup
                // body's scroll area is the innermost one left and takes
                // this target. egui hands a target to the innermost open
                // area alone, on both axes, and the body's own reveal
                // (`dialog_host::reveal_focused`) skips a row because the
                // table's clips cut it; without this, a row focused by Tab
                // could sit below the body's visible clip at 200% zoom.
                if let Some(rect) = revealed.into_inner() {
                    ui.scroll_to_rect(rect, None);
                }
            });
    }

    /// One plan item's row: focusable, so the keyboard reaches each file's
    /// full paths, which the truncated cells cannot show (spec line 1125:
    /// hover alone is insufficient). Focus, or the pointer over the row,
    /// opens a tooltip naming the file's and its kept copy's full display
    /// paths. Tab and Shift+Tab move between the drawn rows; the row keys
    /// reach every row (see [`View::row_keys`]).
    fn row(&self, ui: &mut Ui, width: f32, widths: &[f32; 6], item: &PlanItem) -> egui::Response {
        let status = DialogStatus::of(item.status);
        // The row's id is its file's, not egui's positional auto id: the
        // virtualised table draws a different item first as it scrolls, and
        // a positional id would leave focus on the slot, not the file.
        let rect = row_rect(ui, width, ROW_HEIGHT, egui::Sense::hover()).rect;
        let response = ui.interact(
            rect,
            egui::Id::unique(("fd.cleanup.row", item.target)),
            egui::Sense::focusable_noninteractive(),
        );
        let target = self.path(item.target);
        let kept = self.path(item.counterpart);
        let label = format!("{target}, kept copy {kept}");
        response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Row, true, &label));
        let painter = ui.painter();
        painter.rect_filled(rect, 0.0, self.palette.color(Token::Surface));
        painter.hline(
            rect.x_range(),
            rect.top(),
            Stroke::new(theme::BORDER_WIDTH, self.palette.color(Token::Line)),
        );
        if response.has_focus() {
            painter.rect_stroke(
                rect,
                0.0,
                Stroke::new(theme::BORDER_WIDTH, self.palette.color(Token::Focus)),
                egui::StrokeKind::Inside,
            );
        }

        let marker = self
            .protected(item.counterpart)
            .then(|| self.text(" · protected", CompactStyle::Supporting, Token::Muted));
        let state_style = if matches!(status, DialogStatus::Ready | DialogStatus::Waiting) {
            CompactStyle::Table
        } else {
            CompactStyle::ControlLabel
        };
        let at = |index| cell_rect(rect, widths, index);
        cell(
            ui,
            at(0),
            [self.text(self.name(item.target), CompactStyle::Table, Token::Ink)],
        );
        cell(
            ui,
            at(1),
            [self.text(self.folder(item.target), CompactStyle::Table, Token::Muted)],
        );
        cell(
            ui,
            at(2),
            [self.text(self.match_label(item), CompactStyle::Table, Token::Ink)],
        );
        kept_cell(
            ui,
            at(3),
            self.text(self.name(item.counterpart), CompactStyle::Table, Token::Ink),
            self.text(
                self.folder(item.counterpart),
                CompactStyle::Supporting,
                Token::Muted,
            ),
            marker,
        );
        cell(
            ui,
            at(4),
            [self.text(
                truncated_size(item.size_bytes),
                CompactStyle::Table,
                Token::Muted,
            )],
        );
        cell(
            ui,
            at(5),
            [RichText::new(status.label())
                .font(state_style.font_id())
                .color(status_color(self.palette, status))],
        );

        // The pointer test reads the row's rect, not `response.hovered()`:
        // the cell labels are drawn over the row and take its hover.
        if response.has_focus() || ui.rect_contains_pointer(rect) {
            egui::Tooltip::for_widget(&response).show(|ui| {
                ui.spacing_mut().item_spacing.y = 2.0;
                ui.label(self.text(target, CompactStyle::PathDetail, Token::Ink));
                ui.label(self.text("Kept copy", CompactStyle::Supporting, Token::Muted));
                ui.label(self.text(kept, CompactStyle::PathDetail, Token::Ink));
            });
        }
        response
    }

    /// Reads the row-focus keys while row `current` of the table has focus
    /// (spec §11.10, the Findings table's "Move row focus" set): Up and
    /// Down, Page Up and Page Down by `page` rows, Home and End. Returns
    /// the row to move to, if any.
    ///
    /// Tab is the only way into the table, and Tab from a row still leaves
    /// it, so this is what reaches rows the virtualised table has not drawn
    /// (NFR-005); Tab alone stops at the drawn ones. Esc and Enter are
    /// consumed by the dialog host before the body draws. The keys are
    /// consumed here, and the workspace behind the modal reads none of them
    /// while a popup is open (`shell.rs`, `input_enabled`).
    fn row_keys(&self, ui: &Ui, id: egui::Id, current: usize, page: usize) -> Option<usize> {
        // Arrow keys would otherwise also move egui's own focus to the
        // geometrically nearest widget, racing this navigation.
        ui.memory_mut(|m| {
            m.set_focus_lock_filter(
                id,
                egui::EventFilter {
                    horizontal_arrows: false,
                    vertical_arrows: true,
                    tab: false,
                    escape: false,
                },
            );
        });
        let last = self.rows.len().saturating_sub(1);
        let pressed = |key| ui.input_mut(|i| i.consume_key(egui::Modifiers::NONE, key));
        let mut target = None;
        if pressed(egui::Key::ArrowDown) {
            target = Some((current + 1).min(last));
        }
        if pressed(egui::Key::ArrowUp) {
            target = Some(current.saturating_sub(1));
        }
        if pressed(egui::Key::PageDown) {
            target = Some((current + page).min(last));
        }
        if pressed(egui::Key::PageUp) {
            target = Some(current.saturating_sub(page));
        }
        if pressed(egui::Key::Home) {
            target = Some(0);
        }
        if pressed(egui::Key::End) {
            target = Some(last);
        }
        target.filter(|&to| to != current)
    }

    fn footer(&self, ui: &mut Ui, draft: &mut Draft) -> DialogResponse {
        let op = self.op;
        let moved_so_far = |what: &str| {
            let moved = self.count(PlanItemStatus::Succeeded);
            format!("{} {what}", plural(moved, "file", "files"))
        };
        let note = match op.phase {
            CleanupPhase::Idle | CleanupPhase::Building | CleanupPhase::Review => {
                "Nothing has been removed.".to_owned()
            }
            CleanupPhase::Running | CleanupPhase::Stopping => {
                let moved = op
                    .items
                    .iter()
                    .filter(|i| i.status == PlanItemStatus::Succeeded)
                    .count();
                format!("{} moved so far.", plural(moved, "file", "files"))
            }
            CleanupPhase::Stopped => moved_so_far("moved. Confirm the rest to continue."),
            CleanupPhase::Finished => moved_so_far("moved to Trash."),
        };
        let mut response = DialogResponse::KeepOpen;
        if let Some(err) = refusal(op, self.scan) {
            ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
                ui.spacing_mut().item_spacing.x = 8.0;
                self.supporting(ui, "Nothing has been removed.");
                ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
                    if retryable(err)
                        && let Some(scan) = self.scan.scan
                        && ui.add(self.secondary_button("Try again", false)).clicked()
                    {
                        self.cx_push(UiIntent::Submit(EngineRequest::BuildCleanupPlan(
                            BuildCleanupPlan { scan },
                        )));
                    }
                    let cancel = ui.add(self.secondary_button("Cancel", true));
                    if std::mem::take(&mut draft.focus_cancel) {
                        cancel.request_focus();
                    }
                    if cancel.clicked() {
                        response = DialogResponse::Close;
                    }
                });
            });
            return response;
        }
        // Both layouts centre on the cross axis and span the whole 30-unit
        // footer slot, so the note and the buttons share one centre line.
        // egui aligns a button's label by its Ui's layout, not the button's
        // own height: `Align::Min` here draws each label at the top of its
        // button. `ui.horizontal` is avoided too: its row starts at
        // `interact_size.y` (18) high, and the note would centre on that.
        ui.with_layout(Layout::left_to_right(Align::Center), |ui| {
            ui.spacing_mut().item_spacing.x = 8.0;
            self.supporting(ui, note);
            ui.with_layout(Layout::right_to_left(Align::Center), |ui| match op.phase {
                CleanupPhase::Idle | CleanupPhase::Building | CleanupPhase::Review => {
                    self.confirm_button(ui, draft);
                    let cancel = ui.add(self.secondary_button("Cancel", true));
                    if draft.focus_cancel
                        && matches!(op.phase, CleanupPhase::Review | CleanupPhase::Idle)
                    {
                        cancel.request_focus();
                        draft.focus_cancel = false;
                    }
                    if cancel.clicked() {
                        response = DialogResponse::Close;
                    }
                }
                CleanupPhase::Running | CleanupPhase::Stopping => {
                    self.confirm_button(ui, draft);
                    let running = op.phase == CleanupPhase::Running;
                    let stop = ui.add_enabled(running, self.secondary_button("Stop", false));
                    if stop.clicked()
                        && let Some(revision) = op.revision
                    {
                        self.cx_push(UiIntent::Submit(EngineRequest::StopCleanup(revision)));
                    }
                }
                CleanupPhase::Stopped => {
                    self.confirm_button(ui, draft);
                    if ui.add(self.secondary_button("Close", false)).clicked() {
                        response = DialogResponse::Close;
                    }
                    self.journal_toggle(ui, draft);
                }
                CleanupPhase::Finished => {
                    let close = egui::Button::new(self.text(
                        "Close",
                        CompactStyle::ControlLabel,
                        Token::White,
                    ))
                    .fill(self.palette.color(Token::Primary))
                    .min_size(Vec2::new(0.0, 30.0));
                    if ui.add(close).clicked() {
                        response = DialogResponse::Close;
                    }
                    self.journal_toggle(ui, draft);
                }
            });
        });
        response
    }

    fn journal_toggle(&self, ui: &mut Ui, draft: &mut Draft) {
        let label = if draft.journal {
            "Hide journal"
        } else {
            "Show journal"
        };
        if ui.add(self.secondary_button(label, false)).clicked() {
            draft.journal = !draft.journal;
        }
    }

    fn secondary_button(&self, label: &str, emphasis: bool) -> egui::Button<'static> {
        let border = if emphasis {
            Token::Primary
        } else {
            Token::Line
        };
        egui::Button::new(self.text(label, CompactStyle::ControlLabel, Token::Ink))
            .fill(self.palette.color(Token::Surface))
            .stroke(Stroke::new(
                if emphasis { 2.0 } else { theme::BORDER_WIDTH },
                self.palette.color(border),
            ))
            .min_size(Vec2::new(0.0, 30.0))
    }

    /// "Move N files to Trash": enabled only for an unconfirmed plan with
    /// something to move that this popup has not already submitted, or whose
    /// submission the engine refused for a reason that can pass (Busy). While
    /// a run is in progress it reads "Moving…" and stays disabled.
    ///
    /// Re-enabling after a refusal keeps single flight: [`execute_refusal`]
    /// is `Some` only when no request for the revision is in flight, and the
    /// engine itself starts a revision at most once, answering a repeat with
    /// `ExecutionRefused`. A refusal that cannot pass (a stopped engine)
    /// keeps the button disabled whatever this popup submitted.
    fn confirm_button(&self, ui: &mut Ui, draft: &mut Draft) {
        let op = self.op;
        let count = op.confirmed_count();
        let running = matches!(op.phase, CleanupPhase::Running | CleanupPhase::Stopping);
        let label = if running {
            "Moving…".to_owned()
        } else {
            format!("Move {} to Trash", plural(count, "file", "files"))
        };
        let enabled = matches!(op.phase, CleanupPhase::Review | CleanupPhase::Stopped)
            && !op.authorized
            && count > 0
            && op.revision.is_some()
            && execute_refusal(op).map_or(draft.submitted != op.revision, retryable);
        let button = egui::Button::new(self.text(label, CompactStyle::ControlLabel, Token::White))
            .fill(self.palette.color(Token::Red))
            .min_size(Vec2::new(0.0, 30.0));
        if ui.add_enabled(enabled, button).clicked()
            && enabled
            && let Some(plan) = op.revision
        {
            draft.submitted = Some(plan);
            self.cx_push(UiIntent::Submit(EngineRequest::ExecuteApprovedPlan(
                ExecuteApprovedPlan { plan },
            )));
        }
    }

    fn cx_push(&self, intent: UiIntent) {
        self.out.borrow_mut().push(intent);
    }
}

/// The gaps and the row's inner padding: the part of the table's width
/// that is not column.
fn fixed_span() -> f32 {
    COLUMNS[1..].iter().map(|_| COLUMN_GAP).sum::<f32>() + 2.0 * CELL_PAD
}

/// The column widths for `room` units of column space (P4, spec §11.6).
///
/// Every column keeps its frame width while they all fit. Below that each
/// one shrinks from its frame width toward its [`MIN_COLUMNS`] width by the
/// same fraction, so only the flexible columns (File, Folder, Kept copy)
/// move; past the minimums the widths stay there and the table scrolls
/// sideways. Rejected: scaling all six columns alike. Match, Size and
/// Status hold short fixed words ("Identical", "12.8 KiB", "Blocked: no
/// Trash") that become unreadable once truncated, where a truncated name or
/// folder is still recognisable and the focused row shows it in full.
fn column_widths(room: f32) -> [f32; 6] {
    let natural: f32 = COLUMNS.iter().sum();
    let least: f32 = MIN_COLUMNS.iter().sum();
    let t = ((room - least) / (natural - least)).clamp(0.0, 1.0);
    std::array::from_fn(|i| MIN_COLUMNS[i] + (COLUMNS[i] - MIN_COLUMNS[i]) * t)
}

/// Allocates one full-width row or header band of exactly `height`.
///
/// Its cells are drawn afterwards into child Uis of the returned rect
/// (see [`cell`]), never through `scope_builder` or `allocate_ui_*` on this
/// Ui. Those move the parent's cursor to the bottom of what the child
/// actually drew (egui's `advance_after_rects` sets `cursor.min.y`; it does
/// not take a maximum), so after this allocation they would rewind the
/// cursor to the bottom of the row's text: rows shrink to their text
/// height (about 33 units, T24 triage), the header band to one line, each
/// row draws over the rest of the previous one's fill, and `show_rows`,
/// which assumes `ROW_HEIGHT` per row, leaves blank space under the last.
fn row_rect(ui: &mut Ui, width: f32, height: f32, sense: egui::Sense) -> egui::Response {
    ui.allocate_exact_size(Vec2::new(width, height), sense).1
}

/// Where the table keeps the row that a row key moved to and that takes
/// focus once drawn (see [`View::row_keys`]). egui temp data, not the
/// draft: it lives across the frames of one move and nothing else.
fn pending_row_id() -> egui::Id {
    egui::Id::unique("fd.cleanup.row.pending")
}

/// The rows wholly visible in `height`, at least one: a page for Page Up
/// and Page Down.
#[expect(
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    reason = "a finite, non-negative row count, floored"
)]
fn rows_in(height: f32) -> usize {
    (height / ROW_HEIGHT).floor().max(1.0) as usize
}

/// The share of `total` that `done` is, for the progress bar: 0 for an
/// empty run, never above 1.
///
/// Correct for any count. Rejected: converting each count through `u16`
/// to reach a lossless `f32::from`, which saturated both sides above 65,535
/// items, so 70,000 of 100,000 read as a full bar. The precision `as`
/// gives up is harmless here: above 2^24 a count rounds to the nearest
/// representable `f32`, a relative error near 6e-8, far below one pixel of
/// any bar.
#[expect(
    clippy::cast_precision_loss,
    reason = "a ratio for display; the rounding above 2^24 is far below a pixel"
)]
fn progress_fraction(done: usize, total: usize) -> f32 {
    if total == 0 {
        return 0.0;
    }
    (done as f32 / total as f32).min(1.0)
}

/// The height of `rows` table rows.
#[expect(
    clippy::cast_precision_loss,
    reason = "row counts stay far below f32's 2^24 exact-integer range"
)]
fn rows_span(rows: usize) -> f32 {
    rows as f32 * ROW_HEIGHT
}

/// Column `index`'s rect within `row`, inside the row's padding.
fn cell_rect(row: Rect, widths: &[f32; 6], index: usize) -> Rect {
    let left = row.left() + CELL_PAD + widths[..index].iter().map(|w| w + COLUMN_GAP).sum::<f32>();
    Rect::from_min_size(
        egui::pos2(left, row.top()),
        Vec2::new(widths[index], row.height()),
    )
}

/// The Kept copy cell: the kept copy's name over its folder, and, when the
/// kept copy is protected, the "· protected" marker after the folder.
///
/// The marker is a safety display (Q-R3-1): it is never elided, so a reader
/// always sees that the copy being kept is protected. Only the folder
/// shortens, in the same truncated ellipsis form as [`cell`], into what
/// the marker leaves of the cell. The marker is measured unwrapped and
/// never truncated; Kept copy's 112-unit floor in [`MIN_COLUMNS`] is wider
/// than the marker, and past that floor the table scrolls sideways, so the
/// marker stays reachable at every size and zoom.
///
/// The folder and the marker are painted as one accessible label carrying
/// their full joined text, as the single label this cell drew before did,
/// so the accessible name stays "<folder> · protected". Rejected: two
/// `Label`s side by side, which would split that name in two. Centring
/// follows [`cell`]: the block's height is known before anything is added.
fn kept_cell(ui: &mut Ui, rect: Rect, name: RichText, folder: RichText, marker: Option<RichText>) {
    let mut ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(rect)
            .layout(Layout::top_down(Align::Min)),
    );
    ui.spacing_mut().item_spacing.y = 0.0;
    let lay = |ui: &Ui, text: RichText, wrap, width| {
        egui::WidgetText::from(text).into_galley(
            ui,
            Some(wrap),
            width,
            egui::FontSelection::Default,
        )
    };
    let name = lay(&ui, name, egui::TextWrapMode::Truncate, rect.width());
    let marker = marker.map(|m| lay(&ui, m, egui::TextWrapMode::Extend, f32::INFINITY));
    let marker_width = marker.as_ref().map_or(0.0, |m| m.size().x);
    let folder = lay(
        &ui,
        folder,
        egui::TextWrapMode::Truncate,
        (rect.width() - marker_width).max(0.0),
    );
    let line = Vec2::new(
        folder.size().x + marker_width,
        marker
            .as_ref()
            .map_or(folder.size().y, |m| m.size().y.max(folder.size().y)),
    );
    ui.add_space(((rect.height() - name.size().y - line.y) / 2.0).max(0.0));
    ui.add(egui::Label::new(name));
    let full = match &marker {
        Some(m) => format!("{}{}", folder.text(), m.text()),
        None => folder.text().to_owned(),
    };
    let (at, response) = ui.allocate_exact_size(line, egui::Sense::hover());
    response.widget_info(|| egui::WidgetInfo::labeled(egui::Role::Label, ui.is_enabled(), &full));
    if ui.is_rect_visible(at) {
        // The galleys carry their own colours from the RichText; the
        // fallback colour is never used.
        let fallback = ui.visuals().text_color();
        let folder_width = folder.size().x;
        ui.painter().galley(at.min, folder, fallback);
        if let Some(marker) = marker {
            ui.painter()
                .galley(at.min + Vec2::new(folder_width, 0.0), marker, fallback);
        }
    }
}

/// One table cell: its lines stacked, truncated rather than wrapped into
/// the next column, and centred as a block in the cell's height.
///
/// The lines are laid out before anything is added, so the block's height
/// is known and the offset to centre it can be added first. Rejected: a
/// `top_down` layout `with_main_align(Align::Center)`. egui reads a
/// layout's main alignment only to align content within a single widget,
/// such as a button's text; it never places child widgets, so the lines
/// stacked from the cell's top. `egui::Aligned` would centre by measuring
/// on a discarded pass, which a virtualized table pays on every scroll.
fn cell<const N: usize>(ui: &mut Ui, rect: Rect, lines: [RichText; N]) {
    let mut ui = ui.new_child(
        egui::UiBuilder::new()
            .max_rect(rect)
            .layout(Layout::top_down(Align::Min)),
    );
    ui.spacing_mut().item_spacing.y = 0.0;
    let galleys = lines.map(|line| {
        egui::WidgetText::from(line).into_galley(
            &ui,
            Some(egui::TextWrapMode::Truncate),
            rect.width(),
            egui::FontSelection::Default,
        )
    });
    let height: f32 = galleys.iter().map(|g| g.size().y).sum();
    ui.add_space(((rect.height() - height) / 2.0).max(0.0));
    for galley in galleys {
        ui.add(egui::Label::new(galley));
    }
}

#[cfg(test)]
mod tests {
    use std::cell::Cell;
    use std::hash::{Hash, Hasher};
    use std::sync::Arc;

    use fuzzy_dedupe_domain::{FileId, PlanItem, PlanItemStatus, PlanRevision};
    use fuzzy_dedupe_engine::cleanup_sim::RunReport;

    use super::{
        Draft, merged_rows, newest_per_key, progress_fraction, rows_for_pass, truncated_size,
    };
    use crate::presentation::state::{CleanupPhase, OperationState};

    #[test]
    fn truncated_size_truncates_and_never_reads_1024_of_a_unit_below_tib() {
        const KIB: u64 = 1024;
        const MIB: u64 = KIB * 1024;
        const GIB: u64 = MIB * 1024;
        const TIB: u64 = GIB * 1024;
        let cases = [
            (1023, "1023 B"),
            (KIB, "1.0 KiB"),
            (13_107, "12.7 KiB"),
            (13_108, "12.8 KiB"),
            // The rounding formatter reads these as 1.0 of the next unit.
            (MIB - 1, "1023.9 KiB"),
            (GIB - 1, "1023.9 MiB"),
            (TIB - 1, "1023.9 GiB"),
            (TIB, "1.0 TiB"),
        ];
        for (bytes, label) in cases {
            assert_eq!(truncated_size(bytes), label, "{bytes} bytes");
        }
    }

    fn item(target: u64, status: PlanItemStatus) -> PlanItem {
        PlanItem {
            target: FileId::new(target),
            counterpart: FileId::new(1_000 + target),
            size_bytes: target,
            status,
            reason: None,
        }
    }

    fn report(plan: u64, items: Vec<PlanItem>) -> Arc<RunReport> {
        Arc::new(RunReport {
            plan: PlanRevision::new(plan),
            items,
            journal: Vec::new(),
        })
    }

    /// The merge as it was before it was indexed: each item replaces the
    /// first row with its target, found by scanning the rows. The oracle
    /// the indexed merge must agree with.
    fn scanned_rows(op: &OperationState, runs: &[Arc<RunReport>]) -> Vec<PlanItem> {
        let reports = runs.iter().flat_map(|r| r.items.iter());
        let ended = matches!(op.phase, CleanupPhase::Stopped | CleanupPhase::Finished);
        let newer: Vec<&PlanItem> = if ended {
            op.items.iter().chain(reports).collect()
        } else {
            reports.chain(&op.items).collect()
        };
        let mut rows: Vec<PlanItem> = Vec::new();
        for item in newer {
            match rows.iter_mut().find(|row| row.target == item.target) {
                Some(row) => *row = *item,
                None => rows.push(*item),
            }
        }
        rows
    }

    #[test]
    fn merged_rows_match_the_scanning_merge_in_every_phase() {
        use PlanItemStatus::{Failed, Planned, Stopped, Succeeded};
        // Two runs and a live list that overlap on some targets and not
        // others, with one target (3) in all three and one (9) only live,
        // so both "first appearance" and "newest wins" are exercised.
        let runs = [
            report(
                1,
                vec![item(1, Succeeded), item(2, Failed), item(3, Stopped)],
            ),
            report(
                2,
                vec![item(3, Succeeded), item(4, Failed), item(1, Planned)],
            ),
        ];
        let live = vec![
            item(9, Planned),
            item(3, Planned),
            item(5, Planned),
            item(4, Planned),
        ];
        for phase in [
            CleanupPhase::Idle,
            CleanupPhase::Building,
            CleanupPhase::Review,
            CleanupPhase::Running,
            CleanupPhase::Stopping,
            CleanupPhase::Stopped,
            CleanupPhase::Finished,
        ] {
            let op = OperationState {
                items: live.clone(),
                phase,
                ..OperationState::default()
            };
            for runs in [&runs[..0], &runs[..1], &runs[..]] {
                assert_eq!(
                    merged_rows(&op, runs),
                    scanned_rows(&op, runs),
                    "{phase:?} with {} reports",
                    runs.len()
                );
            }
        }
        // The two phase orders really differ: a run's report wins once it
        // has ended, the live item while it has not.
        let at = |phase| {
            let op = OperationState {
                items: live.clone(),
                phase,
                ..OperationState::default()
            };
            merged_rows(&op, &runs)
                .into_iter()
                .find(|row| row.target == FileId::new(3))
                .map(|row| row.status)
        };
        assert_eq!(at(CleanupPhase::Running), Some(Planned));
        assert_eq!(at(CleanupPhase::Finished), Some(Succeeded));
    }

    /// A key that counts how often it is compared for equality.
    struct Counted<'a> {
        id: FileId,
        comparisons: &'a Cell<usize>,
    }

    impl PartialEq for Counted<'_> {
        fn eq(&self, other: &Self) -> bool {
            self.comparisons.set(self.comparisons.get() + 1);
            self.id == other.id
        }
    }

    impl Eq for Counted<'_> {}

    impl Hash for Counted<'_> {
        fn hash<H: Hasher>(&self, state: &mut H) {
            self.id.hash(state);
        }
    }

    #[test]
    fn newest_per_key_does_linear_work() {
        // 10,000 distinct targets, then every one again: a scan of the rows
        // makes n² = 100 million comparisons here (measured); an index
        // makes about one per repeated item, plus rare hash-tag collisions.
        const N: u64 = 10_000;
        let first: Vec<PlanItem> = (0..N).map(|t| item(t, PlanItemStatus::Planned)).collect();
        let second: Vec<PlanItem> = (0..N).map(|t| item(t, PlanItemStatus::Succeeded)).collect();
        let comparisons = Cell::new(0);
        let rows = newest_per_key(first.iter().chain(&second), |item| Counted {
            id: item.target,
            comparisons: &comparisons,
        });
        assert_eq!(
            rows, second,
            "one row per target, newest state, first order"
        );
        let items = usize::try_from(2 * N).unwrap_or(usize::MAX);
        assert!(
            comparisons.get() <= 2 * items,
            "{} key comparisons for {items} items",
            comparisons.get()
        );
    }

    #[test]
    fn progress_fraction_is_right_past_the_u16_range() {
        let reads = |done, total, expected: f32| {
            let fraction = progress_fraction(done, total);
            assert!(
                (fraction - expected).abs() < 1e-6,
                "{done} of {total} reads {fraction}, not {expected}"
            );
        };
        reads(0, 0, 0.0);
        reads(1, 4, 0.25);
        reads(65_535, 65_535, 1.0);
        // Both sides past u16::MAX: the saturating conversion read 1 here.
        reads(70_000, 100_000, 0.7);
        reads(65_536, 131_072, 0.5);
        reads(usize::MAX / 2, usize::MAX, 0.5);
        reads(usize::MAX, usize::MAX, 1.0);
        assert!(progress_fraction(65_535, 65_536) < 1.0, "one short of full");
    }

    #[test]
    fn rows_are_built_once_per_pass_and_rebuilt_for_a_new_report() {
        let ctx = egui::Context::default();
        let mut draft = Draft::default();
        let mut op = OperationState {
            items: vec![item(1, PlanItemStatus::Planned)],
            phase: CleanupPhase::Running,
            ..OperationState::default()
        };
        // egui insists that a pass's texture changes are taken; nothing
        // here paints, so they are dropped.
        let pass = |run: &mut dyn FnMut(&mut egui::Ui)| {
            ctx.run_ui(egui::RawInput::default(), |ui| run(ui))
                .textures_delta
                .clear();
        };
        pass(&mut |ui| {
            let body = rows_for_pass(ui, &mut draft, &op);
            let footer = rows_for_pass(ui, &mut draft, &op);
            assert!(
                Arc::ptr_eq(&body, &footer),
                "the footer reuses the body's rows"
            );
            // A report recorded later in the same pass is not hidden.
            draft
                .runs
                .push(report(1, vec![item(2, PlanItemStatus::Failed)]));
            let after = rows_for_pass(ui, &mut draft, &op);
            assert_eq!(after.len(), 2, "the new report's row is shown");
        });
        // A new pass never reuses the last pass's rows.
        op.items[0].status = PlanItemStatus::Succeeded;
        pass(&mut |ui| {
            let rows = rows_for_pass(ui, &mut draft, &op);
            assert_eq!(rows[1].status, PlanItemStatus::Succeeded);
        });
    }
}
