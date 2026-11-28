//! The diff viewer, ported from the egui `diff_viewer` suite at the reduced
//! fidelity the nsh surface supports: the preview answers HEAD against the
//! working tree with both the staged and the unstaged halves, a fully staged
//! file still answers, the whitespace policy removes the pair it calls equal,
//! and the toolbar's counts and hunk navigation follow the comparison.

use std::path::{Path, PathBuf};

use support::{Project, commit_tab, open_group};

mod support;

use test_support::git_seed::git;

fn repo(project: &Project, name: &str) -> PathBuf {
    let repo = support::seeded_repo(project.path(), name);
    git(&repo, &["checkout", "-q", "-b", "work"]);
    repo
}

fn write_file(repo: &Path, name: &str, content: &str) {
    std::fs::write(repo.join(name), content).expect("write the fixture");
}

fn repo_mixed(project: &Project) -> PathBuf {
    let repo = repo(project, "alpha");
    write_file(
        &repo,
        "file.txt",
        "alpha\nbeta\ndelta\nepsilon\nzeta\neta\ntheta\ngamma\niota\n",
    );
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "c1"]);
    write_file(
        &repo,
        "file.txt",
        "alpha\nBETA\ndelta\nepsilon\nzeta\neta\ntheta\ngamma\niota\n",
    );
    git(&repo, &["add", "file.txt"]);
    write_file(
        &repo,
        "file.txt",
        "alpha\nBETA\ndelta\nepsilon\nzeta\neta\ntheta\nGAMMA\niota\n",
    );
    repo
}

fn repo_staged_only(project: &Project) -> PathBuf {
    let repo = repo(project, "alpha");
    write_file(&repo, "one.txt", "one\ntwo\n");
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "c1"]);
    write_file(&repo, "one.txt", "one\nTWO\n");
    git(&repo, &["add", "one.txt"]);
    repo
}

fn repo_two_hunks(project: &Project) -> PathBuf {
    let repo = repo(project, "alpha");
    let base: Vec<String> = (1..=16).map(|i| format!("l{i:02}")).collect();
    write_file(&repo, "nav.txt", &format!("{}\n", base.join("\n")));
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "c1"]);
    let mut edited = base;
    edited[1] = "X2".to_string();
    edited[11] = "X12".to_string();
    write_file(&repo, "nav.txt", &format!("{}\n", edited.join("\n")));
    repo
}

fn repo_whitespace(project: &Project) -> PathBuf {
    let repo = repo(project, "alpha");
    write_file(&repo, "ws.txt", "alpha\nbeta\ngamma\n");
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "c1"]);
    write_file(&repo, "ws.txt", "alpha\nbeta\ng amma\n");
    repo
}

fn preview_app(project: &Project, repo: &Path, file: &str) -> support::Mounted {
    let mut app = commit_tab(project.path(), std::slice::from_ref(&repo.to_path_buf()));
    open_group(&mut app, "alpha");
    app.wait_for(&format!("id:changes:row:alpha:{file}"))
        .expect("the changed file row paints");
    app.press(&format!("id:changes:row:alpha:{file}"))
        .expect("the preview follows the row");
    app.wait_for("id:diff:toolbar")
        .expect("the diff toolbar paints");
    app
}

fn wait_for_line(app: &mut support::Mounted, line: &str) {
    app.wait_until(
        &format!("{line} paints"),
        std::time::Duration::from_secs(15),
        |screen| screen.texts().iter().any(|text| text.trim() == line),
    )
    .unwrap();
}

#[test]
fn the_pane_answers_git_diff_head_and_shows_both_halves() {
    let project = Project::new();
    let repo = repo_mixed(&project);
    let mut app = preview_app(&project, &repo, "file.txt");
    wait_for_line(&mut app, "BETA");

    let texts = app.screen().texts();
    for line in ["BETA", "GAMMA"] {
        assert!(
            texts.iter().any(|text| text.contains(line)),
            "the combined read carries {line}: {texts:?}"
        );
    }
    assert!(
        !texts.iter().any(|text| text.contains("(no differences)")),
        "the combined read is not the unstaged-only answer"
    );
    assert_eq!(
        git(&repo, &["diff", "--name-only"]),
        "file.txt\n",
        "the fixture's premise: only GAMMA is unstaged, and the pane shows BETA too"
    );
}

