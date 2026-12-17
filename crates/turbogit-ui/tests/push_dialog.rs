//! Issue #20 — Push dialog core tests.
//!
//! Drives the real `turbogit_ui::ui::render()` through `egui_kittest` against
//! temporary multi-root git repositories, each with its own local bare
//! "remote", asserting painted labels and public `AppState` transitions only.
//!
//! Covered behaviors (ADR-0006 / ADR-0007):
//! - aggregated outgoing-commit tree (project node → per-root nodes → commits)
//! - clicking a root node filters the changed-files PREVIEW only — the Push
//!   action still batches across ALL roots
//! - edited Remote/Branch fields propagate into the narrowed execution
//! - per-root failures surface while healthy roots still succeed
//!
//! Issue #21 — Push safety:
//! - Preview runs a REAL `git push --dry-run` through the engine seam and
//!   paints the report VERBATIM in-dialog (success and rejection render
//!   distinctly)
//! - checking the force-push acknowledgment switches the executed push to
//!   `--force-with-lease` (asserted at the executor boundary via a recording
//!   executor)
//! - force-push to a protected branch (settings.protected_branch_patterns,
//!   keyed off the exact Remote/Branch fields) is BLOCKED in-dialog: nothing
//!   reaches the engine and the block is painted instead of silently
//!   downgrading

#![allow(dead_code)]

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use egui_kittest::kittest::NodeT as _;
use egui_kittest::kittest::Queryable;
use egui_kittest::{Harness, Node};
use test_support::RecordingExecutor;
use test_support::git_seed::git;
use test_support::harness::{
    KITTEST_DEFAULT_BOX, assert_not_painted, assert_painted, filled_rects, painted_galleys,
    painted_text, shell_harness_over_unstyled,
};
use test_support::wait_until;
use turbogit_app::state::{AppState, Dialog};
use turbogit_domain::error::TgError;
use turbogit_domain::model::{RootId, VcsSettings};
use turbogit_engine_api::GitExecutor;
use turbogit_ui::theme::Palette;

// ---------------------------------------------------------------- helpers --

fn head_sha(repo: &Path) -> String {
    git(repo, &["rev-parse", "HEAD"]).trim().to_string()
}

/// Resolve `refname` in a bare repository; `None` when it does not exist.
///
/// Its own `Command` on purpose: the non-zero exit of `rev-parse --verify` on a
/// missing ref IS the answer this reads, and `git_seed::git` asserts success.
fn bare_ref(bare: &Path, refname: &str) -> Option<String> {
    let out = std::process::Command::new("git")
        .arg("--git-dir")
        .arg(bare)
        .args(["rev-parse", "--verify", refname])
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// A temp repo on `main` that is 2 commits ahead of its own local bare
/// remote (`<parent>/<name>-remote.git`). Commits c2/c3 each touch a
/// distinctly named file so changed-file previews can distinguish repos.
///
/// Kept local rather than `git_seed::repo_with_origin`: every commit is NAMED after the
/// repository and the builder hands all three SHAs back for the outgoing-tree
/// assertions, so the messages and paths are the fixture.
struct Repo {
    path: PathBuf,
    remote: PathBuf,
    /// `[c1 (pushed), c2, c3]` full SHAs.
    shas: [String; 3],
}

fn repo_ahead_of_origin(parent: &Path, name: &str) -> Repo {
    let path = parent.join(name);
    let remote = parent.join(format!("{name}-remote.git"));
    std::fs::create_dir_all(&path).unwrap();

    git(&path, &["init", "-q", "-b", "main"]);
    git(&path, &["config", "user.email", "test@example.com"]);
    git(&path, &["config", "user.name", "Test"]);

    std::fs::write(path.join("base.txt"), "base\n").unwrap();
    git(&path, &["add", "."]);
    let base_msg = format!("{name} base");
    git(&path, &["commit", "-q", "-m", &base_msg]);
    let c1 = head_sha(&path);

    git(
        &path,
        &["init", "--bare", "-b", "main", remote.to_str().unwrap()],
    );
    git(
        &path,
        &["remote", "add", "origin", remote.to_str().unwrap()],
    );
    git(&path, &["push", "-q", "-u", "origin", "main"]);

    let c2_file = format!("{name}-c2.txt");
    std::fs::write(path.join(&c2_file), "second\n").unwrap();
    git(&path, &["add", "."]);
    let c2_msg = format!("{name} second");
    git(&path, &["commit", "-q", "-m", &c2_msg]);
    let c2 = head_sha(&path);

    let c3_file = format!("{name}-c3.txt");
    std::fs::write(path.join(&c3_file), "third\n").unwrap();
    git(&path, &["add", "."]);
    let c3_msg = format!("{name} third");
    git(&path, &["commit", "-q", "-m", &c3_msg]);
    let c3 = head_sha(&path);

    Repo {
        path,
        remote,
        shas: [c1, c2, c3],
    }
}

/// `repo_ahead_of_origin` plus true divergence: a second clone fast-forwards
/// the bare remote to its own commit d1, so the original repo (c2, c3) and
/// the remote (d1) have divergent `main` tips. The original repo fetches
/// afterwards so git reports `(non-fast-forward)` rather than `(fetch first)`.
///
/// Returns the repo plus the remote-side d1 SHA.
fn repo_diverged_from_origin(parent: &Path, name: &str) -> (Repo, String) {
    let repo = repo_ahead_of_origin(parent, name);

    let other = parent.join(format!("{name}-other"));
    git(
        parent,
        &[
            "clone",
            repo.remote.to_str().unwrap(),
            other.to_str().unwrap(),
        ],
    );
    // The bare remote's HEAD may be unborn; land on main before committing.
    git(&other, &["checkout", "main"]);
    git(&other, &["config", "user.email", "test@example.com"]);
    git(&other, &["config", "user.name", "Test"]);
    std::fs::write(other.join("divergent.txt"), "d1\n").unwrap();
    git(&other, &["add", "."]);
    let d1_msg = format!("{name} divergent");
    git(&other, &["commit", "-q", "-m", &d1_msg]);
    let d1 = head_sha(&other);
    git(&other, &["push", "-q", "origin", "main"]);

    // Teach the original repo about d1 (updates origin/main only).
    git(&repo.path, &["fetch", "origin"]);

    (repo, d1)
}

/// Build an `AppState` over fully-built roots (branches/remotes/tracking
/// included via the production registration path) with synchronous scans —
/// no background threads.
fn app_state(project_dir: &Path, roots: &[PathBuf]) -> AppState {
    AppState::for_roots(project_dir, roots)
}

/// [`app_state`] with an injected engine and settings — lets tests assert at
/// the executor boundary through [`RecordingExecutor`] and configure
/// protected-branch patterns. The executor/settings swap happens AFTER
/// synchronous registration, so setup reads never reach the recorder.
fn app_state_with(
    project_dir: &Path,
    roots: &[PathBuf],
    executor: Arc<dyn GitExecutor>,
    settings: VcsSettings,
) -> AppState {
    AppState::for_roots(project_dir, roots)
        .with_executor(executor)
        .with_settings(settings)
}

/// Headless harness driving the full app UI with event draining per frame.
///
/// Deliberately unstyled: the production tokens and embedded fonts would change the
/// frame the painted-geometry assertions below measure. `max_steps` is 1024 rather
/// than kittest's default of 4, and this suite drives its clicks through
/// `Harness::run()`, which panics once a run exceeds the budget.
fn harness(state: AppState) -> Harness<'static, AppState> {
    shell_harness_over_unstyled(state, KITTEST_DEFAULT_BOX, 1024)
}

/// Open the Push dialog directly (the Ctrl+Shift+K shortcut is covered by
/// `shell_frame.rs`).
fn open_push_dialog(h: &mut Harness<'_, AppState>) {
    h.state_mut().ui.dialog = Some(Dialog::Push);
    h.run();
}

/// The dialog's primary Push button. The dialog's own `egui::Window` carries
/// the title "Push" as its accessibility label, so disambiguate geometrically:
/// the footer sits below the window's title bar.
/// Issue #25: the dialog label varies — "Push" for the ThisRepo scope,
/// "Push N commits to M repos" for the multi-repo scopes. We collect every
/// button whose label starts with "Push" (case sensitive) and pick the
/// bottom-most one (the dialog footer).
fn dialog_push_button<'h>(h: &'h Harness<'_, AppState>) -> Node<'h> {
    // The dialog's primary Push button. The dialog window itself also carries
    // "Push" (its title), so disambiguate geometrically: the footer sits
    // below it. Issue #25: the dialog label varies — "Push" for the
    // ThisRepo scope, "Push N commits to M repo(s)" for the multi-repo
    // scopes. We use `query_all_by_label` (no panic on zero matches) and
    // try each known label.
    let labels = [
        "Push",
        "Push 1 commits to 1 repo",
        "Push 1 commits to 2 repos",
        "Push 2 commits to 1 repo",
        "Push 2 commits to 2 repos",
        "Push 4 commits to 2 repos",
        "Push 4 commits to 3 repos",
        "Push 6 commits to 3 repos",
    ];
    let mut nodes: Vec<Node<'h>> = Vec::new();
    for label in labels {
        nodes.extend(h.query_all_by_label(label));
    }
    assert!(
        nodes.len() >= 2,
        "expected the dialog window plus the dialog's Push button, found {} nodes",
        nodes.len()
    );
    nodes.sort_by(|a, b| a.rect().center().y.total_cmp(&b.rect().center().y));
    nodes.pop().expect("at least one Push button")
}

