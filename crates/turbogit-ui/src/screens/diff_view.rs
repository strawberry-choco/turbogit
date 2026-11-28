//! The diff viewer. A read-only comparison is nsh-base's `DiffView`, which
//! owns row virtualization, line selection, hunk navigation and gap
//! expansion. A comparison that accepts staging (the working tree against
//! HEAD, from the Commit tab's preview) uses the N0-proven fallback: a
//! virtual list of rows with a canvas gutter, a per-line checkbox, the hunk
//! verbs, the staged-line oracle from `turbogit-app`, and the reveal bars.
//!
//! The oracle is never re-derived here: every staged answer and every hunk
//! ordinal comes from `turbogit_app::staged_lines` / `granular`.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration;

use nsh_base::{DiffLayout, DiffViewApi, diff_view, theme};
use nsh_core::prelude::*;
use nsh_core::{EllipsizeMode, TouchEvent, TouchPhase};
use turbogit_app::diff_model::{
    DiffValue, DisplayRow, FileMeta, Hidden, PaneKind, RowKind, line_counts, pane_kind,
};
use turbogit_app::granular::{self, Direction, HunkTarget};
use turbogit_app::keyed_read::{ContextTarget, DiffTarget, Keyed, Read};
use turbogit_app::reveals::{Ask, Edge};
use turbogit_app::staged_lines::{self, FileLineSets};
use turbogit_app::state::AppState;
use turbogit_domain::model::{ChangeRef, ChangeStatus, DiffHighlighting, DiffWhitespace};
use unicode_width::UnicodeWidthChar;

use crate::bridge::AppHandle;
use crate::screens::image_diff;
use crate::test_ids;
use crate::theme as data;
use crate::ui::button::{ButtonProps, ButtonVariant, button};
use crate::ui::checkbox::{CheckboxProps, CheckboxState, checkbox};
use crate::ui::dialog::{DialogAction, DialogProps, dialog};
use crate::ui::icon::{Icon, icon};
use crate::ui::icon_button::{IconButtonProps, icon_button};
use crate::ui::popover::{PopoverProps, popover};
use crate::ui::scrollbar::AxisScroll;
use crate::ui::{HBAR_HEIGHT, hbar};

const TICK_MS: u64 = 120;
const ROW_HEIGHT: f32 = 22.0;
/// The staging rows' gutter: the staging checkbox, the line number, and the
/// sign. Every row reserves all three cells, so a number sits in one column
/// whether or not its own row carries a checkbox.
const CHECK_CELL: f32 = 18.0;
const NUMBER_CELL: f32 = 40.0;
const SIGN_CELL: f32 = 14.0;
const CELL_GAP: f32 = 4.0;
/// Where a code line's text starts: the gutter's cells, the gaps between
/// them, and the gap that keeps the text off the sign. The char-drag anchor
/// and caret map a press's x to a character with it.
pub const TEXT_X: f32 = CHECK_CELL + NUMBER_CELL + SIGN_CELL + 3.0 * CELL_GAP;
/// The monospaced face's advance at `TYPE_BODY`.
pub const CHAR_WIDTH: f32 = 7.2;

/// One painted row of the staging fallback, unified: one line per row.
#[derive(Clone, Debug, PartialEq)]
enum RowData {
    Meta {
        text: String,
    },
    Hunk {
        text: String,
        hunk: usize,
    },
    Context {
        text: String,
        hunk: usize,
        old_no: usize,
        number: usize,
    },
    Changed(Changed),
    Gap {
        gap: u32,
        file: usize,
        hidden_left: Option<u32>,
        label: String,
    },
    Revealed {
        gap: u32,
        file: usize,
        hunk: usize,
        old_no: usize,
        number: usize,
        text: String,
    },
}

impl RowData {
    /// The painted width of a code line, in columns. Meta, hunk and gap rows
    /// span the pane and never set the column's width.
    fn code_cols(&self) -> Option<usize> {
        match self {
            RowData::Changed(changed) => Some(line_cols(&changed.text)),
            RowData::Context { text, .. } | RowData::Revealed { text, .. } => Some(line_cols(text)),
            RowData::Meta { .. } | RowData::Hunk { .. } | RowData::Gap { .. } => None,
        }
    }
}

/// One changed line: a row in unified, one cell of a pair in split. The cell
/// keeps its own numbers, checkbox and drag anchor, so a press stages the leg
/// it landed on.
#[derive(Clone, Debug, PartialEq)]
struct Changed {
    text: String,
    hunk: usize,
    ord: usize,
    old_no: usize,
    new_no: usize,
    staged: Option<bool>,
    add: bool,
}

/// One painted row of the staging fallback, split: a changed pair is one row
/// with two cells, so this list has its own length and its own hunk indices.
#[derive(Clone, Debug, PartialEq)]
enum SplitRow {
    /// A row across the pane: file meta, a hunk header, a gap bar.
    Whole(RowData),
    /// A line both columns show: unchanged context, or a line a reveal
    /// opened.
    Both(RowData),
    /// The two legs of one changed pair, either of which may be absent.
    Pair {
        del: Option<Changed>,
        add: Option<Changed>,
    },
}

/// One settled comparison as the rows and toolbar read it.
#[derive(Clone)]
struct DiffWindow(Arc<DiffData>);

struct DiffData {
    key: String,
    subject: String,
    target: DiffTarget,
    change: Option<ChangeRef>,
    pane_kind: PaneKind,
    files: Vec<FileMeta>,
    patch_text: String,
    rows: Vec<RowData>,
    split_rows: Vec<SplitRow>,
    /// The widest painted code line, in columns: one count unified, the old
    /// and new columns split.
    cols: usize,
    split_cols: [usize; 2],
    hunk_rows: Vec<usize>,
    split_hunk_rows: Vec<usize>,
    hunk_count: usize,
    stats: (usize, usize),
    waiting: bool,
    empty: bool,
    failure: Option<String>,
    staged_live: bool,
    conflicted: bool,
}

impl PartialEq for DiffWindow {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl std::ops::Deref for DiffWindow {
    type Target = DiffData;

    fn deref(&self) -> &DiffData {
        &self.0
    }
}

impl DiffData {
    /// The two layouts are the two row lists this window carries. An image or
    /// binary pane has no lines to lay out twice, so the toolbar's switch is
    /// offered only to a text comparison.
    fn splits(&self) -> bool {
        self.pane_kind == PaneKind::Text
    }
}

/// The line the user last pressed, keyed by comparison: hunk and ordinal in
/// the appliable patch, plus the displayed number for the caret.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LineSel {
    pub hunk: usize,
    pub ord: usize,
    pub line: usize,
    pub add: bool,
}

fn short_sha(id: &str) -> String {
    id.chars().take(7).collect()
}

fn subject_of(target: &DiffTarget) -> String {
    match &target.path {
        Some(path) => format!(
            "{} @ {}",
            path.display(),
            short_sha(target.right.as_deref().unwrap_or_default())
        ),
        None => match (target.left.as_deref(), target.right.as_deref()) {
            (Some(left), Some(right)) => {
                format!("{}..{}", short_sha(left), short_sha(right))
            }
            (_, Some(right)) => short_sha(right),
            _ => "Working tree".to_owned(),
        },
    }
}