#[test]
fn a_fully_staged_file_still_answers_the_combined_read() {
    let project = Project::new();
    let repo = repo_staged_only(&project);
    let mut app = preview_app(&project, &repo, "one.txt");
    wait_for_line(&mut app, "TWO");

    let texts = app.screen().texts();
    assert!(
        texts.iter().any(|text| text.contains("TWO"))
            && texts.iter().any(|text| text.contains("two")),
        "the staged row still paints both sides: {texts:?}"
    );

    assert!(
        !texts.iter().any(|text| text.contains("(no differences)")),
        "the read that hides staged content is gone"
    );
    assert!(
        git(&repo, &["diff", "--", "one.txt"]).is_empty(),
        "the fixture leaves nothing for the unstaged answer, and the pane shows it anyway"
    );
}

/// Every text that reads `word`, trimmed, with where it starts.
fn origins(app: &support::Mounted, word: &str) -> Vec<(f32, f32)> {
    app.screen()
        .layout_nodes()
        .iter()
        .filter_map(|node| {
            let text = node.text.as_ref()?.text.text.trim();
            (text == word).then_some((node.bounds.origin.x.0, node.bounds.origin.y.0))
        })
        .collect()
}

/// Press the switch and wait until `context` paints once per column.
fn split_the_preview(app: &mut support::Mounted, context: &str) {
    let wanted = context.to_owned();
    app.press("label:Side-by-Side")
        .expect("the Side-by-Side band is pressable");
    app.wait_until(
        "the rows split",
        std::time::Duration::from_secs(15),
        move |screen| {
            let painted = screen
                .layout_nodes()
                .iter()
                .filter(|node| {
                    node.text
                        .as_ref()
                        .is_some_and(|text| text.text.text.trim() == wanted)
                })
                .count();
            painted == 2
        },
    )
    .expect("a context line paints once per column");
}

#[test]
fn the_switch_splits_the_staging_pane_into_two_columns() {
    let project = Project::new();
    let repo = repo_mixed(&project);
    let mut app = preview_app(&project, &repo, "file.txt");
    app.wait_for("id:diff:list")
        .expect("the staging fallback mounts");

    assert!(
        app.screen().matches("id:diff:mode").unwrap(),
        "the staging pane is a text comparison, so it offers the switch"
    );
    assert_eq!(
        origins(&app, "delta").len(),
        1,
        "unified paints a context line once"
    );

    split_the_preview(&mut app, "delta");

    let del = origins(&app, "beta");
    let add = origins(&app, "BETA");
    assert_eq!(
        (del.len(), add.len()),
        (1, 1),
        "each leg paints one cell: {del:?} against {add:?}"
    );
    assert!(
        (del[0].1 - add[0].1).abs() < 1.0,
        "the pair shares one row: {} against {}",
        del[0].1,
        add[0].1
    );
    assert!(
        add[0].0 > del[0].0 + 100.0,
        "the addition sits in the right column: {} against {}",
        del[0].0,
        add[0].0
    );

    let context = origins(&app, "delta");
    assert_eq!(context.len(), 2, "the context line paints in both columns");
    assert!(
        (context[0].1 - context[1].1).abs() < 1.0 && (context[1].0 - context[0].0).abs() > 100.0,
        "the two cells share a row and sit in two columns: {context:?}"
    );
}

#[test]
fn a_split_cell_stages_the_line_it_holds() {
    let project = Project::new();
    let repo = repo_mixed(&project);
    let mut app = preview_app(&project, &repo, "file.txt");
    app.wait_for("id:diff:list")
        .expect("the staging fallback mounts");
    split_the_preview(&mut app, "delta");

    app.press("id:diff:check:8")
        .expect("the added cell carries its own checkbox");
    app.wait_until(
        "the cell's line reaches the index",
        std::time::Duration::from_secs(15),
        |screen| screen.matches("label:GAMMA (staged)").unwrap_or(false),
    )
    .expect("the add cell reports itself staged");
    assert!(
        git(&repo, &["diff", "--cached"]).contains("+GAMMA"),
        "the split cell staged the line it holds:\n{}",
        git(&repo, &["diff", "--cached"])
    );
}