/// The painted toast galley carrying the last op result, if visible.
/// Op toasts render as `Push` (success) or `Push: <error>` (issue #22 typed
/// toasts replaced the ✓/✗ glyph prefixes); the colon disambiguates the
/// failure toast from the bare dialog Push button.
fn toast_galley(h: &Harness<'_, AppState>) -> Option<String> {
    painted_text(h).into_iter().find(|t| t.starts_with("Push:"))
}

// ------------------------------------------------------------------ tests --

#[test]
fn outgoing_tree_aggregates_all_roots_under_project_node() {
    let parent = tempfile::tempdir().unwrap();
    let alpha = repo_ahead_of_origin(parent.path(), "alpha");
    let beta = repo_ahead_of_origin(parent.path(), "beta");

    let mut h = harness(app_state(
        parent.path(),
        &[alpha.path.clone(), beta.path.clone()],
    ));
    open_push_dialog(&mut h);

    // Project node aggregates; per-root nodes carry per-root counts.
    assert_painted(&h, "(all roots)");
    assert_painted(&h, "alpha — 2 commits ahead");
    assert_painted(&h, "beta — 2 commits ahead");

    // Every outgoing commit is listed under its root (short SHA + subject).
    for sha in [&alpha.shas[1], &alpha.shas[2], &beta.shas[1], &beta.shas[2]] {
        assert_painted(&h, &sha[..7]);
    }
    assert_painted(&h, "alpha second");
    assert_painted(&h, "alpha third");
    assert_painted(&h, "beta second");
    assert_painted(&h, "beta third");

    // Unfiltered changed-files preview spans every root's outgoing commits.
    assert_painted(&h, "alpha-c2.txt");
    assert_painted(&h, "alpha-c3.txt");
    assert_painted(&h, "beta-c2.txt");
    assert_painted(&h, "beta-c3.txt");
}

#[test]
fn clicking_root_node_filters_preview_but_push_still_batches_all_roots() {
    let parent = tempfile::tempdir().unwrap();
    let alpha = repo_ahead_of_origin(parent.path(), "alpha");
    let beta = repo_ahead_of_origin(parent.path(), "beta");

    let mut h = harness(app_state(
        parent.path(),
        &[alpha.path.clone(), beta.path.clone()],
    ));
    open_push_dialog(&mut h);

    // Clicking a root node narrows the PREVIEW only…
    h.get_by_label("alpha — 2 commits ahead").click();
    h.run();

    assert_painted(&h, "alpha-c2.txt");
    assert_not_painted(&h, "beta-c3.txt");
    assert_eq!(
        h.state().ui.dlg.push_preview_root,
        Some(RootId(alpha.path.clone().into())),
        "root click must set the preview filter"
    );

    // …while Push still executes the batch across ALL roots (ADR-0006).
    dialog_push_button(&h).click();
    h.run();

    let alpha_tip = head_sha(&alpha.path);
    let beta_tip = head_sha(&beta.path);
    assert!(
        wait_until(15_000, || {
            bare_ref(&alpha.remote, "refs/heads/main").as_deref() == Some(alpha_tip.as_str())
                && bare_ref(&beta.remote, "refs/heads/main").as_deref() == Some(beta_tip.as_str())
        }),
        "batch push must reach BOTH roots' remotes regardless of the preview selection"
    );
}

#[test]
fn remote_and_branch_edits_propagate_to_execution() {
    let parent = tempfile::tempdir().unwrap();
    let repo_path = parent.path().join("solo");
    std::fs::create_dir_all(&repo_path).unwrap();
    git(&repo_path, &["init", "-q", "-b", "main"]);
    git(&repo_path, &["config", "user.email", "test@example.com"]);
    git(&repo_path, &["config", "user.name", "Test"]);

    std::fs::write(repo_path.join("base.txt"), "base\n").unwrap();
    git(&repo_path, &["add", "."]);
    git(&repo_path, &["commit", "-q", "-m", "base"]);

    // Two bare remotes; origin carries main, upstream is registered but empty.
    let origin = parent.path().join("solo-origin.git");
    let upstream = parent.path().join("solo-upstream.git");
    git(
        &repo_path,
        &["init", "--bare", "-b", "main", origin.to_str().unwrap()],
    );
    git(
        &repo_path,
        &["remote", "add", "origin", origin.to_str().unwrap()],
    );
    git(&repo_path, &["push", "-q", "-u", "origin", "main"]);
    git(
        &repo_path,
        &["init", "--bare", "-b", "main", upstream.to_str().unwrap()],
    );
    git(
        &repo_path,
        &["remote", "add", "upstream", upstream.to_str().unwrap()],
    );

    // Local branch with no tracking: prefill falls back to first remote.
    git(&repo_path, &["checkout", "-q", "-b", "feature"]);
    std::fs::write(repo_path.join("feature-file.txt"), "work\n").unwrap();
    git(&repo_path, &["add", "."]);
    git(&repo_path, &["commit", "-q", "-m", "feature work"]);
    let feature_sha = head_sha(&repo_path);

    let mut h = harness(app_state(parent.path(), std::slice::from_ref(&repo_path)));
    open_push_dialog(&mut h);
    assert_eq!(
        h.state().ui.dlg.push_branch,
        "feature",
        "dialog must prefill the current branch"
    );

    // Edit the Remote field, narrow the scope, push.
    h.state_mut().ui.dlg.push_remote = "upstream".into();
    h.run();
    h.query_all_by_label("This repo")
        .last()
        .unwrap()
        .clone()
        .click();
    h.run();
    dialog_push_button(&h).click();
    h.run();

    assert!(
        wait_until(15_000, || {
            bare_ref(&upstream, "refs/heads/feature").as_deref() == Some(feature_sha.as_str())
        }),
        "the edited Remote field must drive the narrowed push target"
    );
    assert!(
        bare_ref(&origin, "refs/heads/feature").is_none(),
        "origin must not receive a push aimed at the edited remote"
    );
}

#[test]
fn per_root_failure_is_surfaced_while_other_roots_succeed() {
    let parent = tempfile::tempdir().unwrap();
    let alpha = repo_ahead_of_origin(parent.path(), "alpha");
    let beta = repo_ahead_of_origin(parent.path(), "beta");
    // Break beta's remote after setup so its config still names it but the
    // target directory is gone — its push must fail while alpha's succeeds.
    std::fs::remove_dir_all(&beta.remote).unwrap();

    let mut h = harness(app_state(
        parent.path(),
        &[alpha.path.clone(), beta.path.clone()],
    ));
    open_push_dialog(&mut h);

    dialog_push_button(&h).click();
    h.run();

    let alpha_tip = head_sha(&alpha.path);
    assert!(
        wait_until(15_000, || {
            bare_ref(&alpha.remote, "refs/heads/main").as_deref() == Some(alpha_tip.as_str())
        }),
        "the healthy root must still be pushed by the batch"
    );

    let mut surfaced = false;
    for _ in 0..40 {
        if let Some(toast) = toast_galley(&h) {
            assert!(
                toast.contains("Push"),
                "expected a failure toast, got: {toast}"
            );
            assert!(
                toast.contains("beta"),
                "failure toast must name the failing root, got: {toast}"
            );
            surfaced = true;
            break;
        }
        h.run();
        std::thread::sleep(Duration::from_millis(25));
    }
    assert!(surfaced, "per-root failure must surface in the op toast");
}

// ------------------------------------------------------- issue #21: safety --

/// A real CLI engine behind a recording wrapper, plus the settings clone to
/// hand to [`app_state_with`].
fn recording_engine(settings: VcsSettings) -> (Arc<RecordingExecutor>, VcsSettings) {
    let cli: Arc<dyn GitExecutor> = Arc::new(turbogit_engine::cli::CliExecutor {
        settings: settings.clone(),
    });
    let rec = Arc::new(RecordingExecutor::new(cli));
    (rec, settings)
}

#[test]
fn preview_runs_real_dry_run_and_paints_report_verbatim() {
    let parent = tempfile::tempdir().unwrap();
    let solo = repo_ahead_of_origin(parent.path(), "solo");

    let (rec, settings) = recording_engine(VcsSettings::default());
    // Expected VERBATIM report, captured straight from the engine seam before
    // the UI runs (dry-run is non-mutating, so the second invocation inside
    // the dialog must produce byte-identical output).
    let expected = rec
        .inner
        .push_dry_run(&solo.path, "origin", "main", false)
        .expect("dry-run succeeds when ahead of origin");
    assert!(expected.contains("main -> main"));

    let dyn_exec: Arc<dyn GitExecutor> = rec.clone();
    let mut h = harness(app_state_with(
        parent.path(),
        std::slice::from_ref(&solo.path),
        dyn_exec,
        settings,
    ));
    open_push_dialog(&mut h);

    h.get_by_label("Preview dry-run").click();
    h.run();

    // The ENTIRE git report is painted verbatim (single galley substring).
    let texts = painted_text(&h);
    assert!(
        texts.iter().any(|t| t.contains(expected.trim_end())),
        "verbatim dry-run report not painted;\nexpected:\n{expected}\n\npainted:\n{texts:#?}"
    );
    assert_painted(&h, "Dry-run report (verbatim):");

    // REAL dry-run: the remote ref is provably untouched.
    let c1 = solo.shas[0].clone();
    assert_eq!(
        bare_ref(&solo.remote, "refs/heads/main").as_deref(),
        Some(c1.as_str()),
        "preview must not mutate the remote"
    );

    // Flag selection asserted at the executor boundary.
    assert!(
        rec.contains_dry_run("origin", "main", false),
        "expected PushDryRun {{ origin, main, force: false }}, got: {:?}",
        rec.recorded()
    );
}