fn plan(state: &mut AppState, target: &DiffTarget, change: Option<ChangeRef>) -> DiffData {
    let key = target.key();
    if target.stages()
        && let Some(change) = change.as_ref()
    {
        state.ensure_hunk_stats(&change.root);
    }
    let verdict = state.read(target.clone());
    let mut data = DiffData {
        key,
        subject: subject_of(target),
        target: target.clone(),
        change: change.clone(),
        pane_kind: PaneKind::Text,
        files: Vec::new(),
        patch_text: String::new(),
        rows: Vec::new(),
        split_rows: Vec::new(),
        cols: 0,
        split_cols: [0; 2],
        hunk_rows: Vec::new(),
        split_hunk_rows: Vec::new(),
        hunk_count: 0,
        stats: (0, 0),
        waiting: false,
        empty: false,
        failure: None,
        staged_live: target.stages(),
        conflicted: change.as_ref().is_some_and(|change| {
            granular::preview_status(state, Some(change)) == ChangeStatus::Conflicted
        }),
    };
    match verdict {
        Read::Waiting => data.waiting = true,
        Read::Empty => data.empty = true,
        Read::Failed(message) => data.failure = Some(message),
        Read::Fresh(value) => {
            data.pane_kind = pane_kind(&value.model.files);
            data.files = value.model.files.clone();
            data.hunk_count = value.model.hunk_count();
            data.stats = line_counts(&value.model);
            data.empty = value.model.display.is_empty();
            data.patch_text = value.patch.to_string();
            if data.pane_kind == PaneKind::Text {
                let rows = rows_for(state, &value, &data.key, change.as_ref());
                data.split_hunk_rows = rows
                    .split
                    .iter()
                    .enumerate()
                    .filter_map(|(at, row)| {
                        matches!(row, SplitRow::Whole(RowData::Hunk { .. })).then_some(at)
                    })
                    .collect();
                data.hunk_rows = rows
                    .unified
                    .iter()
                    .enumerate()
                    .filter_map(|(at, row)| matches!(row, RowData::Hunk { .. }).then_some(at))
                    .collect();
                data.cols = rows.cols;
                data.split_cols = rows.split_cols;
                data.rows = rows.unified;
                data.split_rows = rows.split;
            }
        }
    }
    data
}

/// The rows one settled comparison paints, flattened once per layout: a
/// changed pair is two rows in unified and one row with two cells in split,
/// so the two lists have different lengths and different hunk indices.
struct PlanRows {
    unified: Vec<RowData>,
    split: Vec<SplitRow>,
    cols: usize,
    split_cols: [usize; 2],
}

fn rows_for(
    state: &AppState,
    value: &DiffValue,
    key: &str,
    change: Option<&ChangeRef>,
) -> PlanRows {
    let model = &value.model;
    let oracle = change.and_then(|change| {
        let root = state.multi.by_id(&change.root)?;
        let entry = root.resolve_change(&change.path)?;
        let stats = state.caches.hunk_stats(&root.id)?;
        Some((entry.path.as_path(), stats.line_sets.as_slice()))
    });
    let sets = oracle;
    let conflicted = change.is_some_and(|change| {
        granular::preview_status(state, Some(change)) == ChangeStatus::Conflicted
    });
    let gaps = model.gaps();
    let gap_before: HashMap<usize, u32> = gaps
        .gaps
        .iter()
        .enumerate()
        .filter_map(|(at, gap)| gap.below.map(|hunk| (hunk, at as u32)))
        .collect();
    let mut rows = PlanRows {
        unified: Vec::new(),
        split: Vec::new(),
        cols: 0,
        split_cols: [0; 2],
    };
    for disp in &model.display {
        match disp {
            DisplayRow::Full(row) => match row.kind {
                RowKind::Hunk => {
                    if let Some(gap) = gap_before.get(&row.hunk) {
                        push_gap(&mut rows, state, value, key, *gap);
                    }
                    let hunk = RowData::Hunk {
                        text: row.text.clone(),
                        hunk: row.hunk,
                    };
                    rows.split.push(SplitRow::Whole(hunk.clone()));
                    rows.unified.push(hunk);
                }
                RowKind::Context => {
                    let context = RowData::Context {
                        text: row.text.clone(),
                        hunk: row.hunk,
                        old_no: row.old_no,
                        number: row.new_no,
                    };
                    rows.split.push(SplitRow::Both(context.clone()));
                    rows.unified.push(context);
                }
                RowKind::Meta | RowKind::RenameHeader => {
                    let meta = RowData::Meta {
                        text: row.text.clone(),
                    };
                    rows.split.push(SplitRow::Whole(meta.clone()));
                    rows.unified.push(meta);
                }
                RowKind::Del | RowKind::Add => {
                    let changed = changed_of(row, sets, conflicted);
                    rows.split.push(SplitRow::Pair {
                        del: (!changed.add).then(|| changed.clone()),
                        add: changed.add.then(|| changed.clone()),
                    });
                    rows.unified.push(RowData::Changed(changed));
                }
            },
            DisplayRow::Pair(del, add) => {
                let del = del.as_ref().map(|row| changed_of(row, sets, conflicted));
                let add = add.as_ref().map(|row| changed_of(row, sets, conflicted));
                for leg in [del.as_ref(), add.as_ref()].into_iter().flatten() {
                    rows.unified.push(RowData::Changed(leg.clone()));
                }
                rows.split.push(SplitRow::Pair { del, add });
            }
        }
    }
    for (at, gap) in gaps.gaps.iter().enumerate() {
        if gap.below.is_none() {
            push_gap(&mut rows, state, value, key, at as u32);
        }
    }
    for row in &rows.unified {
        if let Some(width) = row.code_cols() {
            rows.cols = rows.cols.max(width);
        }
    }
    for row in &rows.split {
        match row {
            SplitRow::Both(row) => {
                if let Some(width) = row.code_cols() {
                    rows.split_cols[0] = rows.split_cols[0].max(width);
                    rows.split_cols[1] = rows.split_cols[1].max(width);
                }
            }
            SplitRow::Pair { del, add } => {
                if let Some(del) = del {
                    rows.split_cols[0] = rows.split_cols[0].max(line_cols(&del.text));
                }
                if let Some(add) = add {
                    rows.split_cols[1] = rows.split_cols[1].max(line_cols(&add.text));
                }
            }
            SplitRow::Whole(_) => {}
        }
    }
    rows
}

/// A line's width in columns: a tab asks for four, a control character for
/// none.
fn line_cols(text: &str) -> usize {
    text.chars()
        .map(|ch| {
            if ch == '\t' {
                4
            } else {
                UnicodeWidthChar::width(ch).unwrap_or(0)
            }
        })
        .sum()
}

fn changed_of(
    row: &turbogit_app::diff_model::Row,
    sets: Option<(&std::path::Path, &[FileLineSets])>,
    conflicted: bool,
) -> Changed {
    let staged = if conflicted {
        None
    } else {
        sets.and_then(|(path, sets)| {
            staged_lines::line_is_staged(sets, path, row.kind, row.old_no, row.new_no)
        })
    };
    Changed {
        text: row.text.clone(),
        hunk: row.hunk,
        ord: row.line_ord,
        old_no: row.old_no,
        new_no: row.new_no,
        staged,
        add: row.kind == RowKind::Add,
    }
}

