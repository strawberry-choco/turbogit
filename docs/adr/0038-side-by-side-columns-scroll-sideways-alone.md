# Side-by-side columns scroll sideways alone

A long line in the staging diff wrapped inside its row. The text grew taller than
`ROW_HEIGHT` and painted over the row below, so the list lost its rows' spacing
and the line under a long one could not be read. The split layout had the same
defect twice, once per column, and the two columns had no way to reach the tail
of a line that started off the pane.

## Decision

One row is one line of `ROW_HEIGHT`. A line wider than its column is cut at the
column edge, never wrapped, and each column scrolls sideways on its own: one bar
under the unified list scrolls every row's text together, two bars under the
split columns each move only their own cell. The gutter stays put in all three:
the checkbox, the number and the sign are outside the scrolling text.

A bar is painted only while its column's widest code line is wider than the
column, so a diff whose lines fit reserves no height and shows no thumb. Meta,
hunk and gap rows span the pane and never widen a column.

## How the offset reaches the rows

`AxisScroll` is the one place the clamp lives: `offset` is a signal, `viewport`
a memo derived from the pane's measured width, `content` the widest line in
points, and `at()` returns the offset clamped to `content - viewport`. Rows put
their text in a clipped view and bind `ml` to `-scroll.at()`; the binding reads
the signal, so a mounted row repaints when the bar moves without the virtual
list rebuilding it. The bar's own thumb uses the same `at()` and the same
`max()`, so it cannot disagree with the rows.

The widest line is counted once per layout, from the code rows only: a tab is
four columns and every other character its `unicode-width`. `cols` carries the
unified count, `split_cols` the old and new ones, and a `Both` row counts for
both columns, a pair's legs for their own.

The pane measures its width with `on_layout`; the unified viewport is that width
minus `TEXT_X`, a split side's is half of it minus the column gap and `TEXT_X`.
Both are `computed` from the measured width, so narrowing reflows every row and
a bar appears or goes as its column starts or stops overflowing. The two offsets
live beside the layout and selection signals in `render_target`; unified reads
the left one, and the comparison tick resets both when the key changes.

## Rejected

- **One offset shared by both columns.** The split layout is there to compare
  two versions; moving both sides together hides the part of the other side the
  reader wanted to keep in place.
- **A real scroll view per column.** The fallback's rows own their gutters,
  checkboxes, hunk verbs and press mapping, and sit in one vertical virtual
  list. A horizontal scroll view around each column would scroll the gutters
  with the text, add a second owner of the offset beside the virtual list, and
  leave the char-drag anchor mapping through two origins instead of one.
- **Leave the wrap.** A wrapped line makes its row taller than the list's
  estimate and paints over the next one, which is the defect.
