//! The window, driven from the keyboard and the pointer as a user would.

mod harness;

use std::time::Duration;

use gpui::Modifiers;
use gpui::MouseButton;
use harness::Ui;
use runbook::types::{SessionState, UpdateState};
use runbook::updater::{UpdateSource, Updater};

const DEMO: &str = include_str!("demo.md");
const SAVED: Duration = Duration::from_millis(600);

/// A runbook of one shell cell.
fn shell(source: &str) -> String {
    format!("```bash {{id=aaaaaaaa}}\n{source}\n```\n")
}

#[test]
fn draws_every_kind_of_block() {
    let mut ui = Ui::new(&[("demo.md", DEMO)]);
    ui.shot("demo");
}

#[test]
fn runs_cells_and_shows_their_output() {
    let mut ui = Ui::new(&[(
        "run.md",
        &shell("echo out; echo done > \"$HOME/ran\"; echo -e '\\e[31mred\\e[0m'"),
    )]);
    ui.click(700., 252.);
    ui.press("ctrl-enter");
    ui.until("the run", |ui| ui.root.join("ran").exists());
    ui.until("the output", |ui| ui.output("aaaaaaaa").contains("red"));
    ui.wait(SAVED);
    ui.shot("ran");
    assert_eq!(ui.output("aaaaaaaa"), "out\nred");
}

#[test]
fn output_is_copied_and_cleared() {
    let mut ui = Ui::new(&[("run.md", &shell("echo out; echo -e '\\e[31mred\\e[0m'"))]);
    ui.click(700., 252.);
    ui.press("ctrl-enter");
    ui.until("the end", |ui| {
        ui.output("aaaaaaaa") == "out\nred" && !ui.is_running("aaaaaaaa")
    });
    ui.wait(SAVED);
    ui.click(1017., 322.);
    assert_eq!(ui.clipboard(), "out\nred");
    ui.shot("copied");
    ui.click(1047., 322.);
    assert_eq!(ui.output("aaaaaaaa"), "");
    // What was copied stays.
    assert_eq!(ui.clipboard(), "out\nred");
}

#[test]
fn typing_answers_a_prompt() {
    let mut ui = Ui::new(&[(
        "run.md",
        &shell("read -p 'Name? ' name; echo \"got $name\" | tee \"$HOME/name\""),
    )]);
    ui.click(700., 252.);
    // From the Run button, the output takes the keyboard once there is some.
    ui.press("escape space");
    ui.until("the prompt", |ui| ui.output("aaaaaaaa").contains("Name?"));
    ui.settle();
    ui.shot("prompt");
    ui.type_text("Bob?");
    ui.press("enter");
    ui.until("the answer", |ui| ui.root.join("name").exists());
    ui.until("the end", |ui| ui.output("aaaaaaaa").contains("got Bob?"));
    ui.until("it to end", |ui| !ui.is_running("aaaaaaaa"));
}

#[test]
fn stops_a_running_cell() {
    let mut ui = Ui::new(&[("run.md", &shell("echo started; sleep 60"))]);
    ui.click(700., 252.);
    ui.press("ctrl-enter");
    ui.until("the start", |ui| ui.output("aaaaaaaa").contains("started"));
    ui.shot("running");
    ui.press("ctrl-.");
    ui.until("it to end", |ui| !ui.is_running("aaaaaaaa"));
    ui.shot("interrupted");
}

#[test]
fn edits_are_saved() {
    let mut ui = Ui::new(&[("note.md", "Hello\n")]);
    // The prose, then its editor.
    ui.click(600., 195.);
    ui.type_text("Well. ");
    ui.shot("editing-prose");
    ui.press("escape");
    ui.wait(SAVED);
    assert_eq!(ui.read("note.md"), "Well. Hello\n");
    // "+ Shell" at the end.
    ui.click(1050., 256.);
    ui.type_text("ls");
    ui.wait(SAVED);
    assert!(
        ui.read("note.md").contains("ls\n```"),
        "{}",
        ui.read("note.md")
    );
    ui.press("ctrl-shift-backspace");
    ui.wait(SAVED);
    assert_eq!(ui.read("note.md"), "Well. Hello\n");
}