fn push_gap(rows: &mut PlanRows, state: &AppState, value: &DiffValue, key: &str, gap: u32) {
    let model = &value.model;
    let Some(info) = model.gaps().gap(gap) else {
        return;
    };
    let edges = state.ui.reveals.edges(key, gap as usize);
    let ask = state.ui.reveals.side(key, info.file);
    let total = match info.hidden {
        Hidden::Run(n) => Some(n),
        Hidden::ToEof => match &ask {
            Ask::Have(text) => Some(
                text.lines()
                    .saturating_add(1)
                    .saturating_sub(info.new_first),
            ),
            _ => None,
        },
    };
    let top = match total {
        Some(total) => edges[0].min(total),
        None => 0,
    };
    let hunk = info.below.or(info.above).unwrap_or_default();
    for off in 0..top {
        let number = info.new_first + off;
        let text = match &ask {
            Ask::Have(side) => side.line(number).unwrap_or_default().to_owned(),
            _ => String::new(),
        };
        let revealed = RowData::Revealed {
            gap,
            file: info.file,
            hunk,
            old_no: info.old_first as usize + off as usize,
            number: number as usize,
            text,
        };
        rows.split.push(SplitRow::Both(revealed.clone()));
        rows.unified.push(revealed);
    }
    let hidden_left = total.map(|total| total.saturating_sub(top));
    if hidden_left == Some(0) {
        return;
    }
    let label = match (hidden_left, &ask) {
        (Some(n), _) => counted(
            n as usize,
            "unchanged line hidden",
            "unchanged lines hidden",
        ),
        (None, Ask::Waiting) => "Reading the file…".to_owned(),
        (None, _) => "Unchanged lines hidden".to_owned(),
    };
    let bar = RowData::Gap {
        gap,
        file: info.file,
        hidden_left,
        label,
    };
    rows.split.push(SplitRow::Whole(bar.clone()));
    rows.unified.push(bar);
}

fn counted(n: usize, one: &str, many: &str) -> String {
    if n == 1 {
        format!("{n} {one}")
    } else {
        format!("{n} {many}")
    }
}

/// The diff route: the target the shell holds, or an empty state.
pub fn diff_screen(handle: AppHandle) -> impl IntoElement {
    let t = theme();
    let has_target = handle.peek(|s| s.ui.diff.is_some() || s.ui.preview_change.is_some());
    let body_handle = handle;
    view()
        .flex_1()
        .flex_col()
        .bg(t.background)
        .test_id(&test_ids::route("diff_view"))
        .child(if has_target {
            target_body(body_handle).into_element()
        } else {
            text("Open a diff to see its rows.")
                .text_size(px(data::TYPE_BODY))
                .text_color(t.muted_foreground)
                .p(px(data::PANEL_PADDING))
                .into_element()
        })
}

/// The shell's window target, asked as the read layer's comparison.
pub fn keyed_target(
    target: &turbogit_app::state::DiffTarget,
    policies: turbogit_domain::model::DiffPolicies,
) -> DiffTarget {
    DiffTarget::new(
        target.root.as_path().to_path_buf(),
        target.left.clone(),
        target.right.clone(),
        policies,
        target.path.clone(),
    )
}

fn target_body(handle: AppHandle) -> impl IntoElement {
    let (target, change) = handle.peek(|s| {
        if let Some(target) = s.ui.diff.clone() {
            let change = target
                .path
                .clone()
                .map(|path| ChangeRef::new(target.root.clone(), path));
            (Some(keyed_target(&target, s.ui.diff_policies)), change)
        } else if let Some(change) = s.ui.preview_change.clone() {
            (
                Some(DiffTarget::working_tree(
                    change.root.as_path().to_path_buf(),
                    s.ui.diff_policies,
                    Some(change.path.clone()),
                )),
                Some(change),
            )
        } else {
            (None, None)
        }
    });
    match target {
        Some(target) => render_target(handle, target, change).into_element(),
        None => view().into_element(),
    }
}

/// The Commit tab's preview column: the comparison the list's selection
/// names, re-read as the selection moves.
pub fn preview_pane(handle: AppHandle) -> impl IntoElement {
    let current = signal(handle.peek(preview_target));
    let tick = handle.clone();
    let tick_current = current;
    set_interval(Duration::from_millis(TICK_MS), move || {
        let next = tick.peek(preview_target);
        // Same rule as the comparison's own tick: a tick can outlive the
        // pane it was made for, and a disposed signal reads as gone.
        let Some(held) = tick_current.try_get() else {
            return;
        };
        if next != held {
            tick_current.try_set(next);
        }
    });
    let t = theme();
    let body_handle = handle;
    dynamic(move || match current.get() {
        Some((target, change)) => view()
            .flex_1()
            .flex_col()
            .test_id(&test_ids::route("diff_view"))
            .child(render_target(body_handle.clone(), target, change))
            .into_element(),
        None => view()
            .flex_1()
            .items_center()
            .justify_center()
            .test_id(&test_ids::diff("preview"))
            .child(
                view()
                    .flex_col()
                    .items_center()
                    .gap(px(data::SPACING_X))
                    .child(icon(Icon::File, data::ICON_XL, t.muted_foreground))
                    .child(
                        text("Select a changed file to preview its unified diff.")
                            .text_size(px(data::TYPE_BODY))
                            .text_color(t.muted_foreground),
                    ),
            )
            .into_element(),
    })
}

/// The comparison the preview column pins: the selected change against the
/// working tree.
fn preview_target(state: &AppState) -> Option<(DiffTarget, Option<ChangeRef>)> {
    let change = state.ui.preview_change.clone()?;
    Some((
        DiffTarget::working_tree(
            change.root.as_path().to_path_buf(),
            state.ui.diff_policies,
            Some(change.path.clone()),
        ),
        Some(change),
    ))
}

/// One comparison: the toolbar over `DiffView`, the staging fallback, or the
/// image and binary panes.
pub fn render_target(
    handle: AppHandle,
    target: DiffTarget,
    change: Option<ChangeRef>,
) -> impl IntoElement {
    let t = theme();
    let window = signal(DiffWindow(Arc::new({
        let probe_handle = handle.clone();
        probe_handle.update_with(|s| plan(s, &target, change.clone()))
    })));
    // Where each column is scrolled to, and the pane's width: view state that
    // outlives the body a rebuild replaces, since a row's viewport is read off
    // it before the list lays out again.
    let sideways = Sideways {
        left: signal(0.0f32),
        right: signal(0.0f32),
        width: signal(0.0f32),
    };
    let tick = handle.clone();
    let tick_target = target.clone();
    let tick_change = change.clone();
    let tick_window = window;
    let tick_sideways = sideways;
    set_interval(Duration::from_millis(TICK_MS), move || {
        let next = tick.update_with(|s| plan(s, &tick_target, tick_change.clone()));
        // The write above bumps the revision, and a binding it re-runs can
        // take this pane down while the tick still runs (the preview
        // rebuilding around a moved selection is the common one): the
        // window reads as gone then, and the tick stops instead of panicking.
        let Some(held) = tick_window.try_get() else {
            return;
        };
        // A stage refreshes every read, so the comparison the pane is painting
        // spends one tick `Waiting` on the answer git is running again. Swapping
        // in that window puts the placeholder over rows the pane already holds,
        // and the list comes back as a new one at its first row. A click deep in
        // a long file then jumps to the top.
        if next.waiting && next.key == held.key && !held.rows.is_empty() {
            return;
        }
        if next.key != held.key {
            tick_sideways.left.set(0.0);
            tick_sideways.right.set(0.0);
        }
        if next.key != held.key
            || next.rows != held.rows
            || next.split_rows != held.split_rows
            || next.stats != held.stats
            || next.waiting != held.waiting
            || next.empty != held.empty
            || next.failure != held.failure
            || next.conflicted != held.conflicted
        {
            tick_window.try_set(DiffWindow(Arc::new(next)));
        }
    });

    // The layout is the project's, not this pane's: a new comparison, another
    // file, or another commit opens in the layout the last one was left in.
    let split = signal(handle.peek(|s| s.ui.diff_side_by_side));
    let selection = signal(HashMap::<String, LineSel>::new());
    let range = signal(None::<(u32, u32)>);
    let focus = signal(HashMap::<String, usize>::new());
    let list = element_ref();
    let read_ref = component_ref::<nsh_base::DiffView>();

    let toolbar_handle = handle.clone();
    let toolbar_window = window;
    let toolbar_split = split;
    let toolbar_selection = selection;
    let toolbar_range = range;
    let toolbar_focus = focus;
    let toolbar_list = list;
    let toolbar_ref = read_ref;
    let toolbar = diff_toolbar(
        toolbar_handle,
        toolbar_window,
        toolbar_split,
        toolbar_selection,
        toolbar_range,
        toolbar_focus,
        toolbar_list,
        toolbar_ref,
    );

    let body_handle = handle.clone();
    let body_window = window;
    let body_split = split;
    let body_selection = selection;
    let body_range = range;
    let body_list = list;
    let body_ref = read_ref;
    let body_sideways = sideways;
    let body = dynamic(move || {
        let data = body_window.get();
        match data.pane_kind {
            PaneKind::Image | PaneKind::Binary => {
                return image_diff::diff_target_pane(
                    body_handle.clone(),
                    data.target.clone(),
                    data.pane_kind,
                )
                .into_element();
            }
            PaneKind::Text => {}
        }
        if let Some(message) = data.failure.clone() {
            return view()
                .flex_col()
                .p(px(data::TYPE_BODY))
                .child(
                    text(message)
                        .text_size(px(data::TYPE_BODY))
                        .text_color(t.muted_foreground),
                )
                .into_element();
        }
        if data.waiting {
            return text("Computing diff…")
                .text_size(px(data::TYPE_BODY))
                .text_color(t.muted_foreground)
                .p(px(data::PANEL_PADDING))
                .into_element();
        }
        if data.empty {
            return text("(no differences)")
                .text_size(px(data::TYPE_BODY))
                .text_color(t.muted_foreground)
                .p(px(data::PANEL_PADDING))
                .into_element();
        }
        if data.staged_live {
            staging_rows(
                body_handle.clone(),
                body_window,
                body_split,
                body_selection,
                body_list,
                body_sideways,
            )
            .into_element()
        } else {
            read_only_diff(
                body_handle.clone(),
                body_window,
                body_split,
                body_range,
                body_ref,
            )
            .into_element()
        }
    });

    view()
        .flex_1()
        .flex_col()
        .child(selection_line(window, selection, range, focus))
        .child(toolbar)
        .child(body)
}

