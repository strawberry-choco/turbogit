//! The Branches tree's selection is the selected row's identity: its
//! repository, its kind and its name. A local `main` and a remote `main` in
//! one repository are two selections, and the model hands the control the id
//! of the row that was selected.

use std::path::{Path, PathBuf};

use test_support::git_seed::git;
use turbogit_app::state::AppState;
use turbogit_domain::model::BranchKind;
use turbogit_ui::screens::branches::{RowInfo, TreeModel, build_tree_model};
use turbogit_ui::ui::tree::TreeEntryProps;

mod support;

/// A repository with a local `main` and an `origin/main` remote branch.
fn repo_with_origin(project: &support::Project, name: &str) -> PathBuf {
    let repo = support::seeded_repo(project.path(), name);
    let bare = project.path().join(format!("{name}-origin.git"));
    let repo_s = repo.to_string_lossy().to_string();
    let bare_s = bare.to_string_lossy().to_string();
    git(project.path(), &["clone", "--bare", "-q", &repo_s, &bare_s]);
    git(&repo, &["remote", "add", "origin", &bare_s]);
    git(&repo, &["push", "-q", "origin", "main"]);
    git(&repo, &["fetch", "-q", "origin"]);
    repo
}

fn state(project: &support::Project, repo: &Path) -> AppState {
    let repo_path = repo.to_path_buf();
    let mut state = AppState::for_roots(project.path(), std::slice::from_ref(&repo_path));
    state.refresh(turbogit_app::root_caches::Affected::All);
    state.drain_events();
    state
}

/// A state whose tree selection is the remote `main`, with remotes revealed.
fn selecting_remote_main() -> (support::Project, AppState) {
    let project = support::Project::new();
    let repo = repo_with_origin(&project, "alpha");
    let mut state = state(&project, &repo);
    let root = state.multi.roots[0].id.clone();
    state.ui.branches_tree.remotes_revealed.insert(root.clone());
    state.ui.branches_tree.selected = Some((root.clone(), BranchKind::Remote, "main".to_string()));
    (project, state)
}

/// The id the model keys the leaf of `kind` named `name` by.
fn leaf_id(model: &TreeModel, kind: BranchKind, name: &str) -> String {
    model
        .info
        .iter()
        .find_map(|(id, info)| match info {
            RowInfo::Leaf { branch, .. } if branch.kind == kind && branch.name == name => {
                Some(id.clone())
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("the model holds a {kind:?} `{name}` row"))
}

fn row_ids(rows: &[TreeEntryProps]) -> Vec<String> {
    let mut ids = Vec::new();
    for row in rows {
        ids.push(row.id.to_string());
        ids.extend(row_ids(&row.children));
    }
    ids
}

fn selected_flag(model: &TreeModel, id: &str) -> bool {
    match model.info.get(id) {
        Some(RowInfo::Leaf { selected, .. }) => *selected,
        _ => panic!("{id} is a branch row"),
    }
}

#[test]
fn the_remote_selection_spells_the_remote_rows_id() {
    let (_project, state) = selecting_remote_main();
    let model = build_tree_model(&state);
    let remote = leaf_id(&model, BranchKind::Remote, "main");

    assert_eq!(
        model.selected.as_deref(),
        Some(remote.as_str()),
        "the model hands the control the remote row's id"
    );
    assert!(
        row_ids(&model.rows).contains(&remote),
        "the selected id names a row the model holds"
    );
}

#[test]
fn the_remote_selection_paints_only_the_remote_row() {
    let (_project, state) = selecting_remote_main();
    let model = build_tree_model(&state);
    let remote = leaf_id(&model, BranchKind::Remote, "main");
    let local = leaf_id(&model, BranchKind::Local, "main");

    assert!(
        selected_flag(&model, &remote),
        "the remote main paints selected"
    );
    assert!(
        !selected_flag(&model, &local),
        "the local main does not paint selected"
    );
}

#[test]
fn the_selected_id_survives_the_row_being_folded_or_filtered() {
    let (_project, mut state) = selecting_remote_main();
    let root = state.multi.roots[0].id.clone();
    let unfolded = build_tree_model(&state);
    let remote = leaf_id(&unfolded, BranchKind::Remote, "main");

    state.ui.branches_tree.collapsed_repos.insert(root);
    let folded = build_tree_model(&state);
    assert_eq!(
        folded.selected.as_deref(),
        Some(remote.as_str()),
        "folding the row away does not drop the selected id"
    );

    state.ui.branches_tree.collapsed_repos.clear();
    state.ui.branches_filter = "no-such-branch".to_string();
    let filtered = build_tree_model(&state);
    assert_eq!(
        filtered.selected.as_deref(),
        Some(remote.as_str()),
        "filtering the row out does not drop the selected id"
    );
}
