//! Line granularity in the staging pane, ported from the egui
//! `line_granularity` suite: a press on a changed row stages that line and
//! only it, and a drag across an addition stages exactly the character range
//! it names, once.

use std::path::{Path, PathBuf};

use support::{Project, commit_tab, local_patch, open_group, seeded_repo, staged_patch};

mod support;

use test_support::git_seed::git;

const OLD_LINE: &str = "    let x = 1;";
const NEW_LINE: &str = "    let calculated_value = compute(x);";

const WIDE_ADD: &str = concat!(
    "    let calculated_value = compute(x);",
    " ------------------------------------------------------------",
    " keep going with the same long addition so a character drag has room",
);

fn repo(project: &Project) -> PathBuf {
    let repo = seeded_repo(project.path(), "alpha");
    git(&repo, &["checkout", "-q", "-b", "work"]);
    repo
}

fn seed_single_line_edit(repo: &Path, new_line: &str) {
    std::fs::write(
        repo.join("code.rs"),
        format!("fn main() {{\n{OLD_LINE}\n}}\n"),
    )
    .unwrap();
    git(repo, &["add", "code.rs"]);
    git(repo, &["commit", "-q", "-m", "code"]);
    std::fs::write(
        repo.join("code.rs"),
        format!("fn main() {{\n{new_line}\n}}\n"),
    )
    .unwrap();
}

fn open_diff(project: &Project, repo: &Path) -> support::Mounted {
    let mut app = commit_tab(project.path(), std::slice::from_ref(&repo.to_path_buf()));
    open_group(&mut app, "alpha");
    app.wait_for("id:changes:row:alpha:code.rs")
        .expect("the changed row paints");
    app.press("id:changes:row:alpha:code.rs").unwrap();
    app.wait_for("id:diff:list")
        .expect("the staging rows paint");
    app
}

fn added_lines(patch: &str) -> Vec<String> {
    patch
        .lines()
        .filter(|line| line.starts_with('+') && !line.starts_with("+++"))
        .map(|line| line.trim_start_matches('+').to_owned())
        .collect()
}

#[test]
fn a_row_click_stages_the_line_in_git_and_keeps_its_partner() {
    let project = Project::new();
    let repo = repo(&project);
    seed_single_line_edit(&repo, NEW_LINE);
    let mut app = open_diff(&project, &repo);
    app.wait_for("id:diff:del:2")
        .expect("the deletion row paints");

    app.press("id:diff:del:2").unwrap();
    app.wait_until(
        "the clicked deletion lands in the index",
        std::time::Duration::from_secs(15),
        |_| {
            let staged = staged_patch(&repo);
            staged.contains(&format!("-{OLD_LINE}"))
        },
    )
    .unwrap();
    assert!(
        !staged_patch(&repo).contains(&format!("+{NEW_LINE}")),
        "the unclicked addition stays out of the index:\n{}",
        staged_patch(&repo)
    );

    app.wait_until(
        "both rows of the edit stay in the preview",
        std::time::Duration::from_secs(15),
        |screen| {
            screen
                .matches(&format!("label:{OLD_LINE} (staged)"))
                .unwrap_or(false)
                && screen
                    .matches(&format!("label:{NEW_LINE} (unstaged)"))
                    .unwrap_or(false)
        },
    )
    .unwrap();
}

#[test]
fn a_drag_stages_the_character_range_and_nothing_else() {
    let project = Project::new();
    let repo = repo(&project);
    seed_single_line_edit(&repo, WIDE_ADD);
    let mut app = open_diff(&project, &repo);
    app.wait_for("id:diff:add:2")
        .expect("the wide addition row paints");

    // Start near the row's middle and drag left: the row maps the pointer's
    // x through the monospace advance, so the draft names a substring, not
    // the whole line.
    app.drag(
        "id:diff:add:2",
        nsh_core::geometry::point(nsh_core::Points(-300.0), nsh_core::Points(0.0)),
    )
    .expect("the row hears the drag");
    app.wait_until(
        "the dragged bytes reach the index",
        std::time::Duration::from_secs(15),
        |_| !added_lines(&staged_patch(&repo)).is_empty(),
    )
    .unwrap();
    app.wait(std::time::Duration::from_millis(400)).unwrap();

    let staged = staged_patch(&repo);
    let staged_additions = added_lines(&staged);
    assert_eq!(
        staged_additions.len(),
        1,
        "the release stages exactly once:\n{staged}"
    );
    let staged_line = &staged_additions[0];
    assert_ne!(
        staged_line, WIDE_ADD,
        "the drag must stage a range, not the whole line:\n{staged}"
    );
    assert!(
        WIDE_ADD.contains(staged_line) && !staged_line.is_empty(),
        "the staged bytes are a slice of the dragged line, got {staged_line:?}"
    );
}