#[test]
fn creates_renames_and_deletes() {
    let mut ui = Ui::new(&[("note.md", "Hello\n")]);
    ui.press("ctrl-n");
    ui.shot("creating");
    ui.type_text("A new one");
    ui.press("enter");
    ui.shot("empty");
    assert!(ui.dir().join("a-new-one.md").exists());
    // Its title, edited in place.
    ui.click(600., 102.);
    ui.type_text("Second name");
    ui.shot("editing-title");
    ui.press("enter");
    assert!(ui.dir().join("second-name.md").exists());
    assert!(!ui.dir().join("a-new-one.md").exists());
    // And from its row's menu.
    ui.click_with(MouseButton::Right, 100., 165.);
    ui.shot("row-menu");
    ui.press("up enter");
    ui.shot("confirm");
    ui.press("enter");
    assert!(ui.root.join("trash/second-name.md").exists());
    ui.click_with(MouseButton::Right, 100., 110.);
    ui.press("enter");
    ui.type_text("Zed");
    ui.press("enter");
    assert!(ui.dir().join("zed.md").exists());
}

#[test]
fn searches() {
    let mut ui = Ui::new(&[
        ("demo.md", DEMO),
        ("other.md", "Some prose about headphones too.\n"),
    ]);
    ui.press("ctrl-k");
    ui.type_text("headph");
    ui.wait(Duration::from_millis(200));
    ui.wait(Duration::from_millis(200));
    ui.shot("search");
    ui.press("escape");
    ui.shot("search-cleared");
}

#[test]
fn dialogs_open_and_close() {
    let mut ui = Ui::new(&[("note.md", "Hello\n")]);
    ui.press("?");
    ui.shot("shortcuts");
    ui.press("escape");
    ui.click(252., 780.);
    ui.press("tab space");
    ui.shot("settings");
    ui.press("tab tab enter");
    let saved = std::fs::read_to_string(ui.root.join("settings.json")).unwrap();
    assert!(saved.contains("\"checkForUpdates\": false"), "{saved}");
    ui.shot("settings-saved");
}

#[test]
fn a_file_changed_outside_is_a_conflict() {
    let mut ui = Ui::new(&[("note.md", "Hello\n")]);
    std::fs::write(ui.dir().join("note.md"), "From elsewhere\n").unwrap();
    ui.click(600., 195.);
    ui.type_text("Mine ");
    ui.press("escape");
    ui.wait(SAVED);
    ui.shot("conflict");
    assert_eq!(ui.read("note.md"), "From elsewhere\n");
}

#[test]
fn fits_a_small_window() {
    let mut ui = Ui::sized(&[("demo.md", DEMO)], 800., 500.);
    ui.shot("narrow");
}

fn two_cells(first: &str, second: &str) -> String {
    format!("```bash {{id=aaaaaaaa}}\n{first}\n```\n\n```bash {{id=bbbbbbbb}}\n{second}\n```\n")
}

#[test]
fn cells_queue_in_one_shell() {
    let text = two_cells(
        "export WHO=world; sleep 0.3; echo one",
        "echo \"hello $WHO\"",
    );
    let mut ui = Ui::new(&[("run.md", &text)]);
    ui.click(700., 252.);
    // Shift+Enter moves on to the second cell.
    ui.press("shift-enter shift-enter");
    ui.shot("queued");
    ui.until("the second run", |ui| {
        ui.output("bbbbbbbb").contains("hello world")
    });
    assert_eq!(ui.output("aaaaaaaa"), "one");
    ui.shot("both-ran");
}

#[test]
fn a_run_goes_on_in_the_background() {
    let slow = shell("sleep 0.5; echo finished");
    let mut ui = Ui::new(&[("a.md", &slow), ("b.md", "Another\n")]);
    ui.click(700., 252.);
    ui.press("ctrl-enter");
    ui.until("the start", |ui| ui.is_running("aaaaaaaa"));
    ui.click(100., 165.);
    ui.shot("in-background");
    std::thread::sleep(Duration::from_millis(900));
    ui.wait(Duration::from_millis(50));
    ui.click(100., 110.);
    assert_eq!(ui.output("aaaaaaaa"), "finished");
}