/// The observable selection: the fallback's pressed line, or `DiffView`'s
/// reported range.
fn selection_line(
    window: Signal<DiffWindow>,
    selection: Signal<HashMap<String, LineSel>>,
    range: Signal<Option<(u32, u32)>>,
    focus: Signal<HashMap<String, usize>>,
) -> impl IntoElement {
    let t = theme();
    let selected = move || -> Option<String> {
        let data = window.get();
        if data.staged_live {
            selection
                .get()
                .get(&data.key)
                .map(|sel| format!("selection: line {} (hunk {})", sel.line, sel.hunk + 1))
        } else {
            range
                .get()
                .map(|(start, end)| format!("selection: {start}..{end}"))
        }
    };
    let focused = move || {
        let data = window.get();
        let hunk = focus.get().get(&data.key).copied().unwrap_or(0);
        format!("hunk {}/{}", hunk + 1, data.hunk_count.max(1))
    };
    view()
        .flex_row()
        .items_center()
        .gap(px(data::SPACING_X))
        .px(px(data::PANEL_PADDING))
        .py(px(data::SPACING_Y))
        .child(
            text(move || window.get().subject.clone())
                .text_size(px(data::TYPE_CONTROL))
                .text_color(t.muted_foreground)
                .flex_1(),
        )
        .child(
            text(focused)
                .text_size(px(data::TYPE_CONTROL))
                .text_color(t.muted_foreground)
                .test_id(&test_ids::diff("hunk-label")),
        )
        .child(dynamic(move || match selected() {
            Some(label) => text(label)
                .text_size(px(data::TYPE_CONTROL))
                .text_color(data::ACCENT_TEXT)
                .test_id(&test_ids::diff("selection"))
                .into_element(),
            None => view().into_element(),
        }))
}

#[allow(clippy::too_many_arguments)]
fn diff_toolbar(
    handle: AppHandle,
    window: Signal<DiffWindow>,
    split: Signal<bool>,
    selection: Signal<HashMap<String, LineSel>>,
    range: Signal<Option<(u32, u32)>>,
    focus: Signal<HashMap<String, usize>>,
    list: ElementRef,
    read_ref: ComponentRef<nsh_base::DiffView>,
) -> impl IntoElement {
    let persist = handle.clone();
    let _ = selection;
    let mode_split = split;
    let mode_handle = split;
    let prev_handle = handle.clone();
    let prev_window = window;
    let prev_split = split;
    let prev_focus = focus;
    let prev_list = list;
    let prev_ref = read_ref;
    let next_handle = handle.clone();
    let next_window = window;
    let next_split = split;
    let next_focus = focus;
    let next_list = list;
    let next_ref = read_ref;
    let _ = range;
    let whitespace_handle = handle.clone();
    let highlight_handle = handle.clone();
    let counts = move || {
        let data = window.get();
        (data.stats.0, data.stats.1)
    };
    // A `get` while this toolbar is built subscribes the pane around it, and
    // every answer then makes that pane again, so the state is read here as a
    // binding instead.
    let no_hunks = move || window.get().hunk_count == 0;
    view()
        .flex_row()
        .items_center()
        .gap(px(data::SPACING_X))
        .px(px(data::PANEL_PADDING))
        .py(px(data::SPACING_Y))
        .child(when(
            move || window.get().splits(),
            move || {
                let persist = persist.clone();
                segmented(
                    "Side-by-Side",
                    "Unified",
                    mode_split,
                    move || {
                        let next = !mode_handle.get();
                        mode_handle.set(next);
                        persist.update(move |s| {
                            s.ui.diff_side_by_side = next;
                            s.save_durable_ui();
                        });
                    },
                    test_ids::diff("mode"),
                )
            },
        ))
        .child(diff_options(whitespace_handle, highlight_handle))
        .child(view().flex_1())
        .child(
            text(move || format!("+{}", counts().0))
                .text_size(px(data::TYPE_CONTROL))
                .text_color(data::DIFF_ADD_ACCENT),
        )
        .child(
            text(move || format!("−{}", counts().1))
                .text_size(px(data::TYPE_CONTROL))
                .text_color(data::DIFF_DEL_ACCENT),
        )
        .child(icon_button(
            IconButtonProps::new("‹", "Previous hunk")
                .disabled_if(no_hunks)
                .test_id(&test_ids::diff("prev"))
                .on_press(move || {
                    step_hunk(
                        &prev_handle,
                        &prev_window,
                        prev_split,
                        prev_focus,
                        &prev_list,
                        prev_ref,
                        -1,
                    )
                }),
        ))
        .child(icon_button(
            IconButtonProps::new("›", "Next hunk")
                .disabled_if(no_hunks)
                .test_id(&test_ids::diff("next"))
                .on_press(move || {
                    step_hunk(
                        &next_handle,
                        &next_window,
                        next_split,
                        next_focus,
                        &next_list,
                        next_ref,
                        1,
                    )
                }),
        ))
        .test_id(&test_ids::diff("toolbar"))
}

