//! The scrollbar over nsh-base's scrollbar(): the app's bar a scroll view
//! follows. The thumb names the foreground token, half transparent. And the
//! thin bar a column of custom rows follows, which no scroll view owns.

use nsh_base::{ScrollbarMode, ScrollbarTarget, scrollbar as base_scrollbar, theme};
use nsh_core::geometry::Axis;
use nsh_core::prelude::*;
use nsh_core::{TouchEvent, TouchPhase};

const TRACK_HEIGHT: f32 = 10.0;
const THUMB_HEIGHT: f32 = 6.0;
const THUMB_RADIUS: f32 = 3.0;
/// A thumb shorter than this is a hairline on a long line: the bar keeps it
/// wide enough to take a press, at the price of a longer travel than the
/// content's share.
const MIN_THUMB: f32 = 24.0;

/// How tall [`hbar`] paints, so the row that holds it can leave room.
pub const HBAR_HEIGHT: f32 = TRACK_HEIGHT;

/// The props of [`scrollbar`].
pub struct ScrollbarProps {
    /// The scroll view or list it follows and moves: a Rust view's ref.
    pub target: ScrollbarTarget,
    /// Which axis the track runs along.
    pub axis: Axis,
    /// When it shows.
    pub mode: ScrollbarMode,
    /// What screen readers say of the bar.
    pub accessibility_label: Option<SharedString>,
}

impl ScrollbarProps {
    pub fn new(target: ScrollbarTarget) -> Self {
        ScrollbarProps {
            target,
            axis: Axis::Vertical,
            mode: ScrollbarMode::default(),
            accessibility_label: None,
        }
    }

    pub fn axis(mut self, axis: Axis) -> Self {
        self.axis = axis;
        self
    }

    pub fn mode(mut self, mode: ScrollbarMode) -> Self {
        self.mode = mode;
        self
    }

    pub fn accessibility_label(mut self, label: impl Into<SharedString>) -> Self {
        self.accessibility_label = Some(label.into());
        self
    }
}

/// A scrollbar: the thumb at the foreground's 30 percent, the radius the
/// pill rounds.
pub fn scrollbar(props: ScrollbarProps) -> impl IntoElement {
    let t = theme();
    let mut bar = base_scrollbar()
        .scroll(props.target)
        .axis(props.axis)
        .mode(props.mode)
        .thumb_class("rounded-full")
        .thumb_style(move |s| s.bg(t.foreground.opacity(0.3)));
    if let Some(label) = props.accessibility_label.clone() {
        bar = bar.accessibility_label(label);
    }
    bar
}

/// One column's sideways position over rows that are not in a scroll view:
/// the offset the rows paint at, the room they have, and the widest line
/// they hold. The clamp lives here so a row and the bar it follows cannot
/// disagree about where the column ends.
#[derive(Clone, Copy)]
pub struct AxisScroll {
    /// Where the column is scrolled to, in points.
    pub offset: Signal<f32>,
    /// How much of the column's text the pane shows, in points, derived
    /// from the pane's measured width.
    pub viewport: Memo<f32>,
    /// The widest line the column paints, in points.
    pub content: f32,
}

impl AxisScroll {
    pub fn new(offset: Signal<f32>, viewport: Memo<f32>, content: f32) -> Self {
        AxisScroll {
            offset,
            viewport,
            content,
        }
    }

    /// How far the column may still move: its content past its viewport.
    pub fn max(&self) -> f32 {
        (self.content - self.viewport.get()).max(0.0)
    }

    /// The offset the rows paint at, clamped to [`Self::max`].
    pub fn at(&self) -> f32 {
        self.offset.get().clamp(0.0, self.max())
    }

    /// Whether the column's widest line is wider than its viewport. An
    /// unmeasured column does not overflow: the first frame of a comparison
    /// paints no bar rather than one the layout takes back.
    pub fn overflows(&self) -> bool {
        self.viewport.get() > 0.0 && self.max() > 0.0
    }
}

/// Where a press grabbed the bar: the offset it was at, and the pointer's x
/// then, so a drag maps points to content.
#[derive(Clone, Copy, PartialEq)]
struct Grab {
    offset: f32,
    page_x: f32,
}

/// A horizontal bar for `scroll`, placed by the caller: the track takes a
/// press and a drag, and jumps the column when the press misses the thumb.
pub fn hbar(scroll: AxisScroll, test_id: &str) -> impl IntoElement {
    let t = theme();
    let track = signal(0.0f32);
    let grab = signal(None::<Grab>);
    let thumb_len = move || {
        let width = track.get();
        if scroll.content <= 0.0 {
            return 0.0;
        }
        let share = width * (scroll.viewport.get() / scroll.content).min(1.0);
        share.clamp(MIN_THUMB.min(width), width)
    };
    let travel = move || (track.get() - thumb_len()).max(0.0);
    let thumb_x = move || match scroll.max() {
        max if max > 0.0 => scroll.at() / max * travel(),
        _ => 0.0,
    };
    let thumb_id = thumb_test_id(test_id);
    view()
        .flex_1()
        .h(px(TRACK_HEIGHT))
        .flex_row()
        .items_center()
        .rounded(px(THUMB_RADIUS))
        .bg(t.muted.opacity(0.4))
        .overflow_hidden()
        .test_id(test_id)
        .on_layout(move |frame: &Bounds<Points>| track.set(frame.size.width.0))
        .on_press_down(move |event: &PressEvent| {
            let max = scroll.max();
            let travel = travel();
            if max <= 0.0 || travel <= 0.0 {
                return;
            }
            let x = event.position.x.0;
            let start = scroll.at() / max * travel;
            // A press on the thumb keeps its offset; anywhere else centres
            // the thumb on the pointer before the drag starts.
            let offset = if x >= start && x <= start + thumb_len() {
                scroll.at()
            } else {
                ((x - thumb_len() / 2.0) / travel * max).clamp(0.0, max)
            };
            scroll.offset.set(offset);
            grab.set(Some(Grab {
                offset,
                page_x: event.page_position.x.0,
            }));
        })
        .on_touch(move |event: &TouchEvent| {
            let Some(point) = event.points.iter().find(|point| point.changed) else {
                return;
            };
            match event.phase {
                TouchPhase::Move => {
                    let Some(grab) = grab.get() else {
                        return;
                    };
                    let max = scroll.max();
                    let travel = travel();
                    if travel <= 0.0 {
                        return;
                    }
                    let offset = (grab.offset + (point.page.x.0 - grab.page_x) * max / travel)
                        .clamp(0.0, max);
                    scroll.offset.set(offset);
                }
                TouchPhase::End | TouchPhase::Cancel => grab.set(None),
                TouchPhase::Start => {}
            }
        })
        .child(
            view()
                .flex_shrink_0()
                .h(px(THUMB_HEIGHT))
                .w(move || px(thumb_len()))
                .rounded(px(THUMB_RADIUS))
                .bg(t.foreground.opacity(0.3))
                .translate_x(move || DefiniteLength::from(px(thumb_x())))
                .test_id(&thumb_id),
        )
}

/// The thumb's id from the track's: `diff:hscroll:old` and its thumb,
/// `diff:hscroll:thumb:old`.
fn thumb_test_id(track: &str) -> String {
    if let Some(base) = track.strip_suffix(":old") {
        format!("{base}:thumb:old")
    } else if let Some(base) = track.strip_suffix(":new") {
        format!("{base}:thumb:new")
    } else {
        format!("{track}:thumb")
    }
}