#[test]
fn an_ended_shell_says_so_and_starts_again() {
    let mut ui = Ui::new(&[("run.md", &two_cells("exit 3", "echo back"))]);
    ui.click(700., 252.);
    ui.press("shift-enter");
    ui.until("the end", |ui| ui.shows_session_end());
    ui.shot("ended");
    ui.press("ctrl-enter");
    ui.until("a new shell", |ui| ui.output("bbbbbbbb").contains("back"));
}

#[test]
fn text_can_be_inserted_between_cells() {
    let mut ui = Ui::new(&[("run.md", &two_cells("one", "two"))]);
    ui.point_at(500., 292.);
    // The buttons fade in.
    ui.wait(Duration::from_millis(150));
    ui.shot("gap");
    ui.click(690., 292.);
    ui.type_text("Between");
    ui.press("escape");
    ui.shot("inserted");
    ui.wait(SAVED);
    let text = ui.read("run.md");
    let at = |part: &str| {
        text.find(part)
            .unwrap_or_else(|| panic!("no {part} in {text}"))
    };
    assert!(at("one") < at("Between") && at("Between") < at("two"));
}

#[test]
fn the_cell_menu_works_from_the_keyboard() {
    let mut ui = Ui::new(&[("run.md", &two_cells("one", "two"))]);
    ui.click(1053., 202.);
    ui.shot("cell-menu");
    ui.press("down enter");
    ui.wait(SAVED);
    assert!(!ui.read("run.md").contains("one"));
    // The next cell has the keyboard, so another goes the same way.
    ui.press("ctrl-shift-backspace");
    ui.wait(SAVED);
    assert!(!ui.read("run.md").contains("two"));
    ui.shot("all-deleted");
}

#[test]
fn a_conflict_is_settled_either_way() {
    for (x, kept) in [(420., "From elsewhere\n"), (570., "Mine Hello\n")] {
        let mut ui = Ui::new(&[("note.md", "Hello\n")]);
        std::fs::write(ui.dir().join("note.md"), "From elsewhere\n").unwrap();
        ui.click(600., 195.);
        ui.type_text("Mine ");
        ui.press("escape");
        ui.wait(SAVED);
        ui.click(x + 45., 107.);
        ui.wait(SAVED);
        assert_eq!(ui.read("note.md"), kept);
        ui.shot("settled");
    }
}

#[test]
fn an_edit_is_saved_when_the_window_closes() {
    let mut ui = Ui::new(&[("note.md", "Hello\n")]);
    ui.click(600., 195.);
    ui.type_text("Last ");
    ui.close();
    assert_eq!(ui.read("note.md"), "Last Hello\n");
    assert!(ui.root.join("window-state.json").exists());
}

#[test]
fn zooms() {
    let mut ui = Ui::new(&[("demo.md", DEMO)]);
    ui.press("ctrl-= ctrl-= ctrl-=");
    ui.shot("zoomed-in");
    ui.press("ctrl-0 ctrl-- ctrl--");
    ui.shot("zoomed-out");
    ui.press("ctrl-0");
}

struct FakeReleases;

impl UpdateSource for FakeReleases {
    fn check(&self) -> std::io::Result<Option<String>> {
        Ok(Some("9.9.9".into()))
    }
    fn download(
        &self,
        to: &mut std::fs::File,
        progress: &mut dyn FnMut(f64),
    ) -> std::io::Result<()> {
        progress(50.);
        std::io::Write::write_all(to, b"new version")
    }
}

