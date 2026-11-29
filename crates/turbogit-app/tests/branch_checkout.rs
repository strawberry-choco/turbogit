use std::path::{Path, PathBuf};

use test_support::git_seed::{GitEnv, git_with_env};
use turbogit_app::state::AppState;
use turbogit_domain::model::BranchKind;

fn repo_with_remote_branch() -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let project = tmp.path().to_path_buf();
    let bare = project.join("origin.git");
    git_with_env(
        &project,
        &["init", "-q", "--bare", "-b", "main", bare.to_str().unwrap()],
        &GitEnv::fixture(),
    );
    let work = project.join("work");
    git_with_env(
        &project,
        &["init", "-q", "-b", "main", work.to_str().unwrap()],
        &GitEnv::fixture(),
    );
    std::fs::write(work.join("README.md"), "x\n").unwrap();
    git_with_env(&work, &["add", "."], &GitEnv::fixture());
    git_with_env(&work, &["commit", "-q", "-m", "init"], &GitEnv::fixture());
    git_with_env(
        &work,
        &["remote", "add", "origin", bare.to_str().unwrap()],
        &GitEnv::fixture(),
    );
    git_with_env(
        &work,
        &["push", "-q", "-u", "origin", "main"],
        &GitEnv::fixture(),
    );
    git_with_env(&work, &["branch", "feat", "HEAD"], &GitEnv::fixture());
    git_with_env(&work, &["push", "-q", "origin", "feat"], &GitEnv::fixture());
    git_with_env(&work, &["branch", "-D", "feat"], &GitEnv::fixture());
    (tmp, work)
}

#[test]
fn checking_out_a_remote_branch_tracks_it() {
    let (_tmp, work) = repo_with_remote_branch();
    let mut state = AppState::for_roots(work.parent().unwrap(), std::slice::from_ref(&work));
    let root = state.multi.roots[0].id.clone();

    state.checkout_branch_op(&root, BranchKind::Remote, "feat", Some("origin"));
    state.drain_events();

    let feat = state
        .multi
        .by_id(&root)
        .and_then(|r| {
            r.branches
                .iter()
                .find(|b| b.name == "feat" && b.kind == BranchKind::Local)
        })
        .expect("the checkout created a local `feat`");
    assert_eq!(
        feat.tracking,
        turbogit_domain::model::Upstream::from_git_ref("origin/feat"),
        "checking out a remote branch must leave the local branch tracking it"
    );
    assert_eq!(
        git_stdout(&work, &["rev-parse", "--abbrev-ref", "HEAD"]),
        "feat",
        "the checkout is what moved HEAD"
    );
}

#[test]
fn resetting_an_existing_current_branch_moves_it_and_checks_it_out() {
    let (_tmp, work) = repo_with_remote_branch();
    std::fs::write(work.join("later.txt"), "later\n").unwrap();
    git_with_env(&work, &["add", "."], &GitEnv::fixture());
    git_with_env(&work, &["commit", "-q", "-m", "later"], &GitEnv::fixture());
    git_with_env(&work, &["branch", "feat", "HEAD"], &GitEnv::fixture());
    git_with_env(&work, &["checkout", "-q", "feat"], &GitEnv::fixture());
    let start = git_stdout(&work, &["rev-parse", "origin/feat"]);
    assert_ne!(
        git_stdout(&work, &["rev-parse", "HEAD"]),
        start,
        "the fixture must start the branch away from the start point"
    );

    let mut state = AppState::for_roots(work.parent().unwrap(), std::slice::from_ref(&work));
    let root = state.multi.roots[0].id.clone();

    state.reset_branch_onto_op(&root, "feat", "origin/feat");
    state.drain_events();

    assert_eq!(
        git_stdout(&work, &["symbolic-ref", "--short", "HEAD"]),
        "feat",
        "HEAD must still be on the branch that was just moved"
    );
    assert_eq!(
        git_stdout(&work, &["rev-parse", "HEAD"]),
        start,
        "moving the current branch must take HEAD with it"
    );
    assert_eq!(
        git_stdout(&work, &["rev-parse", "feat"]),
        start,
        "an existing branch is moved onto the start point, not left behind"
    );
    assert!(
        !work.join("later.txt").exists(),
        "the checkout must update the worktree, not only the ref"
    );
}

#[test]
fn resetting_a_missing_branch_creates_and_checks_it_out() {
    let (_tmp, work) = repo_with_remote_branch();
    let start = git_stdout(&work, &["rev-parse", "origin/feat"]);

    let mut state = AppState::for_roots(work.parent().unwrap(), std::slice::from_ref(&work));
    let root = state.multi.roots[0].id.clone();

    state.reset_branch_onto_op(&root, "feature-x", "origin/feat");
    state.drain_events();

    assert_eq!(
        git_stdout(&work, &["symbolic-ref", "--short", "HEAD"]),
        "feature-x",
        "the new branch is the one checked out"
    );
    assert_eq!(
        git_stdout(&work, &["rev-parse", "feature-x"]),
        start,
        "the new branch is created at the start point"
    );
}

fn git_stdout(dir: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .args(args)
        .current_dir(dir)
        .output()
        .expect("git must be on PATH");
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}