#[test]
fn the_layout_belongs_to_the_project_not_to_the_diff() {
    let project = Project::new();
    let repo = repo(&project, "alpha");
    write_file(&repo, "a.txt", "alpha\nbeta\ngamma\n");
    write_file(&repo, "b.txt", "one\ntwo\nthree\n");
    git(&repo, &["add", "."]);
    git(&repo, &["commit", "-q", "-m", "two files"]);
    write_file(&repo, "a.txt", "alpha\nBETA\ngamma\n");
    write_file(&repo, "b.txt", "one\nTWO\nthree\n");

    let mut app = commit_tab(project.path(), std::slice::from_ref(&repo));
    open_group(&mut app, "alpha");
    app.press("id:changes:row:alpha:a.txt")
        .expect("the first file previews");
    app.wait_for("id:diff:list")
        .expect("the staging rows paint");
    split_the_preview(&mut app, "gamma");

    let written = std::fs::read_to_string(project.path().join(".turbogit/ui.ron"))
        .expect("the project keeps its ui.ron");
    assert!(
        written.contains("diff_side_by_side: true"),
        "the press is written to the project's ui.ron: {written}"
    );

    app.press("id:changes:row:alpha:b.txt")
        .expect("the second file previews");
    app.wait_until(
        "the second diff opens in the layout the first was left in",
        std::time::Duration::from_secs(15),
        |screen| {
            screen
                .layout_nodes()
                .iter()
                .filter(|node| {
                    node.text
                        .as_ref()
                        .is_some_and(|text| text.text.text.trim() == "three")
                })
                .count()
                == 2
        },
    )
    .expect("the new comparison splits without another press");

    app.press("label:Unified")
        .expect("the Unified band presses");
    app.press("id:changes:row:alpha:a.txt")
        .expect("the first file previews again");
    app.wait_until(
        "the choice follows the project back",
        std::time::Duration::from_secs(15),
        |screen| {
            screen
                .layout_nodes()
                .iter()
                .filter(|node| {
                    node.text
                        .as_ref()
                        .is_some_and(|text| text.text.text.trim() == "gamma")
                })
                .count()
                == 1
        },
    )
    .expect("the comparison opens unified, the layout it was left in");
}

#[test]
fn the_toolbar_counts_the_changes_and_steps_between_the_hunks() {
    let project = Project::new();
    let repo = repo_two_hunks(&project);
    let mut app = preview_app(&project, &repo, "nav.txt");
    app.wait_until(
        "the read settles",
        std::time::Duration::from_secs(15),
        |screen| screen.shows("+2"),
    )
    .unwrap();

    assert!(app.screen().shows("+2"), "the toolbar counts two additions");
    assert!(
        app.screen().shows("−2"),
        "and two deletions, with the stats' own minus"
    );
    assert!(
        app.screen().shows("hunk 1/2"),
        "the toolbar names the first of two hunks: {:?}",
        app.screen().texts()
    );

    app.press("id:diff:next").unwrap();
    app.wait_for("text:hunk 2/2")
        .expect("Next hunk moves the toolbar's hunk");
    app.press("id:diff:prev").unwrap();
    app.wait_for("text:hunk 1/2")
        .expect("Previous hunk moves it back");
}

#[test]
fn the_whitespace_policy_removes_the_pair_it_calls_equal() {
    let project = Project::new();
    let repo = repo_whitespace(&project);
    let mut app = preview_app(&project, &repo, "ws.txt");
    wait_for_line(&mut app, "g amma");

    assert!(app.screen().shows("gamma"), "the pair starts painted");
    assert!(app.screen().shows("g amma"));

    app.press("id:diff:options").unwrap();
    app.wait_for("id:diff:options-popover")
        .expect("the policy menu opens");
    app.press("id:diff:whitespace:Ignore whitespaces").unwrap();
    app.wait_until(
        "the pair the policy calls equal drops out",
        std::time::Duration::from_secs(15),
        |screen| {
            !screen.texts().iter().any(|text| text.trim() == "gamma")
                && screen.texts().iter().any(|text| text.trim() == "g amma")
        },
    )
    .unwrap();

    if !app
        .screen()
        .matches("id:diff:whitespace:None")
        .unwrap_or(false)
    {
        app.press("id:diff:options").unwrap();
        app.wait_for("id:diff:whitespace:None").unwrap();
    }
    app.press("id:diff:whitespace:None").unwrap();
    app.wait_until(
        "the pair comes back with the policy off",
        std::time::Duration::from_secs(15),
        |screen| screen.texts().iter().any(|text| text.trim() == "gamma"),
    )
    .unwrap();
}