#[test]
fn offers_an_update() {
    let dir = std::env::temp_dir().join(format!("runbook-update-{}", runbook::types::new_id()));
    std::fs::create_dir(&dir).unwrap();
    let app = dir.join("runbook-x86_64.AppImage");
    std::fs::write(&app, "old version").unwrap();
    let (sender, news) = async_channel::unbounded();
    let updater = Updater::new(
        Box::new(FakeReleases),
        app.clone(),
        Box::new(move |state| _ = sender.try_send(state)),
    );
    updater.check();
    let mut ui = Ui::with_updates(
        &[("note.md", "Hello\n")],
        (1200., 800.),
        Some((updater.clone(), news)),
    );
    ui.shot("update-available");
    ui.click(1010., 45.);
    ui.until("the download", |_| {
        matches!(updater.state(), UpdateState::Ready { .. })
    });
    ui.wait(Duration::from_millis(20));
    ui.shot("update-ready");
    assert_eq!(std::fs::read_to_string(&app).unwrap(), "old version");
    ui.close();
    assert_eq!(std::fs::read_to_string(&app).unwrap(), "new version");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn a_busy_session_is_cleared_after_a_question() {
    let mut ui = Ui::new(&[("run.md", &shell("sleep 30"))]);
    ui.click(700., 252.);
    ui.press("ctrl-enter");
    ui.until("the start", |ui| ui.is_running("aaaaaaaa"));
    ui.click_with(gpui::MouseButton::Right, 100., 110.);
    ui.press("down down enter");
    ui.shot("clear-session");
    assert!(
        ui.question()
            .starts_with("A cell is still running in “run”.")
    );
    ui.press("escape");
    assert_eq!(ui.question(), "");
    assert!(ui.is_running("aaaaaaaa"));
    ui.click_with(gpui::MouseButton::Right, 100., 110.);
    ui.press("down down enter");
    ui.press("enter");
    ui.until("no session", |ui| {
        ui.with(|workspace, _| workspace.session()).is_none()
    });
    assert!(!ui.is_running("aaaaaaaa"));
}

#[test]
fn a_restarted_shell_forgets() {
    let mut ui = Ui::new(&[("run.md", &two_cells("KEPT=yes", "echo \"[$KEPT]\""))]);
    ui.click(700., 252.);
    ui.press("shift-enter ctrl-enter");
    ui.until("the variable", |ui| ui.output("bbbbbbbb") == "[yes]");
    ui.until("ready", |ui| {
        ui.with(|workspace, _| workspace.session()) == Some(SessionState::Ready)
    });
    // "Restart", beside the session's state.
    ui.click(615., 59.);
    ui.shot("restarted");
    ui.click(700., 403.);
    ui.press("ctrl-enter");
    ui.until("a new shell", |ui| ui.output("bbbbbbbb") == "[]");
}

#[test]
fn the_title_renames_a_runbook_while_it_runs() {
    let mut ui = Ui::new(&[("old.md", &shell("sleep 0.6; echo finished"))]);
    ui.click(700., 252.);
    ui.press("ctrl-enter");
    ui.until("the start", |ui| ui.is_running("aaaaaaaa"));
    ui.click(600., 102.);
    ui.type_text("New name");
    ui.press("enter");
    assert!(ui.is_running("aaaaaaaa"));
    assert!(!ui.dir().join("old.md").exists());
    let files = std::fs::read_dir(ui.dir()).unwrap().count();
    assert_eq!(files, 1);
    ui.until("the end", |ui| ui.output("aaaaaaaa") == "finished");
    assert_eq!(ui.with(|workspace, _| workspace.listed()), ["New name"]);
}

#[test]
fn the_folder_changes_after_everything_is_saved() {
    let mut ui = Ui::new(&[("note.md", "Hello\n"), ("run.md", &shell("sleep 30"))]);
    ui.click(600., 195.);
    ui.type_text("Kept ");
    ui.click(100., 165.);
    ui.click(700., 252.);
    ui.press("ctrl-enter");
    ui.until("the start", |ui| ui.is_running("aaaaaaaa"));
    let new = ui.root.join("elsewhere");
    ui.click(252., 780.);
    ui.with(|workspace, cx| workspace.set_folder(new.clone(), cx));
    ui.shot("folder-chosen");
    // Shift+Tab from the first control is Save, the last.
    ui.press("shift-tab enter");
    assert_eq!(
        ui.question(),
        "Cells are still running. Change the folder and stop them?"
    );
    ui.press("enter");
    // An empty folder starts with the Welcome runbook.
    assert_eq!(ui.with(|workspace, _| workspace.listed()).len(), 1);
    assert!(std::fs::read_dir(&new).unwrap().count() == 1);
    assert_eq!(ui.read("note.md"), "Kept Hello\n");
    ui.shot("folder-changed");
}

#[test]
fn a_folder_that_cannot_be_used_changes_nothing() {
    let mut ui = Ui::new(&[("note.md", "Hello\n")]);
    let file = ui.root.join("a-file");
    std::fs::write(&file, "").unwrap();
    ui.click(252., 780.);
    ui.with(|workspace, cx| workspace.set_folder(file, cx));
    ui.press("shift-tab enter");
    ui.shot("folder-refused");
    assert_eq!(ui.with(|workspace, _| workspace.listed()), ["note"]);
}

#[test]
fn text_on_the_page_is_selected_and_copied() {
    let text = format!("First words here.\n\n{}\nLast words.\n", shell("echo hi"));
    let mut ui = Ui::new(&[("note.md", &text)]);
    // From "Edited just now", over the title, to the middle of the prose.
    ui.drag((396., 59.), (700., 195.), Modifiers::default());
    ui.shot("selected");
    ui.press("ctrl-c");
    let copied = ui.clipboard();
    assert!(
        copied.starts_with("Edited just now\nNo session yet\nFirst words"),
        "{copied}"
    );
    // A click selects nothing any more.
    ui.click(1150., 700.);
    ui.press("ctrl-a ctrl-c");
    ui.shot("all-selected");
    let copied = ui.clipboard();
    assert!(
        copied.contains("First words here.\n\nLast") || copied.contains("echo hi"),
        "{copied}"
    );
    assert!(copied.ends_with("Last words."), "{copied}");
}

#[test]
fn text_in_a_dialog_is_selected_alone() {
    let mut ui = Ui::new(&[("note.md", "Hello\n")]);
    ui.press("? ctrl-a ctrl-c");
    ui.shot("dialog-selected");
    let copied = ui.clipboard();
    assert!(
        copied.starts_with("Keyboard shortcuts\n\nCtrl+N\t"),
        "{copied}"
    );
    assert!(!copied.contains("Hello"));
}

#[test]
fn selected_text_is_dragged() {
    let mut ui = Ui::new(&[("run.md", &two_cells("one two", "three"))]);
    // "one " by keyboard.
    ui.click(700., 252.);
    ui.press("home shift-right shift-right shift-right shift-right");
    ui.drag((455., 252.), (700., 252.), Modifiers::default());
    ui.shot("dragged");
    ui.wait(SAVED);
    assert!(
        ui.read("run.md").contains("\ntwoone \n"),
        "{}",
        ui.read("run.md")
    );
    // To the other cell, as a copy, then for good.
    ui.drag((490., 252.), (700., 375.), Modifiers::control());
    ui.wait(SAVED);
    let text = ui.read("run.md");
    assert!(
        text.contains("\ntwoone \n") && text.contains("\nthreeone \n"),
        "{text}"
    );
    ui.press("ctrl-z");
    ui.wait(SAVED);
    assert!(ui.read("run.md").contains("\nthree\n"));
}

#[test]
fn a_file_is_dropped_into_a_cell() {
    let mut ui = Ui::new(&[("run.md", &shell("one"))]);
    let file = ui.root.join("script.sh");
    std::fs::write(&file, "two\nthree").unwrap();
    ui.drop_files(vec![file], (700., 252.));
    ui.wait(SAVED);
    assert!(ui.read("run.md").contains("\nonetwo\nthree\n"));
}

#[test]
fn text_from_another_application_is_dropped() {
    let mut ui = Ui::new(&[("run.md", &shell("one"))]);
    ui.drop_text(" two\nthree", (700., 252.));
    ui.wait(SAVED);
    assert!(ui.read("run.md").contains("\none two\nthree\n"));
    ui.drop_text("nothing", (120., 26.));
    ui.shot("dropped-in-search");
    ui.press("ctrl-a ctrl-c");
    assert_eq!(ui.clipboard(), "nothing");
}

#[test]
fn a_copy_keeps_its_formatting() {
    let text = "## Title\n\nSome **bold** and *slanted* `code` ~~gone~~ [link](https://e.x).\n\n\
        - one\n- two\n  1. three\n\n> said\n\n| A | B |\n|---|--:|\n| 1 | 2 |\n\n\
        ```\nx < y\nz\n```\n";
    let mut ui = Ui::new(&[("note.md", text)]);
    ui.press("ctrl-a");
    ui.shot("formatted");
    let html = ui.with(|workspace, _| workspace.selected_html()).unwrap();
    let expected = "<h2>Title</h2><p>Some <strong>bold</strong> and <em>slanted</em> \
        <code>code</code> <s>gone</s> <a href=\"https://e.x/\">link</a>.</p>\
        <ul><li>one</li><li>two<ol><li>three</li></ol></li></ul>\
        <blockquote><p>said</p></blockquote>\
        <table><tr><th style=\"text-align:center\">A</th><th style=\"text-align:right\">B</th></tr>\
        <tr><td>1</td><td style=\"text-align:right\">2</td></tr></table>\
        <pre><code>x &lt; y\nz</code></pre>";
    assert!(html.contains(expected), "{html}");
}

#[test]
fn what_is_dragged_is_shown() {
    let image = include_str!("image.txt").trim();
    let text = format!(
        "Some **bold** words.\n\n![A picture](data:image/png;base64,{image})\n\n\
         Read [this](https://e.x).\n\n{}",
        shell("one")
    );
    let mut ui = Ui::new(&[("run.md", &text)]);
    ui.shot("before-drags");
    let none = Modifiers::default();
    ui.hold((400., 250.), (900., 300.), none);
    ui.shot("image-held");
    ui.press("escape");
    ui.shot("image-let-go");
    // An image has no text to put in a cell.
    ui.drag((400., 250.), (700., 390.), none);
    ui.wait(SAVED);
    assert_eq!(ui.read("run.md"), text);
    ui.drag((396., 59.), (500., 195.), none);
    ui.hold((420., 195.), (900., 300.), none);
    ui.shot("text-held");
    ui.press("escape");
    ui.hold((446., 295.), (800., 340.), none);
    ui.shot("link-held");
    ui.press("escape");
    // It's in a copy, too.
    ui.press("ctrl-a");
    let html = ui.with(|workspace, _| workspace.selected_html()).unwrap();
    assert!(
        html.contains("<img src=\"data:image/png;base64,iVBOR"),
        "{html}"
    );
    assert!(html.contains("alt=\"A picture\">"), "{html}");
}

#[test]
fn drops_right_after_typing() {
    let mut ui = Ui::new(&[("run.md", &shell("one"))]);
    let file = ui.root.join("file.txt");
    std::fs::write(&file, " file").unwrap();
    ui.click(700., 252.);
    ui.press("end x");
    ui.drop_files(vec![file], (1000., 252.));
    ui.press("end y");
    ui.drop_text(" text", (1000., 252.));
    ui.wait(SAVED);
    assert!(
        ui.read("run.md").contains("\nonex filey text\n"),
        "{}",
        ui.read("run.md")
    );
}

#[test]
fn text_and_links_are_dragged_from_the_page() {
    let text = format!("Read [this](https://e.x).\n\n{}", shell("one"));
    let mut ui = Ui::new(&[("run.md", &text)]);
    ui.shot("before-link");
    ui.drag((450., 200.), (700., 303.), Modifiers::default());
    ui.shot("link-dragged");
    ui.wait(SAVED);
    assert!(
        ui.read("run.md").contains("\nonehttps://e.x/\n"),
        "{}",
        ui.read("run.md")
    );
}