/// The mode switch: two press targets inside one band, the selected one
/// wearing the accent.
fn segmented(
    left_label: &'static str,
    right_label: &'static str,
    value: Signal<bool>,
    toggle: impl Fn() + 'static,
    test_id: String,
) -> impl IntoElement {
    let t = theme();
    let accent = t.accent;
    let accent_ink = t.accent_foreground;
    let ink = t.foreground;
    let muted = t.muted;
    let toggle = Arc::new(toggle);
    let left_toggle = toggle.clone();
    let right_toggle = toggle;
    let band = |label: &'static str, index: bool, run: Arc<dyn Fn()>| {
        view()
            .role(AccessibilityRole::Button)
            .label(label)
            .px(px(data::DENSITY_COMPACT_BUTTON_PAD_X))
            .py(px(data::DENSITY_COMPACT_BUTTON_PAD_Y))
            .rounded(px(data::CONTROL_RADIUS))
            .bg(move || {
                if value.get() == index {
                    accent
                } else {
                    AdaptiveColor::TRANSPARENT
                }
            })
            .text_size(px(data::TYPE_CONTROL))
            .on_press(move || run())
            .child(
                text(label)
                    .text_size(px(data::TYPE_CONTROL))
                    .text_color(move || {
                        if value.get() == index {
                            accent_ink
                        } else {
                            ink
                        }
                    }),
            )
    };
    view()
        .flex_row()
        .items_center()
        .gap(px(1.0))
        .rounded(px(data::CONTROL_RADIUS))
        .bg(muted)
        .test_id(&test_id)
        .child(band(left_label, true, Arc::new(move || left_toggle())))
        .child(band(right_label, false, Arc::new(move || right_toggle())))
}

fn diff_options(whitespace_handle: AppHandle, highlight_handle: AppHandle) -> impl IntoElement {
    let t = theme();
    let whitespace_value = signal(whitespace_handle.peek(|s| s.ui.diff_policies.whitespace));
    let highlight_value = signal(highlight_handle.peek(|s| s.ui.diff_policies.highlighting));
    let ws = whitespace_handle;
    let hl = highlight_handle;
    let mut props = PopoverProps::new(button(
        ButtonProps::new("Diff options")
            .variant(ButtonVariant::Secondary)
            .size(crate::ui::ControlSize::Compact)
            .test_id(&test_ids::diff("options")),
    ))
    .width(280.0)
    .test_id(&test_ids::diff("options-popover"));
    props = props.child(
        text("Ignore Differences")
            .text_size(px(data::TYPE_SECTION))
            .text_color(t.muted_foreground),
    );
    for value in DiffWhitespace::ALL {
        let ws = ws.clone();
        props = props.child(option_row(
            value.label(),
            whitespace_value,
            value,
            move || {
                ws.update(move |s| {
                    s.ui.diff_policies.whitespace = value;
                    s.save_durable_ui();
                });
                whitespace_value.set(value);
            },
            &test_ids::diff(format!("whitespace:{}", value.label())),
        ));
    }
    props = props.child(
        text("Highlighting Differences")
            .text_size(px(data::TYPE_SECTION))
            .text_color(t.muted_foreground),
    );
    for value in DiffHighlighting::ALL {
        let hl = hl.clone();
        props = props.child(option_row(
            value.label(),
            highlight_value,
            value,
            move || {
                hl.update(move |s| {
                    s.ui.diff_policies.highlighting = value;
                    s.save_durable_ui();
                });
                highlight_value.set(value);
            },
            &test_ids::diff(format!("highlighting:{}", value.label())),
        ));
    }
    popover(props)
}

/// One policy the popover offers. The chosen value is read live, so the fill
/// and the mark follow a press instead of the menu reopening. Both inks are
/// theme roles: a text with no color of its own paints in the renderer's
/// default, not in the surface's ink.
fn option_row<T: PartialEq + Copy + 'static>(
    label: &'static str,
    chosen: Signal<T>,
    value: T,
    on_press: impl Fn() + 'static,
    test_id: &str,
) -> AnyElement {
    let t = theme();
    let fill = t.accent;
    let selected_ink = t.accent_foreground;
    let ink = t.popover_foreground;
    let is_chosen = move || chosen.get() == value;
    view()
        .role(AccessibilityRole::Button)
        .label(label)
        .px(px(data::DENSITY_DENSE_BUTTON_PAD_X))
        .py(px(data::DENSITY_DENSE_BUTTON_PAD_Y))
        .rounded(px(data::CONTROL_RADIUS))
        .bg(move || {
            if is_chosen() {
                fill
            } else {
                AdaptiveColor::TRANSPARENT
            }
        })
        .on_press(on_press)
        .test_id(test_id)
        .child(
            text(move || {
                if is_chosen() {
                    format!("✓ {label}")
                } else {
                    label.to_owned()
                }
            })
            .text_size(px(data::TYPE_CONTROL))
            .text_color(move || if is_chosen() { selected_ink } else { ink }),
        )
        .into_element()
}

/// Moves the hunk focus one step, the fallback scrolling its list and
/// `DiffView` scrolling itself.
fn step_hunk(
    handle: &AppHandle,
    window: &Signal<DiffWindow>,
    split: Signal<bool>,
    focus: Signal<HashMap<String, usize>>,
    list: &ElementRef,
    read_ref: ComponentRef<nsh_base::DiffView>,
    delta: isize,
) {
    let data = window.get();
    if data.hunk_count == 0 {
        return;
    }
    if data.staged_live {
        let key = data.key.clone();
        let current = focus.get().get(&key).copied().unwrap_or(0);
        let next = (current as isize + delta).clamp(0, data.hunk_count as isize - 1) as usize;
        focus.update(|map| {
            map.insert(key, next);
        });
        let rows = if split.get() {
            &data.split_hunk_rows
        } else {
            &data.hunk_rows
        };
        if let Some(row) = rows.get(next) {
            list.scroll_to_index(*row as u32, percentage(0.5), px(0.0), false);
        }
        let _ = handle;
    } else if let Some(api) = read_ref.api::<DiffViewApi>() {
        let key = data.key.clone();
        let current = focus.get().get(&key).copied().unwrap_or(0);
        let next = (current as isize + delta).clamp(0, data.hunk_count as isize - 1) as usize;
        focus.update(|map| {
            map.insert(key, next);
        });
        if delta > 0 {
            api.next_hunk();
        } else {
            api.previous_hunk();
        }
    }
}

/// The read-only body: `DiffView` over the patch.
fn read_only_diff(
    _handle: AppHandle,
    window: Signal<DiffWindow>,
    split: Signal<bool>,
    range: Signal<Option<(u32, u32)>>,
    read_ref: ComponentRef<nsh_base::DiffView>,
) -> impl IntoElement {
    let patch_window = window;
    let select_range = range;
    view().flex_1().test_id(&test_ids::diff("viewer")).child(
        diff_view()
            .patch(move || SharedString::from(patch_window.get().patch_text.clone()))
            .layout(move || {
                if split.get() {
                    DiffLayout::Split
                } else {
                    DiffLayout::Unified
                }
            })
            .on_line_selection_change(move |selected: &Option<nsh_base::DiffLineRange>| {
                select_range.set(selected.map(|r| (r.start + 1, r.end + 1)));
            })
            .component_ref(&read_ref)
            .flex_1(),
    )
}

