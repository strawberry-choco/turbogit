//! Ticking a line repaints the rows whose staged-ness changed and nothing
//! else: the pane keeps the list it was painting, and the rows stay where the
//! reader put them, from the click to the answer.

use std::path::{Path, PathBuf};
use std::time::Duration;

use support::{Project, commit_tab, local_patch, open_group, seeded_repo};

mod support;

use test_support::git_seed::git;

const INSERTED: &str = "inserted while a line is ticked";

/// A long file with a hunk every sixth line, so the pane's rows run past its
/// frame and the reader can be scrolled to the bottom, and one insertion at
/// the very end: the row this suite ticks.
fn repo(project: &Project) -> PathBuf {
    let repo = seeded_repo(project.path(), "alpha");
    git(&repo, &["checkout", "-q", "-b", "work"]);
    let base: String = (1..=200).map(|n| format!("line {n}\n")).collect();
    std::fs::write(repo.join("lines.txt"), &base).unwrap();
    git(&repo, &["add", "lines.txt"]);
    git(&repo, &["commit", "-q", "-m", "lines"]);
    let mut work = String::new();
    for n in 1..=200 {
        if n % 6 == 0 {
            work.push_str(&format!("line {n} changed\n"));
        } else {
            work.push_str(&format!("line {n}\n"));
        }
    }
    work.push_str(INSERTED);
    work.push('\n');
    std::fs::write(repo.join("lines.txt"), work).unwrap();
    repo
}

/// The new-side number of the line whose text is `needle`, read off the patch.
fn new_line_of(patch: &str, needle: &str) -> usize {
    let mut new_no = 0usize;
    for line in patch.lines() {
        if line.starts_with("@@") {
            let start = line
                .split(" +")
                .nth(1)
                .and_then(|at| at.split(',').next())
                .and_then(|at| at.parse::<usize>().ok())
                .expect("a hunk header names its new-side start");
            new_no = start;
            continue;
        }
        let (kind, text) = line.split_at(1);
        match kind {
            "+" | " " => {
                if text.trim() == needle {
                    return new_no;
                }
                new_no += 1;
            }
            _ => {}
        }
    }
    panic!("{needle:?} is not a line of:\n{patch}");
}

fn open_preview(project: &Project, repo: &Path) -> support::Mounted {
    let mut app = commit_tab(project.path(), std::slice::from_ref(&repo.to_path_buf()));
    open_group(&mut app, "alpha");
    app.wait_for("id:changes:row:alpha:lines.txt")
        .expect("the changed row paints");
    app.press("id:changes:row:alpha:lines.txt")
        .expect("the row previews its diff");
    app.wait_for("id:diff:list")
        .expect("the staging rows paint");
    app
}

fn node_of(app: &support::Mounted, test_id: &str) -> Option<nsh_core::NodeId> {
    app.screen()
        .layout_nodes()
        .iter()
        .find(|node| node.test_id.as_deref() == Some(test_id))
        .map(|node| node.id)
}

fn row_top(app: &support::Mounted, test_id: &str) -> Option<f32> {
    app.screen()
        .layout_nodes()
        .iter()
        .find(|node| node.test_id.as_deref() == Some(test_id))
        .map(|node| node.bounds.origin.y.0)
}

#[test]
fn ticking_a_line_neither_blanks_the_pane_nor_moves_the_rows() {
    let project = Project::new();
    let repo = repo(&project);
    let mut app = open_preview(&project, &repo);
    let at = new_line_of(&local_patch(&repo), INSERTED);
    let row_id = format!("diff:add:{at}");
    // The reader is at the bottom of a long diff: a list rebuilt at the top
    // would move this row by thousands of points, the jump seen as a flicker.
    app.scroll("id:diff:list", nsh_core::Points(20_000.0))
        .expect("the rows scroll");
    app.wait_for(&format!("id:diff:check:{at}"))
        .expect("the inserted line carries a checkbox");
    let list_before = node_of(&app, "diff:list").expect("the pane paints its list before the tick");
    let top_before = row_top(&app, &row_id).expect("the ticked row is on screen");

    app.press(&format!("id:diff:check:{at}"))
        .expect("the line's checkbox presses");

    let mut blanked: Vec<usize> = Vec::new();
    let mut placeholders: Vec<usize> = Vec::new();
    let mut remounted: Vec<usize> = Vec::new();
    let mut moved: Vec<(usize, f32)> = Vec::new();
    let mut staged_at = None;
    for frame in 0..600 {
        app.next_frame(Duration::from_millis(16))
            .unwrap_or_else(|e| panic!("frame {frame} runs: {e}"));
        let screen = app.screen();
        match node_of(&app, "diff:list") {
            None => blanked.push(frame),
            Some(id) if id != list_before => remounted.push(frame),
            Some(_) => {}
        }
        if let Some(top) = row_top(&app, &row_id)
            && (top - top_before).abs() > 0.5
        {
            moved.push((frame, top));
        }
        if screen
            .texts()
            .iter()
            .any(|text| text.contains("Computing diff"))
        {
            placeholders.push(frame);
        }
        if screen
            .matches(&format!("label:{INSERTED} (staged)"))
            .unwrap_or(false)
        {
            staged_at = Some(frame);
            break;
        }
    }

    assert!(
        staged_at.is_some(),
        "the tick never reached the pane; blanked {blanked:?}, placeholders {placeholders:?}, \
         texts {:?}",
        app.screen().texts()
    );
    assert!(
        blanked.is_empty(),
        "the pane lost its rows on frames {blanked:?} after the tick (staged at {staged_at:?})"
    );
    assert!(
        placeholders.is_empty(),
        "the pane painted its placeholder on frames {placeholders:?} over rows it already held"
    );
    assert!(
        remounted.is_empty(),
        "the list was torn down and rebuilt on frames {remounted:?}"
    );
    assert!(
        moved.is_empty(),
        "the ticked row moved from {top_before} to {moved:?} on the frames after the tick"
    );
}