#[test]
fn preview_shows_rejection_verbatim_when_diverged() {
    let parent = tempfile::tempdir().unwrap();
    let (solo, d1) = repo_diverged_from_origin(parent.path(), "solo");

    let (rec, settings) = recording_engine(VcsSettings::default());
    let err = rec
        .inner
        .push_dry_run(&solo.path, "origin", "main", false)
        .expect_err("diverged push must be rejected");
    let expected = match &err {
        TgError::Cli { stderr, .. } => stderr.clone(),
        other => panic!("expected TgError::Cli, got: {other:?}"),
    };
    assert!(expected.contains("[rejected]"));
    assert!(expected.contains("(non-fast-forward)"));

    let dyn_exec: Arc<dyn GitExecutor> = rec.clone();
    let mut h = harness(app_state_with(
        parent.path(),
        std::slice::from_ref(&solo.path),
        dyn_exec,
        settings,
    ));
    open_push_dialog(&mut h);

    h.get_by_label("Preview dry-run").click();
    h.run();

    // Rejected output renders VERBATIM, distinctly from the success case.
    let texts = painted_text(&h);
    assert!(
        texts.iter().any(|t| t.contains(expected.trim_end())),
        "verbatim rejection output not painted;\nexpected:\n{expected}\n\npainted:\n{texts:#?}"
    );
    assert_painted(&h, "Push rejected by git:");
    assert_not_painted(&h, "Dry-run report (verbatim):");

    // Still non-mutating: the remote tip remains the divergent d1 commit.
    assert_eq!(
        bare_ref(&solo.remote, "refs/heads/main").as_deref(),
        Some(d1.as_str()),
        "rejected preview must not mutate the remote"
    );
}

#[test]
fn force_acknowledgment_switches_push_to_force_with_lease_at_boundary() {
    let parent = tempfile::tempdir().unwrap();
    // Clear the default protected patterns so 'main' may be force-pushed
    // here; the blocking behavior has its own dedicated test below.
    let mut settings = VcsSettings::default();
    settings.protected_branch_patterns.clear();

    // Phase 1: checking the acknowledgment box sends force=true downstream.
    let ack = repo_ahead_of_origin(parent.path(), "ack");
    let (rec, settings) = recording_engine(settings);
    let dyn_exec: Arc<dyn GitExecutor> = rec.clone();
    let mut h = harness(app_state_with(
        parent.path(),
        std::slice::from_ref(&ack.path),
        dyn_exec,
        settings.clone(),
    ));
    open_push_dialog(&mut h);

    h.get_by_label("Force push (--force-with-lease)").click();
    h.run();
    h.query_all_by_label("This repo")
        .last()
        .unwrap()
        .clone()
        .click();
    h.run();
    dialog_push_button(&h).click();
    h.run();

    assert!(
        wait_until(15_000, || rec.contains_push("origin", "main", true)),
        "acknowledged force push must reach the boundary as force=true, got: {:?}",
        rec.recorded()
    );
    // The real --force-with-lease push landed too (lease matched: we pushed
    // the base commit ourselves during setup). Recording precedes the actual
    // subprocess, so poll the remote rather than asserting immediately.
    let ack_tip = head_sha(&ack.path);
    assert!(
        wait_until(15_000, || {
            bare_ref(&ack.remote, "refs/heads/main").as_deref() == Some(ack_tip.as_str())
        }),
        "--force-with-lease push must update the remote"
    );

    // Phase 2: without the acknowledgment the boundary sees force=false.
    let plain = repo_ahead_of_origin(parent.path(), "plain");
    let (rec2, settings2) = recording_engine(settings);
    let dyn_exec2: Arc<dyn GitExecutor> = rec2.clone();
    let mut h2 = harness(app_state_with(
        parent.path(),
        std::slice::from_ref(&plain.path),
        dyn_exec2,
        settings2,
    ));
    open_push_dialog(&mut h2);

    h2.query_all_by_label("This repo")
        .last()
        .unwrap()
        .clone()
        .click();
    h2.run();
    dialog_push_button(&h2).click();
    h2.run();

    assert!(
        wait_until(15_000, || rec2.contains_push("origin", "main", false)),
        "plain push must reach the boundary as force=false, got: {:?}",
        rec2.recorded()
    );
    assert!(
        !rec2.contains_push("origin", "main", true),
        "unchecked acknowledgment must never send force=true"
    );
}

#[test]
fn protected_branch_force_push_is_blocked_in_dialog_not_downgraded() {
    let parent = tempfile::tempdir().unwrap();
    let guarded = repo_ahead_of_origin(parent.path(), "guarded");
    // Default settings protect 'main'; the Branch field prefills to 'main'.
    let (rec, settings) = recording_engine(VcsSettings::default());
    let dyn_exec: Arc<dyn GitExecutor> = rec.clone();
    let mut h = harness(app_state_with(
        parent.path(),
        std::slice::from_ref(&guarded.path),
        dyn_exec,
        settings,
    ));
    open_push_dialog(&mut h);

    // Acknowledge force against the protected branch and narrow the scope so
    // the exact Remote/Branch fields drive execution…
    h.get_by_label("Force push (--force-with-lease)").click();
    h.run();
    h.query_all_by_label("This repo")
        .last()
        .unwrap()
        .clone()
        .click();
    h.run();

    // …the block surfaces IN-DIALOG…
    assert_painted(&h, "is protected");
    assert_painted(&h, "force-push blocked");

    // …and clicking Push neither dispatches anything nor closes the dialog.
    dialog_push_button(&h).click();
    h.run();
    std::thread::sleep(Duration::from_millis(400));
    h.run();
    assert!(
        rec.recorded().is_empty(),
        "blocked force-push must never reach the engine, got: {:?}",
        rec.recorded()
    );
    assert_eq!(
        h.state().ui.dialog,
        Some(Dialog::Push),
        "a blocked push keeps the dialog open"
    );
    let c3 = guarded.shas[2].clone();
    assert_ne!(
        bare_ref(&guarded.remote, "refs/heads/main").as_deref(),
        Some(c3.as_str()),
        "blocked force-push must leave the remote untouched"
    );

    // Keyed off the EXACT Branch field: retargeting an unprotected branch
    // lifts the block, and the executed push KEEPS force=true (no silent
    // downgrade to a regular push).
    h.state_mut().ui.dlg.push_branch = "feature".into();
    h.run();
    assert_not_painted(&h, "force-push blocked");

    dialog_push_button(&h).click();
    h.run();
    assert!(
        wait_until(15_000, || rec.contains_push("origin", "feature", true)),
        "unprotected target must execute with force=true at the boundary, got: {:?}",
        rec.recorded()
    );
}

#[test]
fn push_footer_keeps_action_order_minimum_targets_and_shared_divider() {
    let parent = tempfile::tempdir().unwrap();
    let repo = repo_ahead_of_origin(parent.path(), "footer");
    let mut h = harness(app_state(parent.path(), std::slice::from_ref(&repo.path)));
    open_push_dialog(&mut h);

    let cancel = h
        .query_all_by_label("Cancel")
        .last()
        .expect("Cancel button");
    let preview = h
        .query_all_by_label("Preview dry-run")
        .next()
        .expect("Preview button");
    let push = dialog_push_button(&h);
    assert!(cancel.rect().left() < preview.rect().left());
    assert!(preview.rect().left() < push.rect().left());
    for button in [&cancel, &preview, &push] {
        assert!(
            button.rect().height() >= 28.0,
            "minimum action target: {:?}",
            button.rect()
        );
    }

    let footer_top = preview.rect().top();
    assert!(
        filled_rects(&h)
            .into_iter()
            .any(|(rect, fill)| fill == Palette::LINE
                && (rect.height() - 1.0).abs() < 0.01
                && rect.top() <= footer_top),
        "the shared footer divider must sit above the actions"
    );
}

// ------------------------------------------ issue: severity vocabulary (C2) --

/// The ink of the painted galley whose text contains `needle`; the actual
/// visible severity treatment, not a token-name assertion.
fn painted_ink_for(h: &Harness<'_, AppState>, needle: &str) -> Option<egui::Color32> {
    painted_galleys(h)
        .into_iter()
        .find(|g| g.text.contains(needle))
        .map(|g| g.color)
}

