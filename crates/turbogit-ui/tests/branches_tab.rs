//! The Branches tab, ported from the egui `branches_tab` suite: the groups
//! and counts, selection without checkout, the live filter and its dead end,
//! delete and undo, rename, the dirty-tree preflight, and remote reveal.

use std::path::{Path, PathBuf};
use std::time::Duration;

use nsh_testing::DialogAnswer;
use support::{Project, branch_repo, branches_tab, open_branch_menu, press_menu};
use test_support::git_seed::git;

mod support;

fn listed(dir: &Path, branch: &str) -> bool {
    git(dir, &["branch", "--list", branch]).contains(branch)
}

fn wait_listed(dir: &Path, branch: &str, want: bool) {
    for _ in 0..400 {
        if listed(dir, branch) == want {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!(
        "{branch}: wanted listed={want}, git says {:?}",
        git(dir, &["branch", "--list", branch])
    );
}

#[test]
fn the_tab_paints_the_groups_and_their_counts() {
    let project = Project::new();
    let repo = branch_repo(project.path(), "alpha", &["feature-a", "feature-z"]);
    let app = branches_tab(project.path(), std::slice::from_ref(&repo));
    assert!(support::shows_part(&app, "LOCAL"), "the local band paints");
    assert!(
        support::shows_part(&app, "REMOTE"),
        "the remote rollup paints"
    );
    assert!(
        support::shows_part(&app, "TAGS"),
        "the collapsed tags band paints"
    );
    assert!(
        support::shows_part(&app, "LOCAL (3)"),
        "the local band counts every leaf"
    );
    assert!(
        app.screen().shows("main") && app.screen().shows("feature-a"),
        "the rows paint"
    );
}

#[test]
fn a_rows_press_selects_and_never_checks_out() {
    let project = Project::new();
    let repo = branch_repo(project.path(), "alpha", &["feature-a"]);
    let mut app = branches_tab(project.path(), std::slice::from_ref(&repo));

    app.press("id:branches:row:alpha:feature-a")
        .expect("the branch row");
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(
        git(&repo, &["branch", "--show-current"]).trim(),
        "main",
        "a single press selects, it never moves HEAD"
    );
}

#[test]
fn typing_filters_the_rows_live_and_a_dead_end_offers_the_typed_name() {
    let project = Project::new();
    let repo = branch_repo(project.path(), "alpha", &["feature-a", "hotfix"]);
    let mut app = branches_tab(project.path(), &[repo]);

    app.type_text("id:branches:search", "feature").unwrap();
    app.wait_until("the list narrows", Duration::from_secs(10), |screen| {
        screen
            .matches("id:branches:row:alpha:feature-a")
            .unwrap_or(false)
            && !screen
                .matches("id:branches:row:alpha:hotfix")
                .unwrap_or(false)
    })
    .unwrap();

    app.clear("id:branches:search").unwrap();
    app.type_text("id:branches:search", "nope-nothing").unwrap();
    app.wait_for("id:branches:no-match").unwrap();
    assert!(
        support::shows_part(&app, "no branch called"),
        "the dead end names the query"
    );
    app.press("id:branches:create-query").unwrap();
    app.wait_for("id:dialog:new-branch").unwrap();
}

#[test]
fn delete_asks_and_the_undo_strip_restores_the_branch() {
    let project = Project::new();
    let repo = branch_repo(project.path(), "alpha", &["feature-a"]);
    let mut app = branches_tab(project.path(), std::slice::from_ref(&repo));
    app.on_dialog(|_| DialogAnswer::Press("OK".to_string()));

    open_branch_menu(&mut app, "alpha", "feature-a");
    press_menu(&mut app, "Delete branch");
    wait_listed(&repo, "feature-a", false);

    app.wait_for("id:branches:undo").unwrap();
    assert!(
        support::shows_part(&app, "Deleted 'feature-a'"),
        "the strip names the branch"
    );
    app.press("id:branches:undo-action").unwrap();
    wait_listed(&repo, "feature-a", true);
}

#[test]
fn rename_goes_through_the_dialog_and_the_tree_follows() {
    let project = Project::new();
    let repo = branch_repo(project.path(), "alpha", &["feature-a"]);
    let mut app = branches_tab(project.path(), std::slice::from_ref(&repo));

    open_branch_menu(&mut app, "alpha", "feature-a");
    press_menu(&mut app, "Rename branch");
    app.wait_for("id:dialog:rename-branch").unwrap();
    app.type_text("id:dialog:rename-branch:name", "renamed")
        .unwrap();
    for i in 0..10 {
        std::thread::sleep(Duration::from_millis(200));
        eprintln!(
            "tick {i}: input={:?} enabled={:?}",
            app.screen().input_text("id:dialog:rename-branch:name"),
            app.screen().enabled("id:dialog:rename-branch:action")
        );
    }
    app.wait_for_enabled("id:dialog:rename-branch:action")
        .unwrap();
    app.press("id:dialog:rename-branch:action").unwrap();

    wait_listed(&repo, "renamed", true);
    wait_listed(&repo, "feature-a", false);
}

#[test]
fn a_dirty_tree_checkout_asks_before_it_moves() {
    let project = Project::new();
    let repo = branch_repo(project.path(), "alpha", &["feature-a"]);
    std::fs::write(repo.join("README.md"), "dirty\n").unwrap();
    let mut app = branches_tab(project.path(), std::slice::from_ref(&repo));

    open_branch_menu(&mut app, "alpha", "feature-a");
    press_menu(&mut app, "Checkout");
    app.wait_for("id:dialog:checkout-dirty").unwrap();
    assert!(
        support::shows_part(&app, "You have uncommitted changes. Switch to 'feature-a'?"),
        "the prompt names the target"
    );
    assert!(
        app.screen().shows("Bring along") && app.screen().shows("Set aside"),
        "the two plain choices paint"
    );
    assert_eq!(
        git(&repo, &["branch", "--show-current"]).trim(),
        "main",
        "nothing moved before an answer"
    );
}

#[test]
fn remotes_reveal_per_repository_and_group_under_their_remote() {
    let project = Project::new();
    let repo = support::seeded_repo(project.path(), "alpha");
    let bare = project.path().join("origin.git");
    let bare_s = bare.to_string_lossy().to_string();
    git(
        project.path(),
        &["clone", "--bare", "-q", repo.to_str().unwrap(), &bare_s],
    );
    git(&repo, &["remote", "add", "origin", &bare_s]);
    git(&repo, &["push", "-q", "origin", "main:remote-only"]);
    git(&repo, &["fetch", "-q", "origin"]);

    let mut app = branches_tab(project.path(), std::slice::from_ref(&repo));
    app.wait_until(
        "the rollup counts the remote and its branches",
        Duration::from_secs(10),
        |screen| {
            screen
                .texts()
                .iter()
                .any(|t| t.contains("1 remote · 2 branches"))
        },
    )
    .unwrap();

    app.press("id:branches:band:alpha:remote").unwrap();
    app.wait_for("id:branches:band:alpha:remote-origin")
        .unwrap();
    app.press("id:branches:band:alpha:remote-origin").unwrap();
    app.wait_for("id:branches:row:alpha:remote-only").unwrap();
}

fn bare_remote(project: &Project, name: &str) -> String {
    let bare = project.path().join(format!("{name}.git"));
    let bare_s = bare.to_string_lossy().to_string();
    git(
        project.path(),
        &["init", "-q", "--bare", "-b", "main", &bare_s],
    );
    bare_s
}

fn repo_with_origin(project: &Project, name: &str) -> PathBuf {
    let repo = support::seeded_repo(project.path(), name);
    let bare = bare_remote(project, &format!("{name}-origin"));
    git(&repo, &["remote", "add", "origin", &bare]);
    git(&repo, &["push", "-q", "-u", "origin", "main"]);
    repo
}

fn wait_current(repo: &Path, branch: &str) {
    for _ in 0..400 {
        if git(repo, &["branch", "--show-current"]).trim() == branch {
            return;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!(
        "wanted HEAD on {branch}, git says {:?}",
        git(repo, &["branch", "--show-current"])
    );
}

/// Runs a branch row's default action. The tree's second press is the same
/// `on_action` a Return fires, and unlike Return it does not depend on the
/// headless harness moving the keyboard focus off the pointer.
fn activate(app: &mut support::Mounted, row: &str) {
    app.press(row).unwrap();
    app.press(row).unwrap();
}

/// Reveals the remote rollup and the group of `remote`, the two presses the
/// reveal suite uses.
fn reveal_remote(app: &mut support::Mounted, root: &str, remote: &str) {
    app.press(&format!("id:branches:band:{root}:remote"))
        .unwrap();
    app.wait_for(&format!("id:branches:band:{root}:remote-{remote}"))
        .unwrap();
    app.press(&format!("id:branches:band:{root}:remote-{remote}"))
        .unwrap();
}

/// Folds the local group away, then shows `name` only as a remote row: the
/// row's test id does not carry its kind, so a local of the same name must
/// leave the screen before the remote can be pressed unambiguously.
fn show_only_remote_row(app: &mut support::Mounted, root: &str, remote: &str, name: &str) {
    let row = format!("id:branches:row:{root}:{name}");
    app.press("id:branches:band-local").unwrap();
    app.wait_until(
        "the local rows fold away",
        Duration::from_secs(10),
        |screen| screen.count(&row).unwrap_or(0) == 0,
    )
    .unwrap();
    reveal_remote(app, root, remote);
    app.wait_for(&row).unwrap();
    assert_eq!(
        app.screen().count(&row).unwrap(),
        1,
        "the remote row is the only '{name}' on screen"
    );
}

#[test]
fn return_on_a_remote_row_creates_and_tracks_the_local_branch() {
    let project = Project::new();
    let repo = repo_with_origin(&project, "alpha");
    git(&repo, &["checkout", "-q", "-b", "remote-only"]);
    support::commit_into(&repo, "remote.txt", "remote work");
    git(&repo, &["push", "-q", "origin", "remote-only"]);
    git(&repo, &["checkout", "-q", "main"]);
    git(&repo, &["branch", "-D", "remote-only"]);
    git(&repo, &["fetch", "-q", "origin"]);
    let tip = git(&repo, &["rev-parse", "origin/remote-only"])
        .trim()
        .to_string();

    let mut app = branches_tab(project.path(), std::slice::from_ref(&repo));
    reveal_remote(&mut app, "alpha", "origin");
    app.wait_for("id:branches:row:alpha:remote-only").unwrap();
    activate(&mut app, "id:branches:row:alpha:remote-only");

    wait_current(&repo, "remote-only");
    assert_eq!(
        git(&repo, &["rev-parse", "HEAD"]).trim(),
        tip,
        "Return lands the row's own remote tip"
    );
    assert_eq!(
        git(&repo, &["rev-parse", "remote-only"]).trim(),
        tip,
        "the created local branch starts at the remote row"
    );
    assert_eq!(
        git(
            &repo,
            &["rev-parse", "--abbrev-ref", "remote-only@{upstream}"]
        )
        .trim(),
        "origin/remote-only",
        "the created branch tracks the remote it came from"
    );
}

fn repo_with_local_feat_ahead_of_remote(project: &Project) -> (PathBuf, String) {
    let repo = repo_with_origin(project, "alpha");
    git(&repo, &["checkout", "-q", "-b", "feat"]);
    support::commit_into(&repo, "local.txt", "only on the local branch");
    git(&repo, &["checkout", "-q", "main"]);
    git(&repo, &["push", "-q", "origin", "main:feat"]);
    git(&repo, &["fetch", "-q", "origin"]);
    let remote_tip = git(&repo, &["rev-parse", "origin/feat"]).trim().to_string();
    (repo, remote_tip)
}

#[test]
fn return_on_a_remote_row_whose_name_a_local_holds_asks_and_cancel_changes_nothing() {
    let project = Project::new();
    let (repo, remote_tip) = repo_with_local_feat_ahead_of_remote(&project);
    let head = git(&repo, &["rev-parse", "HEAD"]).trim().to_string();
    let local_tip = git(&repo, &["rev-parse", "feat"]).trim().to_string();
    assert_ne!(
        local_tip, remote_tip,
        "the fixture must hold a local commit"
    );

    let mut app = branches_tab(project.path(), std::slice::from_ref(&repo));
    show_only_remote_row(&mut app, "alpha", "origin", "feat");
    activate(&mut app, "id:branches:row:alpha:feat");

    app.wait_for("id:dialog:checkout-remote-onto-local")
        .unwrap();
    assert!(
        support::shows_part(
            &app,
            "discarding commits that exist only on the local branch"
        ),
        "the prompt says what Force discards"
    );
    assert!(
        app.screen().shows("Force checkout") && app.screen().shows("Cancel"),
        "exactly Force checkout and Cancel are offered"
    );

    app.press("id:dialog:checkout-remote-onto-local:cancel")
        .unwrap();
    std::thread::sleep(Duration::from_millis(100));
    assert_eq!(
        git(&repo, &["rev-parse", "HEAD"]).trim(),
        head,
        "Cancel leaves HEAD untouched"
    );
    assert_eq!(
        git(&repo, &["rev-parse", "feat"]).trim(),
        local_tip,
        "Cancel leaves the local branch untouched"
    );
    assert_eq!(
        git(&repo, &["rev-parse", "origin/feat"]).trim(),
        remote_tip,
        "Cancel leaves the remote ref untouched"
    );
}

#[test]
fn force_checkout_moves_the_local_branch_onto_the_remote_and_lands_there() {
    let project = Project::new();
    let (repo, remote_tip) = repo_with_local_feat_ahead_of_remote(&project);

    let mut app = branches_tab(project.path(), std::slice::from_ref(&repo));
    show_only_remote_row(&mut app, "alpha", "origin", "feat");
    activate(&mut app, "id:branches:row:alpha:feat");
    app.wait_for("id:dialog:checkout-remote-onto-local")
        .unwrap();
    app.press("id:dialog:checkout-remote-onto-local:action")
        .unwrap();

    wait_current(&repo, "feat");
    assert_eq!(
        git(&repo, &["rev-parse", "HEAD"]).trim(),
        remote_tip,
        "Force lands HEAD on the remote tip"
    );
    assert_eq!(
        git(&repo, &["rev-parse", "feat"]).trim(),
        remote_tip,
        "Force moves the local branch onto the remote"
    );
    assert!(
        !repo.join("local.txt").exists(),
        "the commit only the local branch held leaves the worktree"
    );
}

#[test]
fn a_dirty_tree_remote_checkout_answers_with_the_rows_own_remote() {
    let project = Project::new();
    let repo = repo_with_origin(&project, "alpha");
    let upstream = bare_remote(&project, "alpha-upstream");
    git(&repo, &["remote", "add", "upstream", &upstream]);
    git(&repo, &["checkout", "-q", "-b", "upstream-only"]);
    support::commit_into(&repo, "upstream.txt", "upstream work");
    git(&repo, &["push", "-q", "upstream", "upstream-only"]);
    git(&repo, &["checkout", "-q", "main"]);
    git(&repo, &["branch", "-D", "upstream-only"]);
    git(&repo, &["fetch", "-q", "upstream"]);
    let upstream_tip = git(&repo, &["rev-parse", "upstream/upstream-only"])
        .trim()
        .to_string();
    std::fs::write(repo.join("README.md"), "dirty\n").unwrap();

    let mut app = branches_tab(project.path(), std::slice::from_ref(&repo));
    reveal_remote(&mut app, "alpha", "upstream");
    app.wait_for("id:branches:row:alpha:upstream-only").unwrap();
    activate(&mut app, "id:branches:row:alpha:upstream-only");

    app.wait_for("id:dialog:checkout-dirty").unwrap();
    assert!(
        app.screen().shows("Bring along") && app.screen().shows("Set aside"),
        "the two plain choices still paint"
    );
    app.press("id:dialog:checkout-dirty:action").unwrap();

    wait_current(&repo, "upstream-only");
    assert_eq!(
        git(&repo, &["rev-parse", "HEAD"]).trim(),
        upstream_tip,
        "the answer starts from the row's own remote, not origin"
    );
}

#[test]
fn return_under_a_second_remote_starts_from_that_remotes_ref() {
    let project = Project::new();
    let repo = repo_with_origin(&project, "alpha");
    let upstream = bare_remote(&project, "alpha-upstream");
    git(&repo, &["remote", "add", "upstream", &upstream]);
    git(&repo, &["checkout", "-q", "-b", "upstream-only"]);
    support::commit_into(&repo, "upstream.txt", "upstream work");
    git(&repo, &["push", "-q", "upstream", "upstream-only"]);
    git(&repo, &["checkout", "-q", "main"]);
    git(&repo, &["branch", "-D", "upstream-only"]);
    git(&repo, &["fetch", "-q", "upstream"]);

    let upstream_tip = git(&repo, &["rev-parse", "upstream/upstream-only"])
        .trim()
        .to_string();
    let origin_main = git(&repo, &["rev-parse", "origin/main"]).trim().to_string();
    assert_ne!(
        upstream_tip, origin_main,
        "the fixture's two remotes must disagree"
    );

    let mut app = branches_tab(project.path(), std::slice::from_ref(&repo));
    reveal_remote(&mut app, "alpha", "upstream");
    app.wait_for("id:branches:row:alpha:upstream-only").unwrap();
    activate(&mut app, "id:branches:row:alpha:upstream-only");

    wait_current(&repo, "upstream-only");
    assert_eq!(
        git(&repo, &["rev-parse", "HEAD"]).trim(),
        upstream_tip,
        "the created branch starts from the row's own remote, not origin"
    );
    assert_eq!(
        git(&repo, &["rev-parse", "upstream-only"]).trim(),
        upstream_tip,
        "the created local branch starts at upstream's ref"
    );
    assert_eq!(
        git(
            &repo,
            &["rev-parse", "--abbrev-ref", "upstream-only@{upstream}"]
        )
        .trim(),
        "upstream/upstream-only",
        "the created branch tracks the row's own remote"
    );
}

#[test]
fn a_new_branch_is_created_from_the_toolbar_and_the_tree_follows() {
    let project = Project::new();
    let repo = branch_repo(project.path(), "alpha", &[]);
    let mut app = branches_tab(project.path(), std::slice::from_ref(&repo));

    app.press("id:branches:new").unwrap();
    app.wait_for("id:dialog:new-branch").unwrap();
    app.clear("id:dialog:new-branch:name").unwrap();
    app.type_text("id:dialog:new-branch:name", "feature/new")
        .unwrap();
    app.wait_for_enabled("id:dialog:new-branch:action").unwrap();
    app.press("id:dialog:new-branch:action").unwrap();

    wait_listed(&repo, "feature/new", true);
}
