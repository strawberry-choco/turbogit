//! Where the staging pane puts the unprinted runs of a one-file patch: a
//! leading run before the first hunk, an interior run between two hunks, and the
//! file's tail run, each bar in the vertical position the gap table's lanes
//! state.

use std::path::{Path, PathBuf};

use support::{Project, commit_tab, open_group};

mod support;

use test_support::git_seed::git;

fn repo(project: &Project, name: &str) -> PathBuf {
    let repo = support::seeded_repo(project.path(), name);
    git(&repo, &["checkout", "-q", "-b", "work"]);
    repo
}

/// Edits on lines 5 and 14 of a 20-line file, far enough apart that git prints
/// two hunks and three runs of unchanged lines the patch does not print: line 1
/// above the first hunk, lines 9-10 between them, and lines 18-20 after the
/// last.
fn seed_two_hunks_and_three_runs(repo: &Path) {
    let base: Vec<String> = (1..=20).map(|i| format!("l{i:02}")).collect();
    std::fs::write(repo.join("nav.txt"), format!("{}\n", base.join("\n"))).unwrap();
    git(repo, &["add", "nav.txt"]);
    git(repo, &["commit", "-q", "-m", "nav"]);

    let mut edited = base;
    edited[4] = "X05".to_string();
    edited[13] = "X14".to_string();
    std::fs::write(repo.join("nav.txt"), format!("{}\n", edited.join("\n"))).unwrap();
}

/// The Commit tab with the changed row pressed: the staging target's comparison,
/// which is the only one whose row list carries the gap bars.
fn open_staging_target(project: &Project, repo: &Path) -> support::Mounted {
    let mut app = commit_tab(project.path(), std::slice::from_ref(&repo.to_path_buf()));
    open_group(&mut app, "alpha");
    app.wait_for("id:changes:row:alpha:nav.txt")
        .expect("the changed row paints");
    app.press("id:changes:row:alpha:nav.txt")
        .expect("the staging target opens");
    app.wait_for("id:diff:gap:2").expect("the tail bar paints");
    app
}

/// The top edge of the node carrying `id`.
fn top_of(app: &support::Mounted, id: &str) -> f32 {
    app.screen()
        .layout_nodes()
        .iter()
        .find(|node| node.test_id.as_deref() == Some(id))
        .unwrap_or_else(|| panic!("{id} paints"))
        .bounds
        .origin
        .y
        .0
}

#[test]
fn the_pane_paints_the_leading_interior_and_tail_runs_around_their_hunks() {
    let project = Project::new();
    let repo = repo(&project, "alpha");
    seed_two_hunks_and_three_runs(&repo);
    let app = open_staging_target(&project, &repo);

    let order = [
        "diff:gap:0",
        "diff:stage-hunk:0",
        "diff:gap:1",
        "diff:stage-hunk:1",
        "diff:gap:2",
    ];
    let tops: Vec<(&str, f32)> = order.iter().map(|id| (*id, top_of(&app, id))).collect();
    for pair in tops.windows(2) {
        let ((above, above_top), (below, below_top)) = (pair[0], pair[1]);
        assert!(
            above_top < below_top,
            "the pane paints gap bar, hunk, gap bar, hunk, gap bar top to bottom, got {tops:?}: \
             {above} sits at {above_top}, {below} at {below_top}"
        );
    }
}