/// C2: push messages use the shared semantic severity inks — warnings in
/// STATE_WARNING, blocking errors in STATE_ERROR, guidance in STATE_INFO —
/// through the actual dialog consumers, never raw severity colors.
#[test]
fn push_severity_messages_use_the_shared_semantic_inks() {
    let parent = tempfile::tempdir().unwrap();
    let repo = repo_ahead_of_origin(parent.path(), "sev");
    let settings = VcsSettings {
        protected_branch_patterns: vec!["main".to_string()],
        ..VcsSettings::default()
    };
    let (rec, settings) = recording_engine(settings);
    let dyn_exec: Arc<dyn GitExecutor> = rec.clone();
    let mut h = harness(app_state_with(
        parent.path(),
        std::slice::from_ref(&repo.path),
        dyn_exec,
        settings,
    ));
    open_push_dialog(&mut h);

    // Blocking error + informational guidance share the semantic inks.
    h.get_by_label("Force push (--force-with-lease)").click();
    h.get_by_label("Set upstream (--set-upstream)").click();
    h.run();
    h.query_all_by_label("This repo")
        .last()
        .unwrap()
        .clone()
        .click();
    h.run();

    assert_eq!(
        painted_ink_for(&h, "force-push blocked"),
        Some(Palette::STATE_ERROR),
        "protected-branch block must render in the shared error ink"
    );
    assert_eq!(
        painted_ink_for(&h, "upstream will be set"),
        Some(Palette::STATE_INFO),
        "upstream guidance must render in the shared informational ink"
    );

    // Nonblocking force-push warning: retarget an unprotected branch so the
    // warning (not the block) is the visible treatment.
    h.state_mut().ui.dlg.push_branch = "feature".into();
    h.run();
    assert_eq!(
        painted_ink_for(&h, "Force push rewrites"),
        Some(Palette::STATE_WARNING),
        "force-push warning must render in the shared warning ink"
    );

    // Push-subset guidance ("All commits will be pushed…") is a warning too.
    let snapshot = h.state().ui.dlg.push_outgoing.clone().expect("snapshot");
    let commits = snapshot[0].commits.as_ref().expect("commits");
    let older = commits[1].id.clone();
    h.state_mut().ui.dlg.push_selected_commits = vec![older.clone()];
    h.run();
    assert_eq!(
        painted_ink_for(&h, "commits will be pushed"),
        Some(Palette::STATE_WARNING),
        "subset guidance must render in the shared warning ink"
    );
}

// ------------------------------------------- issue #24: per-commit selection --

/// All commits in the outgoing list are pre-selected when the dialog opens
/// (the safe fallback when no commit has been unchecked).
#[test]
fn outgoing_commits_open_with_every_commit_selected() {
    let parent = tempfile::tempdir().unwrap();
    let solo = repo_ahead_of_origin(parent.path(), "solo");

    let mut h = harness(app_state(parent.path(), std::slice::from_ref(&solo.path)));
    open_push_dialog(&mut h);

    let selected = h.state().ui.dlg.push_selected_commits.clone();
    assert_eq!(
        selected.len(),
        2,
        "default selection covers every commit listed in the outgoing snapshot"
    );
    let snapshot = h
        .state()
        .ui
        .dlg
        .push_outgoing
        .clone()
        .expect("snapshot built");
    let outgoing: Vec<String> = snapshot[0]
        .commits
        .as_ref()
        .expect("commits")
        .iter()
        .map(|c| c.id.clone())
        .collect();
    for cid in &outgoing {
        assert!(
            selected.contains(cid),
            "every outgoing commit must be selected by default; missing {cid}"
        );
    }
}

/// Every outgoing commit row paints a checkbox and a "N selected of M"
/// counter appears next to the list; unchecking one updates both.
#[test]
fn commit_rows_paint_checkboxes_and_a_selection_counter() {
    use egui::accesskit::Role;

    let parent = tempfile::tempdir().unwrap();
    let solo = repo_ahead_of_origin(parent.path(), "solo");

    let mut h = harness(app_state(parent.path(), std::slice::from_ref(&solo.path)));
    open_push_dialog(&mut h);

    let snapshot = h.state().ui.dlg.push_outgoing.clone().expect("snapshot");
    let commits = snapshot[0].commits.as_ref().expect("commits");
    let subject = commits[0].message.lines().next().unwrap().to_string();

    // Every commit paints a checkbox the kittest can address by role.
    assert!(
        h.get_all_by_role(Role::CheckBox)
            .any(|n| n.accesskit_node().label() == Some(subject.clone())),
        "the first outgoing commit must paint as a checkbox row"
    );

    // Default state: full selection, counter reflects that.
    assert_painted(&h, "2 selected of 2");

    // Unchecking the older commit removes it from the selection and updates
    // the counter to "1 selected of 2".
    h.get_by_role_and_label(Role::CheckBox, &subject).click();
    h.run();
    assert_painted(&h, "1 selected of 2");
    let selected = h.state().ui.dlg.push_selected_commits.clone();
    assert_eq!(
        selected.len(),
        1,
        "toggling the checkbox must update selection"
    );
    assert!(
        !selected.contains(&commits[0].id),
        "the unchecked commit is removed"
    );
    assert!(
        selected.contains(&commits[1].id),
        "the other commit stays selected"
    );

    // Re-checking restores full selection.
    h.get_by_role_and_label(Role::CheckBox, &subject).click();
    h.run();
    assert_painted(&h, "2 selected of 2");
}

/// When the user unchecks an older commit but keeps the newer one selected,
/// only the newest commit is pushed (a suffix of the outgoing list). The
/// recorded `Push` carries the oldest selected SHA so the engine forwards
/// only that range to git.
#[test]
fn suffix_selection_pushes_only_the_selected_newest_commit() {
    let parent = tempfile::tempdir().unwrap();
    let solo = repo_ahead_of_origin(parent.path(), "solo");

    let (rec, settings) = recording_engine(VcsSettings::default());
    let dyn_exec: Arc<dyn GitExecutor> = rec.clone();
    let mut h = harness(app_state_with(
        parent.path(),
        std::slice::from_ref(&solo.path),
        dyn_exec,
        settings,
    ));
    open_push_dialog(&mut h);

    let snapshot = h.state().ui.dlg.push_outgoing.clone().expect("snapshot");
    let commits = snapshot[0].commits.as_ref().expect("commits");
    let older = commits[1].id.clone(); // c2: first committed / oldest ahead
    let newer = commits[0].id.clone(); // c3: newest

    // Drop the older commit (c2) so only c3 stays. The newest sits at
    // index 0 because outgoing commits are listed newest-first.
    h.state_mut().ui.dlg.push_selected_commits = vec![newer.clone()];
    h.run();
    assert_painted(&h, "1 selected of 2");

    // Narrow the dialog to "This repo" scope so it executes the push
    // synchronously against the selected root instead of batching.

    h.query_all_by_label("This repo")
        .last()
        .unwrap()
        .clone()
        .click();
    h.run();
    dialog_push_button(&h).click();
    h.run();

    assert!(
        wait_until(15_000, || {
            rec.contains_push_selected("origin", "main", false, Some(&newer))
        }),
        "subset push must carry the oldest selected SHA at the boundary; got: {:?}",
        rec.recorded()
    );
    let older_short = &older[..7];
    let _ = older_short;
}

/// When the user unchecks a NEWER commit but keeps an OLDER one, the
/// selection is NOT a suffix of the outgoing list. The dialog must
/// explain this fallback and still push the FULL outgoing list, never a
/// subset.
#[test]
fn non_suffix_selection_falls_back_to_full_push_with_explanation() {
    let parent = tempfile::tempdir().unwrap();
    let solo = repo_ahead_of_origin(parent.path(), "solo");

    let (rec, settings) = recording_engine(VcsSettings::default());
    let dyn_exec: Arc<dyn GitExecutor> = rec.clone();
    let mut h = harness(app_state_with(
        parent.path(),
        std::slice::from_ref(&solo.path),
        dyn_exec,
        settings,
    ));
    open_push_dialog(&mut h);

    let snapshot = h.state().ui.dlg.push_outgoing.clone().expect("snapshot");
    let commits = snapshot[0].commits.as_ref().expect("commits");
    // Outgoing is newest-first; commits[0] is the newest (c3), commits[1]
    // is the older one (c2). Drop the NEWER commit while keeping the
    // older one — the selection is no longer a suffix.
    let older = commits[1].id.clone();
    h.state_mut().ui.dlg.push_selected_commits = vec![older.clone()];
    h.run();

    // The dialog explains WHY this falls back: an older unchecked
    // ancestor is needed by the kept newer commits (actually the inverse
    // — the kept older commit is fine, but the unset newer one is older
    // than the kept older one. Either way, no proper subset is
    // expressible).
    assert_painted(&h, "all");
    assert_painted(&h, "commits will be pushed");

    // Narrow the scope and execute.
    h.query_all_by_label("This repo")
        .last()
        .unwrap()
        .clone()
        .click();
    h.run();
    dialog_push_button(&h).click();
    h.run();

    // The push reaches the boundary as a full push (selected_oldest
    // None), not a subset.
    assert!(
        wait_until(15_000, || {
            rec.contains_push_selected("origin", "main", false, None)
        }),
        "non-suffix selection must fall back to a full push at the boundary; got: {:?}",
        rec.recorded()
    );
}