/// The staging fallback: the virtual list of rows, each changed row carrying
/// its checkbox, the hunk verbs, the reveal bar, and the caret. The list is
/// the one the chosen layout flattened, so its length and its hunk indices
/// change with the mode.
fn staging_rows(
    handle: AppHandle,
    window: Signal<DiffWindow>,
    split: Signal<bool>,
    selection: Signal<HashMap<String, LineSel>>,
    list: ElementRef,
    sideways: Sideways,
) -> impl IntoElement {
    let count_window = window;
    let count_split = split;
    let count = move || {
        let data = count_window.get();
        if count_split.get() {
            data.split_rows.len()
        } else {
            data.rows.len()
        }
    };
    let (cols, split_cols) = window.with(|data| (data.cols, data.split_cols));
    // The body's width decides how much text each column shows: one viewport
    // unified, half the pane per side in split.
    let width = sideways.width;
    let unified_viewport = computed(move || (width.get() - TEXT_X).max(0.0));
    let side_viewport = computed(move || ((width.get() - CELL_GAP) / 2.0 - TEXT_X).max(0.0));
    let columns = Columns {
        unified: AxisScroll::new(sideways.left, unified_viewport, cols as f32 * CHAR_WIDTH),
        old: AxisScroll::new(
            sideways.left,
            side_viewport,
            split_cols[0] as f32 * CHAR_WIDTH,
        ),
        new: AxisScroll::new(
            sideways.right,
            side_viewport,
            split_cols[1] as f32 * CHAR_WIDTH,
        ),
    };
    let row_handle = handle.clone();
    let row_window = window;
    let row_split = split;
    let row_selection = selection;
    // The rows rebuild from the window signal whenever it changes: the
    // keyed reconciliation duplicates the cell before a mid-list insertion
    // (a revealed gap), and a stale cell keeps a hunk's disabled gutter
    // live. The list still mounts only the rows in view.
    let rows = virtual_list(count, move |at: Position| {
        staging_row(
            row_handle.clone(),
            row_window,
            row_split,
            row_selection,
            at,
            columns,
        )
    })
    .element_ref(&list)
    .estimated_item_size(px(ROW_HEIGHT))
    .flex_1()
    .test_id(&test_ids::diff("list"));
    let bar_split = split;
    view()
        .flex_1()
        .flex_col()
        .on_layout(move |frame: &Bounds<Points>| sideways.width.set(frame.size.width.0))
        .child(rows)
        .child(dynamic(move || {
            hscroll_row(columns, bar_split).into_element()
        }))
}

/// What one staging pane remembers sideways: each column's offset, and the
/// width the columns are measured against. It lives beside the layout and
/// selection signals, so a rebuild of the rows keeps the reader's place.
#[derive(Clone, Copy)]
struct Sideways {
    left: Signal<f32>,
    right: Signal<f32>,
    width: Signal<f32>,
}

/// The three columns a staging comparison paints, each with its own
/// sideways position: the unified pane, and the split pair. Unified reads
/// the left offset, so switching layouts keeps the reader's place.
#[derive(Clone, Copy)]
struct Columns {
    unified: AxisScroll,
    old: AxisScroll,
    new: AxisScroll,
}

/// The bars under the rows: one bar per column, each only while its own
/// widest line overflows, side by side on the split columns' edges.
fn hscroll_row(columns: Columns, split: Signal<bool>) -> AnyElement {
    let Columns { unified, old, new } = columns;
    if split.get() {
        if !old.overflows() && !new.overflows() {
            return view().into_element();
        }
        return view()
            .flex_row()
            .gap(px(CELL_GAP))
            .h(px(HBAR_HEIGHT))
            .child(if old.overflows() {
                hbar(old, &test_ids::diff("hscroll:old")).into_element()
            } else {
                view().flex_1().into_element()
            })
            .child(if new.overflows() {
                hbar(new, &test_ids::diff("hscroll:new")).into_element()
            } else {
                view().flex_1().into_element()
            })
            .into_element();
    }
    if unified.overflows() {
        hbar(unified, &test_ids::diff("hscroll")).into_element()
    } else {
        view().into_element()
    }
}

fn staging_row(
    handle: AppHandle,
    window: Signal<DiffWindow>,
    split: Signal<bool>,
    selection: Signal<HashMap<String, LineSel>>,
    at: Position,
    columns: Columns,
) -> AnyElement {
    // A cell reused at the same index rebinds to the comparison it now
    // holds (a hunk's staged-ness, a conflict's gates), not the frame it
    // first mounted with.
    dynamic(move || staging_row_at(handle.clone(), window, split, selection, at, columns))
        .into_element()
}

fn staging_row_at(
    handle: AppHandle,
    window: Signal<DiffWindow>,
    split: Signal<bool>,
    selection: Signal<HashMap<String, LineSel>>,
    at: Position,
    columns: Columns,
) -> AnyElement {
    if split.get() {
        let row = window.with(|data| data.split_rows.get(at.index()).cloned());
        let Some(row) = row else {
            return view().into_element();
        };
        return split_row(handle, window, selection, row, columns);
    }
    let row = window.with(|data| data.rows.get(at.index()).cloned());
    let Some(row) = row else {
        return view().into_element();
    };
    let key = window.with(|data| data.key.clone());
    let change = window.with(|data| data.change.clone());
    let conflicted = window.with(|data| data.conflicted);
    match row {
        RowData::Meta { text: label } => meta_row(&label),
        RowData::Hunk { text: label, hunk } => hunk_row(handle, change, conflicted, &label, hunk),
        RowData::Gap {
            gap,
            file,
            hidden_left,
            label: caption,
        } => gap_bar(handle, window, gap, file, hidden_left, caption),
        RowData::Context {
            text: label,
            hunk,
            old_no: _,
            number,
        } => line_cell(
            selection,
            &key,
            hunk,
            number,
            &label,
            test_ids::diff(format!("context:{number}")),
            columns.unified,
        )
        .into_element(),
        RowData::Revealed {
            text: label,
            hunk,
            old_no: _,
            number,
            ..
        } => line_cell(
            selection,
            &key,
            hunk,
            number,
            &label,
            test_ids::diff(format!("revealed:{number}")),
            columns.unified,
        )
        .into_element(),
        RowData::Changed(changed) => changed_row(
            handle,
            selection,
            &key,
            change,
            conflicted,
            changed,
            columns.unified,
        ),
    }
}

/// The split body: one row per `SplitRow`. A pair paints one cell per column,
/// each with its own gutter, checkbox and drag anchor; a line both columns
/// show paints twice; a meta, hunk or gap row spans the pane.
fn split_row(
    handle: AppHandle,
    window: Signal<DiffWindow>,
    selection: Signal<HashMap<String, LineSel>>,
    row: SplitRow,
    columns: Columns,
) -> AnyElement {
    let key = window.with(|data| data.key.clone());
    let change = window.with(|data| data.change.clone());
    let conflicted = window.with(|data| data.conflicted);
    match row {
        SplitRow::Whole(row) => match row {
            RowData::Meta { text: label } => meta_row(&label),
            RowData::Hunk { text: label, hunk } => {
                hunk_row(handle, change, conflicted, &label, hunk)
            }
            RowData::Gap {
                gap,
                file,
                hidden_left,
                label: caption,
            } => gap_bar(handle, window, gap, file, hidden_left, caption),
            _ => view().into_element(),
        },
        SplitRow::Both(row) => match row {
            RowData::Context {
                text: label,
                hunk,
                old_no,
                number,
            } => two_cells(
                line_cell(
                    selection,
                    &key,
                    hunk,
                    old_no,
                    &label,
                    test_ids::diff(format!("context-old:{old_no}")),
                    columns.old,
                )
                .into_element(),
                line_cell(
                    selection,
                    &key,
                    hunk,
                    number,
                    &label,
                    test_ids::diff(format!("context-new:{number}")),
                    columns.new,
                )
                .into_element(),
            ),
            RowData::Revealed {
                text: label,
                hunk,
                old_no,
                number,
                ..
            } => two_cells(
                line_cell(
                    selection,
                    &key,
                    hunk,
                    old_no,
                    &label,
                    test_ids::diff(format!("revealed-old:{old_no}")),
                    columns.old,
                )
                .into_element(),
                line_cell(
                    selection,
                    &key,
                    hunk,
                    number,
                    &label,
                    test_ids::diff(format!("revealed-new:{number}")),
                    columns.new,
                )
                .into_element(),
            ),
            _ => view().into_element(),
        },
        SplitRow::Pair { del, add } => {
            let left = match del {
                Some(changed) => changed_row(
                    handle.clone(),
                    selection,
                    &key,
                    change.clone(),
                    conflicted,
                    changed,
                    columns.old,
                ),
                None => pad(data::DIFF_DEL_BG),
            };
            let right = match add {
                Some(changed) => changed_row(
                    handle,
                    selection,
                    &key,
                    change,
                    conflicted,
                    changed,
                    columns.new,
                ),
                None => pad(data::DIFF_ADD_BG),
            };
            two_cells(left, right)
        }
    }
}