#[test]
fn a_drag_in_a_split_cell_maps_from_that_cells_own_origin() {
    let project = Project::new();
    let repo = repo(&project);
    seed_single_line_edit(&repo, WIDE_ADD);
    let mut app = open_diff(&project, &repo);
    app.wait_for("id:diff:add:2")
        .expect("the wide addition row paints");
    app.press("label:Side-by-Side")
        .expect("the Side-by-Side band is pressable");
    app.wait_for("id:diff:context-new:1")
        .expect("the rows split into two columns");

    // The cell in the right column owns its own gutter, so a press is mapped
    // through that cell's origin. A mapping from the pane's would land past
    // the line's end and stage nothing.
    app.drag(
        "id:diff:add:2",
        nsh_core::geometry::point(nsh_core::Points(-150.0), nsh_core::Points(0.0)),
    )
    .expect("the cell hears the drag");
    app.wait_until(
        "the dragged bytes reach the index",
        std::time::Duration::from_secs(15),
        |_| !added_lines(&staged_patch(&repo)).is_empty(),
    )
    .unwrap();
    app.wait(std::time::Duration::from_millis(400)).unwrap();

    let staged = staged_patch(&repo);
    let staged_additions = added_lines(&staged);
    assert_eq!(
        staged_additions.len(),
        1,
        "the release stages exactly once:\n{staged}"
    );
    let staged_line = &staged_additions[0];
    assert_ne!(
        staged_line, WIDE_ADD,
        "the drag must stage a range of the cell's line, not the whole line:\n{staged}"
    );
    assert!(
        WIDE_ADD.contains(staged_line) && !staged_line.is_empty(),
        "the staged bytes are a slice of the dragged line, got {staged_line:?}"
    );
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
    panic!("{needle:?} is not a line of:\n{patch}")
}

/// Two hunks, and only the second one's first line is clicked. The composed
/// patch leaves the earlier hunk out, so its new-side numbering has to move
/// back by what that hunk added: libgit2 applies where the hunk says it is
/// and refuses the search git does on its own.
#[test]
fn a_line_checkbox_stages_across_a_dropped_earlier_hunk() {
    let project = Project::new();
    let repo = seeded_repo(project.path(), "alpha");
    let base: String = (1..=20).map(|n| format!("line {n}\n")).collect();
    std::fs::write(repo.join("lines.txt"), &base).unwrap();
    git(&repo, &["add", "lines.txt"]);
    git(&repo, &["commit", "-q", "-m", "base"]);
    let mut work = String::new();
    for (at, line) in base.lines().enumerate() {
        work.push_str(line);
        work.push('\n');
        if at == 1 {
            work.push_str("top insert\n");
        }
        if at == 9 {
            for n in 0..5 {
                work.push_str(&format!("middle insert {n}\n"));
            }
        }
    }
    std::fs::write(repo.join("lines.txt"), &work).unwrap();

    let mut app = commit_tab(project.path(), std::slice::from_ref(&repo));
    open_group(&mut app, "alpha");
    app.press("id:changes:row:alpha:lines.txt")
        .expect("the row previews");
    app.wait_for("id:diff:list").expect("the rows paint");

    let at = new_line_of(&local_patch(&repo), "middle insert 0");
    app.press(&format!("id:diff:check:{at}"))
        .expect("the line's checkbox presses");
    app.wait_until(
        "the clicked line lands in the index",
        std::time::Duration::from_secs(15),
        |_| staged_patch(&repo).contains("+middle insert 0"),
    )
    .unwrap();

    let staged = staged_patch(&repo);
    assert!(
        !staged.contains("+top insert"),
        "the hunk before the click stays out of the index:\n{staged}"
    );
    assert_eq!(
        added_lines(&staged),
        vec!["middle insert 0".to_owned()],
        "only the clicked line is staged:\n{staged}"
    );
}

#[test]
fn an_untracked_files_gutter_offers_the_same_granular_rows() {
    let project = Project::new();
    let repo = repo(&project);
    std::fs::write(repo.join("new.txt"), "one\ntwo\nthree\nfour\nfive\nsix\n").unwrap();
    let mut app = open_diff_new(&project, &repo, "new.txt");
    app.wait_for("id:diff:add:1")
        .expect("an untracked file's rows are granular");
    app.wait_for("id:diff:stage-hunk:0")
        .expect("and its gutter stages a hunk");
}

fn open_diff_new(project: &Project, repo: &Path, file: &str) -> support::Mounted {
    let mut app = commit_tab(project.path(), std::slice::from_ref(&repo.to_path_buf()));
    open_group(&mut app, "alpha");
    app.wait_for(&format!("id:changes:row:alpha:{file}"))
        .expect("the untracked row paints");
    app.press(&format!("id:changes:row:alpha:{file}")).unwrap();
    app
}