/// Toggling the "Push tags" checkbox sends `tags=true` to the executor
/// boundary (issue #24). The flag is independent of force / selection.
#[test]
fn push_tags_checkbox_propagates_to_engine_boundary() {
    let parent = tempfile::tempdir().unwrap();
    let solo = repo_ahead_of_origin(parent.path(), "solo");

    let (rec, settings) = recording_engine(VcsSettings::default());
    let dyn_exec: Arc<dyn GitExecutor> = rec.clone();
    let mut h = harness(app_state_with(
        parent.path(),
        std::slice::from_ref(&solo.path),
        dyn_exec,
        settings,
    ));
    open_push_dialog(&mut h);

    // The checkbox is rendered next to the other options.
    assert_painted(&h, "Push tags");

    h.get_by_label("Push tags").click();
    h.run();
    h.query_all_by_label("This repo")
        .last()
        .unwrap()
        .clone()
        .click();
    h.run();
    dialog_push_button(&h).click();
    h.run();

    assert!(
        wait_until(15_000, || {
            rec.recorded().iter().any(|c| {
                matches!(
                    c,
                    test_support::RecordedCall::Push {
                        remote,
                        branch,
                        tags: true,
                        ..
                    } if remote == "origin" && branch == "main"
                )
            })
        }),
        "Push tags must reach the boundary as tags=true; got: {:?}",
        rec.recorded()
    );
}

/// Toggling "Skip pre-push hooks" sends `no_verify=true` to the engine
/// boundary (issue #24).
#[test]
fn skip_pre_push_hooks_propagates_to_engine_boundary() {
    let parent = tempfile::tempdir().unwrap();
    let solo = repo_ahead_of_origin(parent.path(), "solo");

    let (rec, settings) = recording_engine(VcsSettings::default());
    let dyn_exec: Arc<dyn GitExecutor> = rec.clone();
    let mut h = harness(app_state_with(
        parent.path(),
        std::slice::from_ref(&solo.path),
        dyn_exec,
        settings,
    ));
    open_push_dialog(&mut h);

    h.get_by_label("Skip pre-push hooks").click();
    h.run();
    h.query_all_by_label("This repo")
        .last()
        .unwrap()
        .clone()
        .click();
    h.run();
    dialog_push_button(&h).click();
    h.run();

    assert!(
        wait_until(15_000, || {
            rec.recorded().iter().any(|c| {
                matches!(
                    c,
                    test_support::RecordedCall::Push {
                        remote,
                        branch,
                        no_verify: true,
                        ..
                    } if remote == "origin" && branch == "main"
                )
            })
        }),
        "Skip pre-push hooks must reach the boundary as no_verify=true; got: {:?}",
        rec.recorded()
    );
}

/// Toggling "Set upstream" sends `set_upstream=true` to the engine
/// boundary AND paints the "upstream will be set" hint (issue #24).
#[test]
fn set_upstream_propagates_and_paints_hint() {
    let parent = tempfile::tempdir().unwrap();
    let solo = repo_ahead_of_origin(parent.path(), "solo");

    let (rec, settings) = recording_engine(VcsSettings::default());
    let dyn_exec: Arc<dyn GitExecutor> = rec.clone();
    let mut h = harness(app_state_with(
        parent.path(),
        std::slice::from_ref(&solo.path),
        dyn_exec,
        settings,
    ));
    open_push_dialog(&mut h);

    // The hint is hidden until the checkbox is on.
    assert_not_painted(&h, "upstream will be set");

    h.get_by_label("Set upstream (--set-upstream)").click();
    h.run();
    assert_painted(&h, "upstream will be set");

    h.query_all_by_label("This repo")
        .last()
        .unwrap()
        .clone()
        .click();
    h.run();
    dialog_push_button(&h).click();
    h.run();

    assert!(
        wait_until(15_000, || {
            rec.recorded().iter().any(|c| {
                matches!(
                    c,
                    test_support::RecordedCall::Push {
                        remote,
                        branch,
                        set_upstream: true,
                        ..
                    } if remote == "origin" && branch == "main"
                )
            })
        }),
        "Set upstream must reach the boundary as set_upstream=true; got: {:?}",
        rec.recorded()
    );
}

/// Force-pushing to a protected branch stays BLOCKED even when the new
/// issue-#24 options (Push tags / Skip pre-push hooks / Set upstream) are
/// checked — the engine must never see the push.
#[test]
fn protected_branch_block_survives_new_push_options() {
    let parent = tempfile::tempdir().unwrap();
    let guarded = repo_ahead_of_origin(parent.path(), "guarded");
    let (rec, settings) = recording_engine(VcsSettings::default());
    let dyn_exec: Arc<dyn GitExecutor> = rec.clone();
    let mut h = harness(app_state_with(
        parent.path(),
        std::slice::from_ref(&guarded.path),
        dyn_exec,
        settings,
    ));
    open_push_dialog(&mut h);

    h.get_by_label("Force push (--force-with-lease)").click();
    h.get_by_label("Push tags").click();
    h.get_by_label("Skip pre-push hooks").click();
    h.get_by_label("Set upstream (--set-upstream)").click();
    h.query_all_by_label("This repo")
        .last()
        .unwrap()
        .clone()
        .click();
    h.run();

    // The block surfaces in-dialog — nothing reaches the engine.
    assert_painted(&h, "is protected");
    assert_painted(&h, "force-push blocked");

    dialog_push_button(&h).click();
    h.run();
    std::thread::sleep(Duration::from_millis(400));
    h.run();

    assert!(
        rec.recorded().is_empty(),
        "blocked push with extra options must never reach the engine; got: {:?}",
        rec.recorded()
    );
    assert_eq!(
        h.state().ui.dialog,
        Some(Dialog::Push),
        "the dialog must stay open while the block is in force"
    );
}

// ----------------------------------------------- issue #25: PUSH SCOPE / banner --

use turbogit_services::sync_service::PushScope;

/// The PUSH SCOPE segmented control (screen 10) renders the four variants.
/// The default scope is `All` and the labels name the resolved counts so
/// the user sees what each segment will cover.
#[test]
fn push_scope_segmented_control_lists_all_four_variants() {
    let parent = tempfile::tempdir().unwrap();
    let alpha = repo_ahead_of_origin(parent.path(), "alpha");
    let beta = repo_ahead_of_origin(parent.path(), "beta");
    let gamma = repo_ahead_of_origin(parent.path(), "gamma");

    let mut h = harness(app_state(
        parent.path(),
        &[alpha.path.clone(), beta.path.clone(), gamma.path.clone()],
    ));
    open_push_dialog(&mut h);

    assert_painted(&h, "PUSH SCOPE");
    assert_painted(&h, "This repo");
    // No selection yet → "Selected 0".
    assert_painted(&h, "Selected 0");
    assert_painted(&h, "Project subtree");
    assert_painted(&h, "All 3");
    assert_eq!(h.state().ui.dlg.push_scope, PushScope::All);
}

/// When `Selection` is chosen, the executed push targets ONLY the
/// workspace tree's checked roots — unchecked ones must NOT be pushed.
#[test]
fn push_scope_selection_pushes_only_checked_roots() {
    use std::collections::HashSet;
    use turbogit_domain::model::RootId;

    let parent = tempfile::tempdir().unwrap();
    let alpha = repo_ahead_of_origin(parent.path(), "alpha");
    let beta = repo_ahead_of_origin(parent.path(), "beta");
    let gamma = repo_ahead_of_origin(parent.path(), "gamma");

    let (rec, settings) = recording_engine(VcsSettings::default());
    let dyn_exec: Arc<dyn GitExecutor> = rec.clone();
    let mut h = harness(app_state_with(
        parent.path(),
        &[alpha.path.clone(), beta.path.clone(), gamma.path.clone()],
        dyn_exec,
        settings,
    ));
    let beta_id = RootId(beta.path.clone().into());
    h.state_mut().ui.repo_selection = HashSet::from([beta_id]);
    h.state_mut().ui.dlg.push_scope = PushScope::Selection;
    open_push_dialog(&mut h);

    dialog_push_button(&h).click();
    h.run();
    assert!(
        wait_until(15_000, || {
            rec.recorded()
                .iter()
                .any(|c| matches!(c, test_support::RecordedCall::Push { .. }))
        }),
        "scope=Selection must dispatch at least one push; got: {:?}",
        rec.recorded()
    );
    let beta_pushes = rec
        .recorded()
        .iter()
        .filter(
            |c| matches!(c, test_support::RecordedCall::Push { root, .. } if root == &beta.path),
        )
        .count();
    let alpha_pushes = rec
        .recorded()
        .iter()
        .filter(
            |c| matches!(c, test_support::RecordedCall::Push { root, .. } if root == &alpha.path),
        )
        .count();
    assert_eq!(beta_pushes, 1, "selected beta must be pushed exactly once");
    assert_eq!(alpha_pushes, 0, "unselected alpha must NOT be pushed");
}

/// When the scope contains roots on a protected branch, the dialog paints
/// a remediation banner naming those repos and the protected branch (the
/// patterns join with `|`), instead of blocking the push outright.
#[test]
fn protected_branch_banner_names_protected_repos_in_scope() {
    let parent = tempfile::tempdir().unwrap();
    let alpha = repo_ahead_of_origin(parent.path(), "alpha"); // tracks main
    let feature_only = repo_ahead_of_origin(parent.path(), "feature_only"); // tracks main

    let (rec, settings) = recording_engine(VcsSettings::default());
    let dyn_exec: Arc<dyn GitExecutor> = rec.clone();
    let mut h = harness(app_state_with(
        parent.path(),
        &[alpha.path.clone(), feature_only.path.clone()],
        dyn_exec,
        settings,
    ));
    open_push_dialog(&mut h);

    assert_painted(&h, "Protected branch in scope");
    assert_painted(&h, "alpha");
    assert_painted(&h, "feature_only");
    assert_painted(&h, "main");
}

