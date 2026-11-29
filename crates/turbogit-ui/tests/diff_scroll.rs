//! A long diff line is cut at its column's edge and the columns scroll
//! sideways together; it never wraps onto the rows below.

mod support;

use std::collections::HashMap;
use std::time::Duration;

use nsh_core::Points;
use nsh_core::geometry::point;
use nsh_testing::LayoutNode;
use support::{Project, commit_tab, open_group};
use test_support::git_seed::git;

const FILE: &str = "lines.txt";

/// A line `len` characters wide, cycling through the alphabet from `from` so
/// two of them never read alike.
fn wide_line(from: u8, len: usize) -> String {
    (0..len)
        .map(|at| char::from(from + (at % 26) as u8))
        .collect()
}

/// A line three hundred characters wide, far past any column the harness
/// mounts.
fn long_line() -> String {
    wide_line(b'a', 320)
}

/// `old` replaced by `new`, with two short context lines after the pair so a
/// wrapped line's overflow has a neighbour to paint into.
fn seed(project: &Project, old: &str, new: &str) -> support::Mounted {
    let repo = support::seeded_repo(project.path(), "alpha");
    std::fs::write(repo.join(FILE), format!("alpha\n{old}\nbeta\ngamma\n")).expect("write");
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "base"]);
    std::fs::write(repo.join(FILE), format!("alpha\n{new}\nbeta\ngamma\n")).expect("edit");
    let mut app = commit_tab(project.path(), &[repo]);
    open_group(&mut app, "alpha");
    app.press(&format!("id:changes:row:alpha:{FILE}"))
        .expect("the row previews");
    app.wait_for("id:diff:list")
        .expect("the staging fallback mounts");
    app
}

fn ancestry(nodes: &[LayoutNode]) -> HashMap<nsh_core::NodeId, nsh_core::NodeId> {
    nodes.iter().map(|node| (node.id, node.parent)).collect()
}

fn inside(
    node: &LayoutNode,
    row: &LayoutNode,
    parents: &HashMap<nsh_core::NodeId, nsh_core::NodeId>,
) -> bool {
    let mut id = node.id;
    while let Some(parent) = parents.get(&id) {
        if *parent == row.id {
            return true;
        }
        id = *parent;
    }
    false
}

/// The row's code text: the first painted text that is not a gutter mark.
fn code_text<'a>(
    nodes: &'a [LayoutNode],
    row: &LayoutNode,
    parents: &HashMap<nsh_core::NodeId, nsh_core::NodeId>,
) -> &'a LayoutNode {
    nodes
        .iter()
        .filter(|node| inside(node, row, parents))
        .find(|node| {
            node.text.as_ref().is_some_and(|text| {
                let text = text.text.text.trim();
                !matches!(text, "" | "+" | "−") && text.parse::<usize>().is_err()
            })
        })
        .unwrap_or_else(|| panic!("{:?} paints its code text", row.test_id))
}

fn row<'a>(nodes: &'a [LayoutNode], test_id: &str) -> &'a LayoutNode {
    nodes
        .iter()
        .find(|node| node.test_id.as_deref() == Some(test_id))
        .unwrap_or_else(|| panic!("{test_id} paints"))
}

#[test]
fn a_long_line_is_one_row_tall() {
    let project = Project::new();
    let app = seed(&project, "old", &long_line());

    let nodes = app.screen().layout_nodes();
    let parents = ancestry(&nodes);
    let added = code_text(&nodes, row(&nodes, "diff:add:2"), &parents);
    let first = code_text(&nodes, row(&nodes, "diff:context:3"), &parents);
    let second = code_text(&nodes, row(&nodes, "diff:context:4"), &parents);

    let short = second.bounds.origin.y.0 - first.bounds.origin.y.0;
    let long = first.bounds.origin.y.0 - added.bounds.origin.y.0;
    assert!(
        (long - short).abs() < 0.5,
        "the 320-column addition pushes the next row {long} down, while two short rows are {short} apart"
    );
    assert!(
        added.bounds.size.height.0 <= short + 0.5,
        "the long line paints {} tall, more than one row ({short})",
        added.bounds.size.height.0
    );
}

/// A row's code text x, its gutter number x, and its own y.
fn probe(app: &support::Mounted, test_id: &str) -> (f32, f32, f32) {
    let nodes = app.screen().layout_nodes();
    let parents = ancestry(&nodes);
    let row = row(&nodes, test_id);
    let code = code_text(&nodes, row, &parents);
    let gutter = nodes
        .iter()
        .filter(|node| inside(node, row, &parents))
        .find(|node| {
            node.text
                .as_ref()
                .is_some_and(|text| text.text.text.trim().parse::<usize>().is_ok())
        })
        .unwrap_or_else(|| panic!("{test_id} paints its line number"));
    (
        code.bounds.origin.x.0,
        gutter.bounds.origin.x.0,
        row.bounds.origin.y.0,
    )
}

#[test]
fn the_unified_bar_scrolls_text_and_leaves_the_gutter_in_place() {
    let project = Project::new();
    let mut app = seed(&project, "old", &long_line());
    app.wait_for("id:diff:hscroll")
        .expect("the overflowing pane paints its bar");
    app.wait(Duration::from_millis(300)).unwrap();

    let before = probe(&app, "diff:add:2");
    app.drag("id:diff:hscroll:thumb", point(Points(120.0), Points(0.0)))
        .expect("the thumb hears the drag");
    app.wait(Duration::from_millis(300)).unwrap();

    let after = probe(&app, "diff:add:2");
    assert!(
        after.0 < before.0 - 1.0,
        "the code text stays at {} while the bar moves",
        after.0
    );
    assert!(
        (after.1 - before.1).abs() < 0.5,
        "the gutter moved from {} to {}",
        before.1,
        after.1
    );
    assert!(
        (after.2 - before.2).abs() < 0.5,
        "the row moved from y {} to {}",
        before.2,
        after.2
    );
}