/// Two cells of one split row, each half the pane and each starting its own
/// gutter, so a press maps to a character through that cell's own origin.
fn two_cells(left: AnyElement, right: AnyElement) -> AnyElement {
    view()
        .flex_row()
        .items_center()
        .h(px(ROW_HEIGHT))
        .gap(px(CELL_GAP))
        .child(view().flex_1().child(left))
        .child(view().flex_1().child(right))
        .into_element()
}

/// The cell an absent leg leaves behind: the band its side would paint.
fn pad(band: AdaptiveColor) -> AnyElement {
    view().h(px(ROW_HEIGHT)).bg(band).into_element()
}

fn meta_row(label: &str) -> AnyElement {
    let t = theme();
    row_text(label, t.muted_foreground, data::TYPE_CONTROL).into_element()
}

fn hunk_row(
    handle: AppHandle,
    change: Option<ChangeRef>,
    conflicted: bool,
    label: &str,
    hunk: usize,
) -> AnyElement {
    let t = theme();
    let text_row = row_text(label, t.muted_foreground, data::TYPE_CONTROL);
    let stage_handle = handle.clone();
    let stage_change = change.clone();
    let unstage_handle = handle;
    let unstage_change = change.clone();
    view()
        .flex_row()
        .items_center()
        .h(px(ROW_HEIGHT))
        .child(text_row)
        .child(view().flex_1())
        .child(button(
            ButtonProps::new("Stage hunk")
                .variant(ButtonVariant::Ghost)
                .size(crate::ui::ControlSize::Compact)
                .disabled(conflicted || change.is_none())
                .test_id(&test_ids::diff(format!("stage-hunk:{hunk}")))
                .on_press(move || {
                    let Some(change) = stage_change.clone() else {
                        return;
                    };
                    stage_handle.update(move |s| {
                        granular::dispatch(s, change, HunkTarget::Whole(hunk, Direction::Stage));
                    });
                }),
        ))
        .child(button(
            ButtonProps::new("Unstage hunk")
                .variant(ButtonVariant::Ghost)
                .size(crate::ui::ControlSize::Compact)
                .disabled(conflicted || change.is_none())
                .test_id(&test_ids::diff(format!("unstage-hunk:{hunk}")))
                .on_press(move || {
                    let Some(change) = unstage_change.clone() else {
                        return;
                    };
                    unstage_handle.update(move |s| {
                        granular::dispatch(s, change, HunkTarget::Whole(hunk, Direction::Unstage));
                    });
                }),
        ))
        .into_element()
}

fn gap_bar(
    handle: AppHandle,
    window: Signal<DiffWindow>,
    gap: u32,
    file: usize,
    hidden_left: Option<u32>,
    caption: String,
) -> AnyElement {
    let t = theme();
    let tap_handle = handle;
    let tap_window = window;
    view()
        .flex_row()
        .items_center()
        .gap(px(data::SPACING_X))
        .h(px(ROW_HEIGHT))
        .px(px(8.0))
        .bg(t.muted)
        .test_id(&test_ids::diff(format!("gap:{gap}")))
        .role(AccessibilityRole::Button)
        .label(caption.clone())
        .on_press(move || {
            let data = tap_window.get();
            let target = data.target.clone();
            let key = data.key.clone();
            let hidden = hidden_left;
            tap_handle.update(move |s| {
                if !s.ui.reveals.tap(&key, gap as usize, Edge::Top, hidden) {
                    return;
                }
                if s.ui.reveals.admit(&key, file) {
                    s.read(ContextTarget::new(target.clone(), file));
                }
            });
        })
        .child(
            text(caption)
                .text_size(px(data::TYPE_CONTROL))
                .text_color(t.foreground),
        )
        .into_element()
}

/// One line both layouts show, whole in unified and as half a row in split:
/// the gutter of its own column, its number, and the text.
fn line_cell(
    selection: Signal<HashMap<String, LineSel>>,
    key: &str,
    hunk: usize,
    number: usize,
    label: &str,
    test_id: String,
    scroll: AxisScroll,
) -> impl IntoElement {
    let t = theme();
    let press_key = key.to_owned();
    view()
        .flex_row()
        .items_center()
        .h(px(ROW_HEIGHT))
        .test_id(&test_id)
        .on_press(move || {
            selection.update(|map| {
                map.insert(
                    press_key.clone(),
                    LineSel {
                        hunk,
                        ord: 0,
                        line: number,
                        add: false,
                    },
                );
            });
        })
        .child(gutter(None, number, t.muted_foreground, " "))
        .child(line_text(label.to_owned(), t.foreground, scroll))
}

/// A line of code in its column: the text is as wide as the column's widest
/// line and slides under the gutter, clipped to one line however long it is.
fn line_text(label: String, ink: AdaptiveColor, scroll: AxisScroll) -> impl IntoElement {
    view().flex_1().overflow_hidden().child(
        view()
            .flex_shrink_0()
            .w(px(scroll.content))
            .ml(move || px(-scroll.at()))
            .child(
                text(label)
                    .text_size(px(data::TYPE_BODY))
                    .text_color(ink)
                    .number_of_lines(1u32)
                    .text_overflow(EllipsizeMode::Clip),
            ),
    )
}

/// The gutter every staging row paints before its text: the checkbox slot,
/// the line number, and the sign. One function owns the geometry, so the
/// number column cannot drift by the width of a row's checkbox.
fn gutter(
    check: Option<AnyElement>,
    number: usize,
    ink: AdaptiveColor,
    sign: &'static str,
) -> impl IntoElement {
    view()
        .flex_row()
        .items_center()
        .gap(px(CELL_GAP))
        .pr(px(CELL_GAP))
        .child(
            view()
                .w(px(CHECK_CELL))
                .flex_row()
                .items_center()
                .child(check),
        )
        .child(
            view().w(px(NUMBER_CELL)).flex_row().justify_end().child(
                text(number.to_string())
                    .text_size(px(data::TYPE_CONTROL))
                    .text_color(ink),
            ),
        )
        .child(
            view()
                .w(px(SIGN_CELL))
                .flex_row()
                .items_center()
                .child(text(sign).text_size(px(data::TYPE_CONTROL)).text_color(ink)),
        )
}

fn row_text(label: &str, ink: AdaptiveColor, size: f32) -> impl IntoElement {
    text(label.to_owned())
        .flex_1()
        .text_size(px(size))
        .text_color(ink)
        .number_of_lines(1u32)
        .text_overflow(EllipsizeMode::Clip)
}