/// When the scope contains BOTH protected and unprotected roots, the
/// remediation banner's "Remove N protected repos from scope" button
/// excludes the listed protected roots. After that exclusion, a regular
/// push goes through for the unprotected root only.
#[test]
fn remediation_button_excludes_protected_and_unprotected_push_succeeds() {
    let parent = tempfile::tempdir().unwrap();
    let alpha = repo_ahead_of_origin(parent.path(), "alpha");
    // A second repo on an UNPROTECTED branch (feature) so the scope
    // contains a mix: alpha (main, protected) + work (feature, not protected).
    let work_path = parent.path().join("work");
    std::fs::create_dir_all(&work_path).unwrap();
    git(&work_path, &["init", "-q", "-b", "main"]);
    git(&work_path, &["config", "user.email", "test@example.com"]);
    git(&work_path, &["config", "user.name", "Test"]);
    std::fs::write(work_path.join("base.txt"), "base\n").unwrap();
    git(&work_path, &["add", "."]);
    git(&work_path, &["commit", "-q", "-m", "work base"]);
    let work_remote = parent.path().join("work-remote.git");
    git(
        &work_path,
        &[
            "init",
            "--bare",
            "-b",
            "main",
            work_remote.to_str().unwrap(),
        ],
    );
    git(
        &work_path,
        &["remote", "add", "origin", work_remote.to_str().unwrap()],
    );
    git(&work_path, &["push", "-q", "-u", "origin", "main"]);
    git(&work_path, &["checkout", "-q", "-b", "feature"]);
    git(&work_path, &["push", "-q", "-u", "origin", "feature"]);
    std::fs::write(work_path.join("f.txt"), "f\n").unwrap();
    git(&work_path, &["add", "."]);
    git(&work_path, &["commit", "-q", "-m", "work feature"]);
    git(&work_path, &["checkout", "-q", "main"]);
    git(&work_path, &["checkout", "-q", "feature"]);
    std::fs::write(work_path.join("f2.txt"), "f2\n").unwrap();
    git(&work_path, &["add", "."]);
    git(&work_path, &["commit", "-q", "-m", "work feature 2"]);
    let (rec, settings) = recording_engine(VcsSettings::default());
    let dyn_exec: Arc<dyn GitExecutor> = rec.clone();
    let mut h = harness(app_state_with(
        parent.path(),
        &[alpha.path.clone(), work_path.clone()],
        dyn_exec,
        settings,
    ));
    open_push_dialog(&mut h);

    // Banner shows the remediation action naming alpha (the only protected root).
    assert_painted(&h, "Protected branch in scope");
    h.get_by_label("Remove 1 protected repo from scope").click();
    h.run();

    // alpha excluded, work NOT excluded.
    let excluded = &h.state().ui.dlg.push_scope_excluded;
    assert!(
        excluded.iter().any(|id| id.0.to_path_buf() == alpha.path),
        "alpha (protected) must be excluded"
    );
    assert!(
        excluded.iter().all(|id| id.0.to_path_buf() != work_path),
        "work (unprotected) must NOT be excluded"
    );

    // Now push — work is in scope and not protected, so the recording
    // executor records exactly one Push for work_path.
    dialog_push_button(&h).click();
    h.run();
    assert!(
        wait_until(15_000, || {
            rec.recorded()
                .iter()
                .any(|c| matches!(c, test_support::RecordedCall::Push { root, .. } if root == &work_path))
        }),
        "work (unprotected) must reach the engine after remediation; got: {:?}",
        rec.recorded()
    );
    let alpha_pushes = rec
        .recorded()
        .iter()
        .filter(
            |c| matches!(c, test_support::RecordedCall::Push { root, .. } if root == &alpha.path),
        )
        .count();
    assert_eq!(alpha_pushes, 0, "alpha must stay excluded from the push");
}

/// The action button states the resolved scope (issue #25): "Push 4 commits
/// to 3 repos" — not a bare "Push" — so the user sees what they are about
/// to push before clicking.
#[test]
fn push_button_states_the_resolved_scope() {
    let parent = tempfile::tempdir().unwrap();
    let alpha = repo_ahead_of_origin(parent.path(), "alpha");
    let beta = repo_ahead_of_origin(parent.path(), "beta");

    let mut h = harness(app_state(
        parent.path(),
        &[alpha.path.clone(), beta.path.clone()],
    ));
    open_push_dialog(&mut h);

    // Two roots × 2 commits ahead each = 4 commits, 2 repos.
    assert_painted(&h, "Push 4 commits to 2 repos");
}

// --- rejection classes -----------------------------------------------------

/// `repo_ahead_of_origin` plus divergence, WITHOUT the follow-up fetch: the
/// remote moved while the repo's remote-tracking ref still names the old tip.
/// That is exactly a stale force-with-lease — the push (not the lease) would
/// otherwise overwrite, so git refuses with `(stale info)`.
fn repo_with_stale_lease(parent: &Path, name: &str) -> Repo {
    let repo = repo_ahead_of_origin(parent, name);
    let other = parent.join(format!("{name}-other"));
    git(
        parent,
        &[
            "clone",
            repo.remote.to_str().unwrap(),
            other.to_str().unwrap(),
        ],
    );
    git(&other, &["checkout", "main"]);
    git(&other, &["config", "user.email", "test@example.com"]);
    git(&other, &["config", "user.name", "Test"]);
    std::fs::write(other.join("divergent.txt"), "d1\n").unwrap();
    git(&other, &["add", "."]);
    git(&other, &["commit", "-q", "-m", "divergent"]);
    git(&other, &["push", "-q", "origin", "main"]);
    repo
}

/// Poll until `needle` is painted somewhere (worker threads settle
/// asynchronously; every poll pumps a frame so events drain).
fn wait_for_painted(h: &mut Harness<'_, AppState>, needle: &str, ms: u64) -> bool {
    let deadline = Instant::now() + Duration::from_millis(ms);
    loop {
        h.run();
        if painted_text(h).iter().any(|t| t.contains(needle)) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// A force-with-lease rejection is its own class: the painted notification
/// carries the lease wording and NOT the ordinary rejected-by-remote wording.
/// A single shared string cannot pass this — the classification must exist.
#[test]
fn lease_rejection_paints_lease_wording_not_remote_wording() {
    let parent = tempfile::tempdir().unwrap();
    let repo = repo_with_stale_lease(parent.path(), "alpha");
    // Force push is refused before git for protected branches, and the
    // fixture's branch is `main` — clear the patterns so the push runs.
    let settings = VcsSettings {
        protected_branch_patterns: Vec::new(),
        ..VcsSettings::default()
    };
    let (rec, settings) = recording_engine(settings);
    let dyn_exec: Arc<dyn GitExecutor> = rec.clone();
    let mut h = harness(app_state_with(
        parent.path(),
        std::slice::from_ref(&repo.path),
        dyn_exec,
        settings,
    ));
    open_push_dialog(&mut h);

    h.get_by_label("Force push (--force-with-lease)").click();
    h.run();
    dialog_push_button(&h).click();

    assert!(
        wait_for_painted(&mut h, "Force-with-lease push", 20_000),
        "the lease rejection must paint the lease-specific wording; painted: {:?}",
        painted_text(&h)
    );
    assert_painted(&h, "the lease, not the push, is stale");
    assert_not_painted(&h, "rejected by the remote");
    assert!(
        rec.contains_push("origin", "main", true),
        "the force flag must reach the engine, got: {:?}",
        rec.recorded()
    );
}

// ------------------ inline `Define remote` and the named target states ------

/// A temp repo on `main` with two commits and **no remote configured at all** —
/// the case the panel answers with a link rather than a field.
fn repo_without_remote(parent: &Path, name: &str) -> PathBuf {
    let path = parent.join(name);
    std::fs::create_dir_all(&path).unwrap();
    git(&path, &["init", "-q", "-b", "main"]);
    git(&path, &["config", "user.email", "test@example.com"]);
    git(&path, &["config", "user.name", "Test"]);
    for (file, message) in [("a.txt", "{name} first"), ("b.txt", "{name} second")] {
        std::fs::write(path.join(file), "x\n").unwrap();
        git(&path, &["add", "."]);
        git(
            &path,
            &["commit", "-q", "-m", &message.replace("{name}", name)],
        );
    }
    path
}

/// A `git init` with no commit and no remote.
fn repo_with_no_commits(parent: &Path, name: &str) -> PathBuf {
    let path = parent.join(name);
    std::fs::create_dir_all(&path).unwrap();
    git(&path, &["init", "-q", "-b", "main"]);
    path
}

/// The centre-line y of the row painting the galley whose text is EXACTLY
/// `text`, or `None` when nothing paints it.
///
/// Exact because `assert_painted` matches by substring: `New & Upstream`
/// contains `New`, `New Branch…` contains `New`, and a frame full of branch
/// names contains `origin`. Substring matching here would pass for labels that
/// are not on the row being asked about.
fn row_y(h: &Harness<'_, AppState>, text: &str) -> Option<f32> {
    painted_galleys(h)
        .into_iter()
        .find(|g| g.text == text)
        .map(|g| g.rect.center().y)
}

/// The target-state name the panel paints: the exact galley between the
/// `Branch:` row and the `Force push (--force-with-lease)` row. The band is the
/// dialog's own target panel, so a `New` painted by the branch popup or the
/// sidebar cannot satisfy this.
fn painted_target_state(h: &Harness<'_, AppState>) -> Option<String> {
    let top = row_y(h, "Branch:")?;
    let bottom = row_y(h, "Force push (--force-with-lease)")?;
    const NAMES: [&str; 5] = [
        "New",
        "New & Upstream",
        "Set upstream",
        "Upstream",
        "Empty repository",
    ];
    painted_galleys(h)
        .into_iter()
        .find(|g| {
            NAMES.contains(&g.text.as_str())
                && g.rect.center().y > top
                && g.rect.center().y < bottom
        })
        .map(|g| g.text)
}

/// Open the VCS operations popup — the app's action surface, and the only place
/// the two push verbs appear as controls.
fn open_vcs_popup(h: &mut Harness<'_, AppState>) {
    h.state_mut().ui.vcs_popup = true;
    h.run();
}

/// Filled control-sized rects on the popup's push row. The row is located by its
/// own label because `Push` and `Push…` also paint in the palette, the branch
/// menu and the dialog footer, and the popup's chrome is a filled rect of its own.
fn push_row_rects(h: &Harness<'_, AppState>) -> Vec<(egui::Rect, egui::Color32)> {
    let y = row_y(h, "Push…").expect("the popup offers the dialog-opening verb");
    filled_rects(h)
        .into_iter()
        .filter(|(rect, _)| {
            (rect.center().y - y).abs() < 6.0 && rect.height() > 10.0 && rect.height() < 40.0
        })
        .collect()
}

/// The push control's node on the popup's push row, by position.
fn push_verb<'h>(h: &'h Harness<'_, AppState>, label: &'h str) -> Option<Node<'h>> {
    let y = row_y(h, "Push…")?;
    h.query_all_by_label(label)
        .into_iter()
        .find(|n| (n.rect().center().y - y).abs() < 6.0)
}

