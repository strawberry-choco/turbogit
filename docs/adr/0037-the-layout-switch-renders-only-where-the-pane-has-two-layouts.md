# The diff toolbar offers the layout switch only where the pane has two layouts

The Changes preview paints the same toolbar as the Log's diff window, and that
toolbar opens with a Side-by-Side / Unified switch. In the preview the press did
nothing. Every node under the toolbar kept the same test id, x and y before and
after it, because the preview's body is the staging fallback: one column of rows
built from `RowData`, each row carrying its own checkbox gutter and the caret the
char-drag reads.

## Decision

The switch renders when, and only when, the body is nsh-base's `DiffView` over the
patch (`PaneKind::Text` and not `staged_live`, one predicate on `DiffData`). The
fallback has a single layout, and an image or binary pane has no lines to lay out
twice (ADR-0015), so neither is offered a control it cannot answer.

## Rejected

- **Leave it inert.** ADR-0012's amendment says the mockup-wins rule is not a
  licence to render dead buttons forever. The switch is not mockup chrome; it is
  a working control on one body and a no-op on another.
- **Paint the read-only split pane in place of the fallback.** The pane would
  silently stop accepting staging, which is the only reason the fallback exists.

## The gap this records

Split staging is not new to the product: the egui app had it, with a paint plan
holding one slot list per layout and `render_side_by_side` beside it (`crates/
turbogit-ui-egui/src/ui/diff/view.rs` at `982e68c^`). The nsh fallback did not
port it, and no nsh suite pressed the switch, so the port left the control in
place and empty.

Restoring it is a feature, not a wiring fix. The fallback would need a second row
list (a split row is one pair of cells, so its count and its hunk rows differ
from the unified list), a checkbox and a text origin per cell, and the char-drag
anchor measured from its own cell. Until that lands, the Log's diff window is the
surface that splits, and the Changes preview says nothing it cannot do.