fn changed_row(
    handle: AppHandle,
    selection: Signal<HashMap<String, LineSel>>,
    key: &str,
    change: Option<ChangeRef>,
    conflicted: bool,
    changed: Changed,
    scroll: AxisScroll,
) -> AnyElement {
    let Changed {
        text: label,
        hunk,
        ord,
        old_no,
        new_no,
        staged,
        add,
    } = changed;
    let key = key.to_owned();
    let t = theme();
    let accent = t.accent;
    let number = if add { new_no } else { old_no };
    let label_len = label.chars().count();
    let staged_ink = match (add, staged) {
        (true, Some(false)) => data::DIFF_ADD_UNSTAGED_TEXT,
        (true, _) => data::DIFF_ADD_TEXT,
        (false, Some(false)) => data::DIFF_DEL_UNSTAGED_TEXT,
        (false, _) => data::DIFF_DEL_TEXT,
    };
    let band = match (add, staged) {
        (true, Some(false)) => data::DIFF_ADD_UNSTAGED_BG,
        (true, _) => data::DIFF_ADD_BG,
        (false, Some(false)) => data::DIFF_DEL_UNSTAGED_BG,
        (false, _) => data::DIFF_DEL_BG,
    };
    let bg_selection = selection;
    let bg_key = key.clone();
    let row_label = format!(
        "{label} ({})",
        match staged {
            Some(true) => "staged",
            Some(false) => "unstaged",
            None => "staged-ness unknown",
        }
    );
    let check_handle = handle.clone();
    let check_change = change.clone();
    let check: Option<AnyElement> = if add {
        let checked = match staged {
            Some(true) => CheckboxState::Checked,
            _ => CheckboxState::Unchecked,
        };
        Some(
            checkbox(
                CheckboxProps::new(move || checked)
                    .disabled(conflicted || change.is_none())
                    .accessibility_label(format!(
                        "{} {number}",
                        if checked == CheckboxState::Checked {
                            "Unstage"
                        } else {
                            "Stage"
                        }
                    ))
                    .test_id(&test_ids::diff(format!("check:{number}")))
                    .on_change(move |_| {
                        let Some(change) = check_change.clone() else {
                            return;
                        };
                        check_handle.update(move |s| {
                            granular::dispatch(
                                s,
                                change,
                                HunkTarget::Row(
                                    if add { RowKind::Add } else { RowKind::Del },
                                    old_no,
                                    new_no,
                                ),
                            );
                        });
                    }),
            )
            .into_element(),
        )
    } else {
        None
    };

    let press_handle = handle.clone();
    let press_change = change.clone();
    let press_key = key.clone();
    let press_sel = selection;
    let press_label = row_label.clone();

    let down_handle = handle.clone();
    let down_change = change.clone();
    let up_handle = handle.clone();
    let up_change = change.clone();

    let mut row = view()
        .flex_row()
        .items_center()
        .h(px(ROW_HEIGHT))
        .bg(move || {
            let caret = bg_selection
                .get()
                .get(&bg_key)
                .copied()
                .is_some_and(|sel| sel.line == number && sel.hunk == hunk && sel.add == add);
            if caret { accent } else { band }
        })
        .test_id(&test_ids::diff(format!(
            "{}:{}",
            if add { "add" } else { "del" },
            number
        )))
        .role(AccessibilityRole::Button)
        .label(press_label)
        .on_press(move |_: &PressEvent| {
            if add {
                press_handle.update(|s| {
                    let draft = s.ui.char_drag.take();
                    let plain_click = draft.is_none_or(|draft| {
                        let (start, end) = draft.range();
                        start >= end
                    });
                    if plain_click && let Some(change) = press_change.clone() {
                        granular::toggle_row(
                            s,
                            &Some(change),
                            &line_row(add, hunk, ord, old_no, new_no),
                        );
                    }
                });
            } else if let Some(change) = press_change.clone() {
                press_handle.update(move |s| {
                    granular::toggle_row(
                        s,
                        &Some(change.clone()),
                        &line_row(add, hunk, ord, old_no, new_no),
                    );
                });
            }
            let target = press_key.clone();
            press_sel.update(|map| {
                map.insert(
                    target,
                    LineSel {
                        hunk,
                        ord,
                        line: number,
                        add,
                    },
                );
            });
        })
        .child(gutter(
            check,
            number,
            staged_ink,
            if add { "+" } else { "−" },
        ))
        .child(line_text(label, staged_ink, scroll));
    if add {
        row = row
            .on_press_down(move |event: &PressEvent| {
                let Some(change) = down_change.clone() else {
                    return;
                };
                let anchor = char_at(event.position.x.0 + scroll.at()).min(label_len);
                down_handle.update(move |s| {
                    granular::begin_char_drag(s, &Some(change.clone()), hunk, ord, new_no, anchor);
                });
            })
            .on_press_up(move |event: &PressEvent| {
                let Some(change) = up_change.clone() else {
                    return;
                };
                let cursor = char_at(event.position.x.0 + scroll.at()).min(label_len);
                up_handle.update(move |s| {
                    granular::extend_char_drag(s, &Some(change.clone()), hunk, ord, cursor);
                    let dragged = s.ui.char_drag.as_ref().is_some_and(|draft| {
                        let (start, end) = draft.range();
                        start < end
                    });
                    if dragged {
                        granular::finish_char_drag(s, &Some(change.clone()), hunk, ord);
                    }
                });
            })
            .on_touch({
                let touch_handle = handle.clone();
                let touch_change = change.clone();
                move |event: &TouchEvent| {
                    let Some(change) = touch_change.clone() else {
                        return;
                    };
                    let Some(point) = event.points.iter().find(|point| point.changed) else {
                        return;
                    };
                    let x = point.location.x.0 + scroll.at();
                    let char = char_at(x).min(label_len);
                    touch_handle.update(move |s| match event.phase {
                        TouchPhase::Start => {
                            granular::begin_char_drag(
                                s,
                                &Some(change.clone()),
                                hunk,
                                ord,
                                new_no,
                                char,
                            );
                        }
                        TouchPhase::Move => {
                            granular::extend_char_drag(s, &Some(change.clone()), hunk, ord, char);
                        }
                        TouchPhase::End | TouchPhase::Cancel => {
                            granular::extend_char_drag(s, &Some(change.clone()), hunk, ord, char);
                            let dragged = s.ui.char_drag.as_ref().is_some_and(|draft| {
                                let (start, end) = draft.range();
                                start < end
                            });
                            if dragged {
                                granular::finish_char_drag(s, &Some(change.clone()), hunk, ord);
                            }
                        }
                    });
                }
            });
    }
    row.into_element()
}

fn line_row(
    add: bool,
    hunk: usize,
    ord: usize,
    old_no: usize,
    new_no: usize,
) -> turbogit_app::diff_model::Row {
    turbogit_app::diff_model::Row {
        kind: if add { RowKind::Add } else { RowKind::Del },
        text: String::new(),
        hunk,
        line_ord: ord,
        old_no,
        new_no,
        span: None,
        highlight: Default::default(),
    }
}

/// The character a press at `x` names, from the monospaced advance.
pub fn char_at(x: f32) -> usize {
    ((x - TEXT_X).max(0.0) / CHAR_WIDTH).round() as usize
}

/// The window `DiffView` opens in: the comparison the shell holds, closed by
/// the dialog's own Close verb.
pub fn diff_layer(handle: AppHandle) -> impl IntoElement {
    let show_handle = handle.clone();
    when(
        move || show_handle.read(|s| s.ui.diff.is_some()),
        move || {
            let close_handle = handle.clone();
            let body_handle = handle.clone();
            let cancel_handle = handle.clone();
            let subject = handle.peek(|s| {
                s.ui.diff
                    .as_ref()
                    .map(|target| subject_of(&keyed_target(target, s.ui.diff_policies)))
                    .unwrap_or_else(|| "Diff".to_owned())
            });
            dialog(
                DialogProps::new("diff", subject)
                    .on_cancel(move || cancel_handle.update(|s| s.ui.diff = None))
                    .with_action(DialogAction::new(
                        "Close",
                        ButtonVariant::Ghost,
                        move || close_handle.update(|s| s.ui.diff = None),
                    ))
                    .child(
                        view()
                            .w(px(920.0))
                            .h(px(560.0))
                            .flex_col()
                            .test_id(&test_ids::diff("window"))
                            .child(target_body(body_handle)),
                    ),
            )
        },
    )
}