/// Move the open dialog onto the `ThisRepo` scope: the only scope with an
/// explicit Remote/Branch target, and so the only one that paints the target
/// panel at all.
fn use_this_repo_scope(h: &mut Harness<'_, AppState>) {
    h.state_mut().ui.dlg.push_scope = PushScope::ThisRepo;
    h.run();
}

/// The single-line text field painted on the row whose centre-line is `y`.
///
/// Matched by ROW rather than by count or by window containment: the Commit
/// window's message editor and file filter are TextInputs too, and the floating
/// dialog's rect overlaps them, so "the first field" is the commit message and
/// "the fields inside the window" is everything. Height-filtered because the
/// message editor is a tall multiline field, not a row's input.
/// Poll until `f` holds or the deadline passes, pumping a frame each poll so a
/// worker thread's completion drains into state.
fn wait_for_state(h: &mut Harness<'_, AppState>, ms: u64, f: impl Fn(&AppState) -> bool) -> bool {
    let deadline = Instant::now() + Duration::from_millis(ms);
    loop {
        h.run();
        if f(h.state()) {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// The single-line text field painted on the row whose centre-line is `y`.
///
/// Matched by ROW rather than by count or by window containment: the Commit
/// window's message editor and file filter are TextInputs too, and the floating
/// dialog's rect overlaps them, so "the first field" is the commit message.
/// Height-filtered because the message editor is a tall multiline field.
fn field_on_row<'h>(h: &'h Harness<'_, AppState>, y: f32) -> Node<'h> {
    let mut found = h
        .get_all_by_role(egui::accesskit::Role::TextInput)
        .filter(|n| n.rect().height() < 30.0 && (n.rect().center().y - y).abs() < 6.0);
    found
        .next()
        .unwrap_or_else(|| panic!("no single-line text field painted on the row at y {y}"))
}

#[test]
fn a_repo_with_no_remote_offers_define_remote_where_the_name_would_be() {
    let parent = tempfile::tempdir().unwrap();
    let path = repo_without_remote(parent.path(), "orphan");
    let mut h = harness(app_state(parent.path(), std::slice::from_ref(&path)));
    open_push_dialog(&mut h);
    use_this_repo_scope(&mut h);

    let remote_row = row_y(&h, "Remote:").expect("the panel labels its remote row");
    let link = painted_galleys(&h)
        .into_iter()
        .find(|g| g.text == "Define remote")
        .expect("`Define remote` must paint for a repository with no remote");
    // In place of the remote name: same row, to the right of the label — not a
    // disabled field with a separate button somewhere else.
    assert!(
        (link.rect.center().y - remote_row).abs() < 6.0,
        "`Define remote` must share the Remote row; row y {remote_row}, link {:?}",
        link.rect
    );
    assert!(
        link.rect.min.x > row_right_of(&h, "Remote:"),
        "the link stands where the name would be, not left of its label"
    );
    // …and no empty field is painted on that row: the row's only filled rect
    // would be a `TextEdit` background. Ignore the full-screen scrim and the
    // shell's own small marks; a field is a wide, control-height fill.
    let window_rect = h
        .get_by_role_and_label(egui::accesskit::Role::Window, "Push")
        .rect();
    assert!(
        filled_rects(&h)
            .into_iter()
            // A field is inside the panel; ignore the shell and the full-screen
            // scrim, both of which paint behind it.
            .filter(|(rect, _)| window_rect.contains_rect(*rect))
            .all(|(rect, _)| (rect.center().y - remote_row).abs() > 6.0),
        "a remote-less panel paints a link, not a field"
    );

    // The bare repository's own truth: git still knows no remote at all.
    assert_eq!(git(&path, &["remote"]).trim(), "");
}

/// The right edge of the galley painting exactly `text`.
fn row_right_of(h: &Harness<'_, AppState>, text: &str) -> f32 {
    painted_galleys(h)
        .into_iter()
        .find(|g| g.text == text)
        .map(|g| g.rect.max.x)
        .unwrap_or(0.0)
}

#[test]
fn a_repo_with_a_remote_paints_the_name_and_no_link() {
    let parent = tempfile::tempdir().unwrap();
    let repo = repo_ahead_of_origin(parent.path(), "named");
    let mut h = harness(app_state(parent.path(), std::slice::from_ref(&repo.path)));
    open_push_dialog(&mut h);
    use_this_repo_scope(&mut h);

    let remote_row = row_y(&h, "Remote:").expect("the panel labels its remote row");
    let painted = painted_galleys(&h)
        .into_iter()
        .filter(|g| (g.rect.center().y - remote_row).abs() < 6.0)
        .map(|g| g.text)
        .collect::<Vec<_>>();
    assert!(
        painted.iter().any(|t| t == "origin"),
        "the configured remote's name paints on its own row; got {painted:?}"
    );
    assert!(
        !painted.iter().any(|t| t == "Define remote"),
        "the link is the remote-less case only; got {painted:?}"
    );
}

#[test]
fn the_target_state_names_new_then_new_and_upstream() {
    let parent = tempfile::tempdir().unwrap();
    let repo = repo_ahead_of_origin(parent.path(), "naming");
    let mut h = harness(app_state(parent.path(), std::slice::from_ref(&repo.path)));
    open_push_dialog(&mut h);
    use_this_repo_scope(&mut h);

    // A branch the remote has never heard of: the push CREATES a ref.
    h.state_mut().ui.dlg.push_branch = "fresh".into();
    h.run();
    assert_eq!(
        painted_target_state(&h).as_deref(),
        Some("New"),
        "a branch absent from the remote is named `New`"
    );

    // Ticking the upstream box changes the NAME — not the name plus a suffix.
    h.get_by_label("Set upstream (--set-upstream)").click();
    h.run();
    assert_eq!(
        painted_target_state(&h).as_deref(),
        Some("New & Upstream"),
        "create-and-track is its own state, or the user cannot tell tracking was set"
    );
}

#[test]
fn a_branch_on_the_remote_is_named_as_upstream_not_new() {
    let parent = tempfile::tempdir().unwrap();
    let repo = repo_ahead_of_origin(parent.path(), "exists");
    let mut h = harness(app_state(parent.path(), std::slice::from_ref(&repo.path)));
    open_push_dialog(&mut h);
    use_this_repo_scope(&mut h);

    // The fixture pushed `main` with `-u`, so `origin/main` is a remote row and
    // the field carries that name: this push moves a ref that exists.
    assert_eq!(
        painted_target_state(&h).as_deref(),
        Some("Upstream"),
        "an existing remote branch is not `New`; painted: {:?}",
        painted_text(&h)
    );
    h.get_by_label("Set upstream (--set-upstream)").click();
    h.run();
    assert_eq!(
        painted_target_state(&h).as_deref(),
        Some("Set upstream"),
        "recording a tracking ref on an existing branch is its own state"
    );
}

#[test]
fn an_empty_repository_is_its_own_target_state_and_cannot_push() {
    let parent = tempfile::tempdir().unwrap();
    let path = repo_with_no_commits(parent.path(), "unborn");
    let mut h = harness(app_state(parent.path(), &[path]));
    open_push_dialog(&mut h);
    use_this_repo_scope(&mut h);

    assert_eq!(
        painted_target_state(&h).as_deref(),
        Some("Empty repository"),
        "a repository with no commits names itself rather than reading as a new branch"
    );
    assert!(
        painted_galleys(&h).iter().any(|g| g.text == "Cannot push"),
        "the panel says the push cannot run; painted: {:?}",
        painted_text(&h)
    );
}

#[test]
fn defining_a_remote_in_the_panel_saves_it_immediately() {
    let parent = tempfile::tempdir().unwrap();
    let path = repo_without_remote(parent.path(), "defining");
    let remote = parent.path().join("defining-remote.git");
    git(
        &path,
        &["init", "--bare", "-b", "main", remote.to_str().unwrap()],
    );

    let mut h = harness(app_state(parent.path(), std::slice::from_ref(&path)));
    open_push_dialog(&mut h);
    use_this_repo_scope(&mut h);
    let remote_row = row_y(&h, "Remote:").expect("the panel labels its remote row");

    h.get_by_label("Define remote").click();
    h.run();

    // The entry's own fields, told apart by ROW: name on the Remote row, URL
    // below it, Branch below that. Nothing here reaches into widget internals.
    // The name opens pre-filled with the conventional `origin` ON the Remote row
    // — the substitution is the point — and the URL is the one thing the panel
    // cannot know.
    let on_remote_row: Vec<String> = painted_galleys(&h)
        .into_iter()
        .filter(|g| (g.rect.center().y - remote_row).abs() < 6.0)
        .map(|g| g.text)
        .collect();
    assert!(
        on_remote_row.iter().any(|t| t == "origin"),
        "the name field arrives filled, on the row the link held; got {on_remote_row:?}"
    );
    {
        let url_row = row_y(&h, "URL:").expect("the entry labels its URL row");
        let url_field = field_on_row(&h, url_row);
        url_field.focus();
        url_field.type_text(remote.to_str().unwrap());
    }
    h.run();

    h.get_by_label("Add Remote").click();

    assert!(
        wait_for_state(&mut h, 15_000, |s| {
            s.multi
                .roots
                .iter()
                .any(|r| r.remotes.iter().any(|remote| remote.name == "origin"))
        }),
        "the saved remote must land in the snapshot the panel reads its name from"
    );
    assert_eq!(
        git(&path, &["remote"]).trim(),
        "origin",
        "the add is durable the moment it is saved — no settings dialog involved"
    );
    assert_eq!(
        git(&path, &["config", "--get", "remote.origin.url"]).trim(),
        remote.to_str().unwrap(),
        "and at the URL that was typed"
    );
    assert_eq!(
        h.state().ui.dialog,
        Some(Dialog::Push),
        "saving a remote does not close the push the user was filling in"
    );
    assert_eq!(
        h.state().ui.dlg.push_remote,
        "origin",
        "the Remote field takes the saved name, so the push targets it"
    );
    assert!(
        !h.state().ui.dlg.push_define_remote,
        "the entry closes on a saved remote"
    );
    assert!(
        !painted_galleys(&h)
            .iter()
            .any(|g| g.text == "Define remote"),
        "the link is gone once the repository has a remote"
    );
}

#[test]
fn a_rejected_remote_add_paints_the_reason_inline_and_keeps_the_panel_open() {
    let parent = tempfile::tempdir().unwrap();
    let path = repo_without_remote(parent.path(), "badname");
    let mut h = harness(app_state(parent.path(), std::slice::from_ref(&path)));
    open_push_dialog(&mut h);
    use_this_repo_scope(&mut h);

    h.get_by_label("Define remote").click();
    h.run();
    {
        let remote_row = row_y(&h, "Remote:").expect("the panel labels its remote row");
        let name_field = field_on_row(&h, remote_row);
        name_field.focus();
        // git refuses a space in a remote name, which is the failure this path
        // has to paint inline rather than swallow.
        name_field.type_text("bad name");
        let url_row = row_y(&h, "URL:").expect("the entry labels its URL row");
        let url_field = field_on_row(&h, url_row);
        url_field.focus();
        url_field.type_text(parent.path().join("unused.git").to_str().unwrap());
    }
    h.run();
    h.get_by_label("Add Remote").click();

    assert!(
        wait_for_painted(&mut h, "Could not add remote:", 15_000),
        "the failure is inline, in the panel, with git's reason; painted: {:?}",
        painted_text(&h)
    );
    assert_eq!(
        h.state().ui.dialog,
        Some(Dialog::Push),
        "a rejected add leaves the dialog open"
    );
    assert_eq!(git(&path, &["remote"]).trim(), "");
}

// -------------------------- the push-without-dialog path ---------------------

/// A single-root workspace, an unprotected branch, a configured remote: two
/// verbs on the strip, with distinct rects and distinct fills, and the plain one
/// pushes without ever opening the panel.
#[test]
fn the_direct_and_dialog_verbs_are_two_fills_and_the_direct_one_pushes_alone() {
    let parent = tempfile::tempdir().unwrap();
    let repo = repo_ahead_of_origin(parent.path(), "fast");
    let settings = VcsSettings {
        protected_branch_patterns: Vec::new(),
        ..VcsSettings::default()
    };
    let (rec, settings) = recording_engine(settings);
    let dyn_exec: Arc<dyn GitExecutor> = rec.clone();
    let mut h = harness(app_state_with(
        parent.path(),
        std::slice::from_ref(&repo.path),
        dyn_exec,
        settings,
    ));
    open_vcs_popup(&mut h);

    let rects = push_row_rects(&h);
    assert_eq!(rects.len(), 2, "the push row paints two button rects");
    let fills: Vec<egui::Color32> = rects.iter().map(|(_, fill)| *fill).collect();
    assert!(
        fills.contains(&Palette::ACCENT),
        "the direct verb wears the primary fill, so the two verbs are told apart          before either label is read: {fills:?}"
    );
    assert_ne!(
        fills[0], fills[1],
        "…and the dialog-opening verb wears another"
    );
    assert_ne!(rects[0].0, rects[1].0, "…on two distinct rects");

    push_verb(&h, "Push")
        .expect("the direct verb is offered")
        .click();
    h.run();
    assert_eq!(
        h.state().ui.dialog,
        None,
        "the direct verb must not open the dialog"
    );
    assert!(
        wait_until(15_000, || rec.recorded().iter().any(|c| {
            matches!(c, test_support::RecordedCall::Push { remote, branch, .. }
                if remote == "origin" && branch == "main")
        })),
        "the direct verb pushes the tracked branch at the resolved remote; got {:?}",
        rec.recorded()
    );

    // The dialog verb is still there, and still opens the panel with its
    // dry-run preview — the fast path is a shortcut, not a replacement.
    open_vcs_popup(&mut h);
    push_verb(&h, "Push…")
        .expect("the dialog verb stays reachable")
        .click();
    h.run();
    assert_eq!(h.state().ui.dialog, Some(Dialog::Push));
    assert_painted(&h, "Preview dry-run");
}

/// Whether the push row paints NO primary-filled rect.
fn no_direct_rect(h: &Harness<'_, AppState>) -> bool {
    !push_row_rects(h)
        .iter()
        .any(|(_, fill)| *fill == Palette::ACCENT)
}

#[test]
fn the_direct_verb_is_withheld_when_it_would_have_to_choose() {
    let parent = tempfile::tempdir().unwrap();
    let repo = repo_ahead_of_origin(parent.path(), "guarded");
    let open = VcsSettings {
        protected_branch_patterns: Vec::new(),
        ..VcsSettings::default()
    };

    // Protected branch: the dialog's force-push block and remediation banner are
    // the only place this push can be decided.
    let mut h = harness(app_state(parent.path(), std::slice::from_ref(&repo.path)));
    open_vcs_popup(&mut h);
    assert!(
        no_direct_rect(&h),
        "a push on `main`, which the settings protect, gets no one-click verb"
    );
    assert_eq!(
        push_row_rects(&h).len(),
        1,
        "…and the dialog verb is still there"
    );

    // Two roots: which one? That is the dialog's scope control.
    let beta = repo_ahead_of_origin(parent.path(), "beta");
    let mut h = harness(
        app_state(parent.path(), &[repo.path.clone(), beta.path.clone()])
            .with_settings(open.clone()),
    );
    open_vcs_popup(&mut h);
    assert!(
        no_direct_rect(&h),
        "a multi-root workspace gets no one-click push"
    );

    // No remote at all: nothing to push to, and the panel is where `Define
    // remote` lives.
    let orphan = repo_without_remote(parent.path(), "orphan");
    let mut h =
        harness(app_state(parent.path(), std::slice::from_ref(&orphan)).with_settings(open));
    open_vcs_popup(&mut h);
    assert!(
        no_direct_rect(&h),
        "a remote-less repository gets no one-click push"
    );

    // The command palette reaches the same verb without the popup's enablement,
    // so the verb itself has to answer for that case: the panel, not silence.
    h.state_mut().ui.vcs_popup = false;
    h.run();
    assert!(
        !turbogit_ui::ui::push_control::push_without_dialog(h.state_mut()),
        "an unnameable push dispatches nothing"
    );
    assert_eq!(
        h.state().ui.dialog,
        Some(Dialog::Push),
        "…and hands the user the surface that can decide"
    );
}
