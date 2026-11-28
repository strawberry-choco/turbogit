# The diff toolbar offers the layout switch only where the pane has two layouts

The Changes preview paints the same toolbar as the Log's diff window, and that
toolbar opens with a Side-by-Side / Unified switch. In the preview the press did
nothing. Every node under the toolbar kept the same test id, x and y before and
after it, because the preview's body was the staging fallback: one column of
rows built from `RowData`, each row carrying its own checkbox gutter and the
caret the char-drag reads.

## Decision

The switch renders when the comparison has two layouts. A text comparison always
does now: the staging fallback builds both, and the switch picks one. An image or
binary pane has no lines to lay out twice (ADR-0015), so it is still offered no
switch.

## How the staging pane got its second layout

One builder, `rows_for`, walks the display model once and fills a `PlanRows`: the
unified list, one line per row, and the split list, where `DisplayRow::Pair`
becomes one row holding two `Changed` legs. A pair cell keeps its own gutter, its
own checkbox and its own text origin, so a press and a char drag map from the
cell the pointer is in. A leg that is absent paints the band its side would have.
The two lists differ in length and in hunk indices, so the virtual list's count
and `step_hunk` both read the layout.

The port follows the egui app's `PaintPlan` and `render_side_by_side`
(`crates/turbogit-ui-egui/src/ui/diff/view.rs` at `982e68c^`), which is what the
nsh fallback left behind.

## The choice belongs to the project

The layout is `ui.diff_side_by_side`, a durable key in the project's
`.turbogit/ui.ron` beside the diff policies, so it outlives the comparison it was
chosen in. Every comparison seeds its switch from that value and writes it back
on a press, which is what makes another file, another commit or a relaunch open
in the layout the project was left in. One project's choice does not reach
another project's diffs.

A pane-local signal would have reset on every selection, and a global key would
have moved the layout under every other project, so the state lives where the
rest of what a project remembers already lives.

## Rejected

- **Leave it inert.** ADR-0012's amendment says the mockup-wins rule is not a
  licence to render dead buttons forever.
- **Paint the read-only split pane in place of the fallback.** The pane would
  silently stop accepting staging, which is the only reason the fallback exists.

## History

The first fix for the reported defect hid the switch on the staging pane, because
the fallback had one layout. The rule was right and the body was short of it. The
body now answers the switch, so the same rule renders it everywhere a text
comparison paints.