#[test]
fn the_bar_reaches_the_end_of_the_longest_line() {
    let project = Project::new();
    let mut app = seed(&project, "old", &long_line());
    app.wait_for("id:diff:hscroll")
        .expect("the overflowing pane paints its bar");
    app.wait(Duration::from_millis(300)).unwrap();

    // Far past the track's length, so the thumb lands on its end: the
    // line's last character then sits on the pane's edge, not past it.
    app.drag("id:diff:hscroll:thumb", point(Points(2000.0), Points(0.0)))
        .expect("the thumb hears the drag");
    app.wait(Duration::from_millis(300)).unwrap();

    let nodes = app.screen().layout_nodes();
    let parents = ancestry(&nodes);
    let band = row(&nodes, "diff:add:2");
    let code = code_text(&nodes, band, &parents);
    let code_right = code.bounds.origin.x.0 + code.bounds.size.width.0;
    let pane_right = band.bounds.origin.x.0 + band.bounds.size.width.0;
    assert!(
        (code_right - pane_right).abs() < 2.0,
        "the scrolled line ends at {code_right}, its pane at {pane_right}"
    );
}

#[test]
fn both_split_columns_move_by_the_same_pixels() {
    let project = Project::new();
    let mut app = seed(&project, &wide_line(b'A', 160), &long_line());
    app.press("label:Side-by-Side")
        .expect("the Side-by-Side band is pressable");
    app.wait_for("id:diff:hscroll:old")
        .expect("the old column's bar paints");
    app.wait_for("id:diff:hscroll:new")
        .expect("the new column's bar paints");
    app.wait(Duration::from_millis(300)).unwrap();

    let add_before = probe(&app, "diff:add:2").0;
    let del_before = probe(&app, "diff:del:2").0;
    app.drag(
        "id:diff:hscroll:thumb:old",
        point(Points(20.0), Points(0.0)),
    )
    .expect("the old column's thumb hears the drag");
    app.wait(Duration::from_millis(300)).unwrap();

    let add_moved = add_before - probe(&app, "diff:add:2").0;
    let del_moved = del_before - probe(&app, "diff:del:2").0;
    assert!(
        del_moved > 10.0,
        "the dragged column moved {del_moved} points, too little to compare"
    );
    assert!(
        (add_moved - del_moved).abs() < 0.5,
        "the columns moved {del_moved} and {add_moved} points apart"
    );
}

#[test]
fn a_pinned_column_catches_up_when_the_other_comes_back() {
    let project = Project::new();
    // The old line is three times the added one, so the left column can move
    // three times as far before it reaches its own end.
    let mut app = seed(&project, &long_line(), &wide_line(b'A', 100));
    app.press("label:Side-by-Side")
        .expect("the Side-by-Side band is pressable");
    app.wait_for("id:diff:hscroll:old")
        .expect("the old column's bar paints");
    app.wait_for("id:diff:hscroll:new")
        .expect("the new column's bar paints");
    app.wait(Duration::from_millis(300)).unwrap();
    let add_start = probe(&app, "diff:add:2").0;
    let del_start = probe(&app, "diff:del:2").0;

    // Halfway along the long column is past the short one's end.
    app.drag("id:diff:hscroll:old", point(Points(0.0), Points(0.0)))
        .expect("the old column's track takes a press");
    app.wait(Duration::from_millis(300)).unwrap();
    let add_pinned = probe(&app, "diff:add:2").0;
    let del_pinned = probe(&app, "diff:del:2").0;
    assert!(
        del_start - del_pinned > 10.0 && add_start - add_pinned > 10.0,
        "both columns move: {del_pinned} and {add_pinned}"
    );
    assert!(
        del_start - del_pinned > add_start - add_pinned + 10.0,
        "the short column stopped first: {} against {}",
        add_start - add_pinned,
        del_start - del_pinned
    );

    // Back to a place both columns can show: the overshoot left no trace, and
    // they sit at the same position again.
    app.drag("id:diff:hscroll:new", point(Points(0.0), Points(0.0)))
        .expect("the new column's track takes a press");
    app.wait(Duration::from_millis(300)).unwrap();
    let add_back = probe(&app, "diff:add:2").0;
    let del_back = probe(&app, "diff:del:2").0;
    assert!(
        (add_start - add_back) > 1.0,
        "the short column came back into its own range: {add_back}"
    );
    assert!(
        ((add_start - add_back) - (del_start - del_back)).abs() < 0.5,
        "the columns sit {} and {} points in, not at one place",
        add_start - add_back,
        del_start - del_back
    );
}

#[test]
fn a_diff_that_fits_paints_no_bar() {
    let project = Project::new();
    let mut app = seed(&project, "old", "new");
    app.wait_for("id:diff:list").expect("the rows paint");
    assert!(
        !app.screen().matches("id:diff:hscroll").unwrap_or(false),
        "short lines reserve no bar"
    );
    app.press("label:Side-by-Side")
        .expect("the Side-by-Side band is pressable");
    app.wait_for("id:diff:context-new:3")
        .expect("the rows split");
    assert!(
        !app.screen().matches("id:diff:hscroll:old").unwrap_or(false)
            && !app.screen().matches("id:diff:hscroll:new").unwrap_or(false),
        "short lines reserve no bar in either column"
    );
}
