//! Parsing and writing runbooks, against the same fixtures as the original app's tests.

use std::fs;
use std::path::{Path, PathBuf};

use runbook::format::{create_cell, parse, serialize};
use runbook::types::{Cell, CellType, LineEnding, Runbook};

fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}
fn load(name: &str) -> (String, Runbook) {
    let text = fs::read_to_string(fixtures().join(name)).unwrap();
    let runbook = parse(&text, &Path::new("/runbooks").join(name));
    (text, runbook)
}
fn read(text: &str) -> Runbook {
    parse(text, Path::new("/runbooks/x.md"))
}
fn shell_cells(runbook: &Runbook) -> Vec<&Cell> {
    runbook
        .cells
        .iter()
        .filter(|cell| cell.kind == CellType::Shell)
        .collect()
}
fn sources(runbook: &Runbook) -> Vec<&str> {
    runbook
        .cells
        .iter()
        .map(|cell| cell.source.as_str())
        .collect()
}
fn kinds(runbook: &Runbook) -> String {
    let letter = |cell: &Cell| {
        if cell.kind == CellType::Shell {
            's'
        } else {
            'm'
        }
    };
    runbook.cells.iter().map(letter).collect()
}
fn tags(tags: &[&str]) -> Vec<String> {
    tags.iter().map(|tag| (*tag).to_owned()).collect()
}

#[test]
fn every_fixture_is_stable_after_the_first_save() {
    for entry in fs::read_dir(fixtures()).unwrap() {
        let name = entry.unwrap().file_name().into_string().unwrap();
        let (_, runbook) = load(&name);
        let once = serialize(&runbook);
        assert_eq!(serialize(&parse(&once, &runbook.path)), once, "{name}");
    }
}

#[test]
fn normalized_files_are_written_back_byte_for_byte() {
    for name in [
        "no-frontmatter.md",
        "frontmatter-simple.md",
        "non-bash-blocks.md",
        "sh-shell-info.md",
        "crlf.md",
        "frontmatter-comments.md",
        "empty.md",
    ] {
        let (text, runbook) = load(name);
        assert_eq!(serialize(&runbook), text, "{name}");
    }
}

#[test]
fn splits_markdown_and_shell_cells() {
    let (_, runbook) = load("no-frontmatter.md");
    assert_eq!(kinds(&runbook), "msms");
    assert_eq!(
        sources(&runbook),
        [
            "Restart PipeWire first; this fixes it most of the time.",
            "systemctl --user restart pipewire pipewire-pulse wireplumber",
            "If that didn't work, check the sinks:",
            "pactl list short sinks",
        ]
    );
    let ids: Vec<&str> = shell_cells(&runbook)
        .iter()
        .map(|cell| cell.id.as_str())
        .collect();
    assert_eq!(ids, ["a1b2c3d4", "e5f6g7h8"]);
    assert_eq!(
        (runbook.title.as_str(), runbook.tags.len()),
        ("no-frontmatter", 0)
    );
    assert_eq!(runbook.frontmatter_raw, None);
}

#[test]
fn reads_title_and_tags_and_keeps_the_yaml() {
    let (_, runbook) = load("frontmatter-simple.md");
    assert_eq!(runbook.title, "Fix audio after kernel update");
    assert_eq!(runbook.tags, tags(&["audio", "pipewire"]));
    assert_eq!(
        runbook.frontmatter_raw.as_deref(),
        Some("title: Fix audio after kernel update\ntags: [audio, pipewire]\nauthor: mhd")
    );
    let (_, runbook) = load("frontmatter-comments.md");
    assert_eq!(runbook.title, "Restart networking");
    assert_eq!(runbook.tags, tags(&["network", "systemd"]));
}

#[test]
fn gives_shell_cells_ids_and_writes_them() {
    let (_, runbook) = load("missing-ids.md");
    let saved = serialize(&runbook);
    let ids: Vec<String> = shell_cells(&runbook)
        .iter()
        .map(|cell| cell.id.clone())
        .collect();
    assert_eq!(ids.len(), 2);
    assert_ne!(ids[0], ids[1]);
    for id in &ids {
        assert_eq!(id.len(), 8);
        assert!(saved.contains(&format!("```bash {{id={id}}}")));
    }
    let again = parse(&saved, &runbook.path);
    let kept: Vec<String> = shell_cells(&again)
        .iter()
        .map(|cell| cell.id.clone())
        .collect();
    assert_eq!(kept, ids);
}

#[test]
fn other_code_blocks_stay_in_markdown_cells() {
    let (_, runbook) = load("non-bash-blocks.md");
    assert_eq!(kinds(&runbook), "msm");
    assert!(sources(&runbook)[0].contains("```python\nprint(\"not a shell cell\")\n```"));
    assert!(sources(&runbook)[0].contains("```\nplain block, no language\n```"));
    assert_eq!(
        sources(&runbook)[2],
        "```console\n$ not a shell cell either\n```"
    );
}

#[test]
fn accepts_sh_and_shell_and_keeps_other_attributes() {
    let (_, runbook) = load("sh-shell-info.md");
    let found: Vec<(&str, &str)> = shell_cells(&runbook)
        .iter()
        .map(|cell| (cell.id.as_str(), cell.info.as_deref().unwrap()))
        .collect();
    assert_eq!(
        found,
        [
            ("aaaa1111", "sh"),
            ("bbbb2222", "shell title=x"),
            ("cccc3333", "bash title=\"Check sinks\""),
        ]
    );
}

#[test]
fn reads_and_writes_crlf() {
    let (_, mut runbook) = load("crlf.md");
    assert_eq!(runbook.line_ending, LineEnding::CrLf);
    assert_eq!(runbook.title, "Windows line endings");
    assert_eq!(
        sources(&runbook),
        ["First paragraph.\nSecond line.", "echo one\necho two"]
    );
    runbook
        .cells
        .push(create_cell(CellType::Markdown, "Added\nlater"));
    let saved = serialize(&runbook);
    assert!(!saved.replace("\r\n", "").contains('\n'));
    assert!(saved.ends_with("later\r\n"));
    assert_eq!(read("just text").line_ending, LineEnding::Lf);
}

#[test]
fn normalizes_messy_spacing_and_ids() {
    let (_, runbook) = load("messy-spacing.md");
    assert_eq!(kinds(&runbook), "mssm");
    assert_eq!(
        sources(&runbook),
        [
            "Intro text.",
            "echo a",
            "echo b",
            "outro, no trailing newline"
        ]
    );
    assert_eq!(runbook.cells[1].info.as_deref(), Some("bash title=x extra"));
    assert_eq!(
        serialize(&runbook),
        "Intro text.\n\n```bash title=x extra {id=abcd1234}\necho a\n```\n\n\
         ```bash {id=efgh5678}\necho b\n```\n\noutro, no trailing newline\n"
    );
}

#[test]
fn ids_are_unique() {
    let runbook =
        read("```bash {id=same1234}\necho a\n```\n\n```bash {id=same1234}\necho b\n```\n");
    assert_eq!(runbook.cells[0].id, "same1234");
    assert_ne!(runbook.cells[1].id, "same1234");

    let runbook = read("```bash {id=aaaaaaaa} {id=bbbbbbbb}\necho\n```\n");
    assert_eq!(runbook.cells[0].id, "aaaaaaaa");
    assert_eq!(serialize(&runbook), "```bash {id=aaaaaaaa}\necho\n```\n");
}

#[test]
fn what_is_not_frontmatter_is_markdown() {
    let text = "---\n\n# Heading\n\nText\n\n---\n\nMore\n";
    let runbook = read(text);
    assert_eq!(runbook.frontmatter_raw, None);
    assert_eq!(sources(&runbook), [text.trim_end()]);

    let runbook = read("---\ntitle: [oops\n---\n\nBody\n");
    assert_eq!(runbook.frontmatter_raw, None);
    assert!(runbook.cells[0].source.contains("title: [oops"));
}

#[test]
fn aliases_are_never_expanded_or_read() {
    let list = |item: &str| format!("[{}]", [item; 20].join(", "));
    let yaml = format!(
        "title: Aliases\na: &a {}\nb: &b {}\nc: &c {}\nd: {}",
        list("x"),
        list("*a"),
        list("*b"),
        list("*c")
    );
    let mut runbook = read(&format!("---\n{yaml}\n---\n\nBody\n"));
    assert_eq!(runbook.title, "Aliases");
    assert_eq!(runbook.frontmatter_raw.as_deref(), Some(yaml.as_str()));
    runbook.title = "Renamed".into();
    let yaml = yaml.replace("title: Aliases", "title: Renamed");
    assert_eq!(serialize(&runbook), format!("---\n{yaml}\n---\n\nBody\n"));

    let runbook = read("---\nname: &n Shared\ntitle: *n\ntags: [real, *n]\n---\n");
    assert_eq!(runbook.title, "x");
    assert_eq!(runbook.tags, tags(&["real"]));
}

#[test]
fn finds_frontmatter_after_a_bom() {
    let runbook = read("\u{FEFF}---\ntitle: T\n---\n\nBody\n");
    assert_eq!(runbook.title, "T");
    assert_eq!(sources(&runbook), ["Body"]);
}

#[test]
fn only_top_level_fences_are_cells() {
    let (_, runbook) = load("containers.md");
    assert_eq!(kinds(&runbook), "mssm");
    let found = sources(&runbook);
    assert!(found[0].contains("   ```bash\n   sudo apt update\n   ```"));
    assert!(found[0].contains("> ```bash\n> rm -rf /tmp/cache\n> ```"));
    assert!(found[3].contains("    ```bash\n    echo indented four spaces"));
    let shell: Vec<(&str, &str)> = shell_cells(&runbook)
        .iter()
        .map(|cell| (cell.id.as_str(), cell.source.as_str()))
        .collect();
    assert_eq!(
        shell,
        [
            ("top00001", "echo top level"),
            ("ind00003", "echo indented three spaces")
        ]
    );
}

#[test]
fn accepts_tildes_and_longer_fences() {
    let (_, runbook) = load("nested-fences.md");
    let found: Vec<(&str, &str)> = shell_cells(&runbook)
        .iter()
        .map(|cell| (cell.id.as_str(), cell.source.as_str()))
        .collect();
    assert_eq!(
        found,
        [
            (
                "nest0001",
                "cat > README.md <<'MD'\n```sh\nmake install\n```\nMD"
            ),
            ("tild0001", "cat <<'MD'\n```\ninside\n```\nMD"),
            ("long0001", "echo closed by five"),
        ]
    );
    let saved = serialize(&runbook);
    assert!(saved.contains("````bash {id=nest0001}\n"));
    assert!(saved.contains("````sh {id=tild0001}\n"));
    assert!(saved.contains("```bash {id=long0001}\necho closed by five\n```\n"));
}

#[test]
fn an_unclosed_fence_takes_the_rest_of_the_file() {
    let (_, runbook) = load("unclosed-fence.md");
    let last = runbook.cells.last().unwrap();
    assert_eq!(
        (last.id.as_str(), last.source.as_str()),
        ("open0001", "echo one\n\necho two")
    );
    assert!(serialize(&runbook).ends_with("echo two\n```\n"));
}

#[test]
fn reads_files_with_nothing_or_only_metadata() {
    let (_, runbook) = load("empty.md");
    assert_eq!((runbook.title.as_str(), runbook.cells.len()), ("empty", 0));
    assert_eq!(serialize(&runbook), "");
    for text in ["---\ntitle: Only metadata\n---\n", "---\n---\n"] {
        let runbook = read(text);
        assert!(runbook.cells.is_empty());
        assert_eq!(serialize(&runbook), text);
    }
}

#[test]
fn reads_scalars_as_written() {
    let runbook = read("---\ntitle: 1.10\ntags: audio\n---\n");
    assert_eq!(
        (runbook.title.as_str(), runbook.tags),
        ("1.10", tags(&["audio"]))
    );
    assert_eq!(
        read("---\ntags: [2024, true, ~]\n---\n").tags,
        tags(&["2024", "true"])
    );
    let runbook = read("---\ntitle:\ntags:\n---\n");
    assert_eq!((runbook.title.as_str(), runbook.tags.len()), ("x", 0));
}

#[test]
fn writes_frontmatter_only_when_there_is_something_to_say() {
    let mut runbook = parse("Hello.\n", Path::new("/runbooks/hello.md"));
    assert_eq!(serialize(&runbook), "Hello.\n");
    runbook.title = "Hello world".into();
    runbook.tags = tags(&["a", "b"]);
    assert_eq!(
        serialize(&runbook),
        "---\ntitle: Hello world\ntags: [a, b]\n---\n\nHello.\n"
    );
}

#[test]
fn changes_only_the_edited_entry() {
    let (text, mut runbook) = load("frontmatter-simple.md");
    runbook.title = "Fix audio".into();
    let text = text.replace("title: Fix audio after kernel update", "title: Fix audio");
    assert_eq!(serialize(&runbook), text);
    runbook.tags = tags(&["audio"]);
    assert_eq!(
        serialize(&runbook),
        text.replace("tags: [audio, pipewire]", "tags: [audio]")
    );

    let (text, mut runbook) = load("frontmatter-comments.md");
    runbook.title = "Restart NetworkManager".into();
    let text = text.replace("\"Restart networking\"", "\"Restart NetworkManager\"");
    assert_eq!(serialize(&runbook), text);
    runbook.tags = tags(&["network"]);
    assert_eq!(serialize(&runbook), text.replace("  - systemd\n", ""));
}

#[test]
fn rewrites_tags_and_titles_in_style() {
    let save = |text: &str, change: fn(&mut Runbook)| {
        let mut runbook = read(text);
        change(&mut runbook);
        serialize(&runbook)
    };
    assert_eq!(
        save("---\ntags: [a] # why\n---\n", |r| r.tags =
            tags(&["a", "b"])),
        "---\ntags: [a, b] # why\n---\n"
    );
    assert_eq!(
        save("---\ntags: audio\n---\n", |r| r.tags =
            tags(&["audio", "pipewire"])),
        "---\ntags: [audio, pipewire]\n---\n"
    );
    let saved = save("---\ntitle: 2024\n---\n", |r| r.title = "2025".into());
    assert_eq!(saved, "---\ntitle: \"2025\"\n---\n");
    assert_eq!(read(&saved).title, "2025");
}

#[test]
fn uses_tildes_when_the_info_has_a_backtick() {
    let saved = serialize(&read("~~~bash title=`x` {id=abcdabcd}\necho\n~~~~\n"));
    assert_eq!(saved, "~~~bash title=`x` {id=abcdabcd}\necho\n~~~\n");
    assert_eq!(read(&saved).cells.len(), 1);
}

#[test]
fn new_shell_cells_are_bash_and_may_be_empty() {
    let cell = create_cell(CellType::Shell, "ls");
    let mut runbook = read("");
    runbook.cells.push(cell.clone());
    assert_eq!(
        serialize(&runbook),
        format!("```bash {{id={}}}\nls\n```\n", cell.id)
    );
    runbook.cells = vec![create_cell(CellType::Shell, "")];
    assert_eq!(read(&serialize(&runbook)).cells, runbook.cells);
}

#[test]
fn an_empty_block_ends_at_the_last_marker_it_can() {
    // What follows is no frontmatter then, so all of it is Markdown.
    for text in ["---\n---\n---\n", "---\n---\nOne\n\n---\n\nTwo\n"] {
        let runbook = parse(text, Path::new("/a/b.md"));
        assert_eq!(runbook.frontmatter_raw, None);
        assert_eq!(serialize(&runbook), text);
    }
    let runbook = parse("---\n---\ntitle: One\n---\nText\n", Path::new("/a/b.md"));
    assert_eq!(runbook.title, "One");
}

#[test]
fn spaces_at_the_very_end_are_no_line_of_a_cell() {
    let runbook = parse("```bash\nls\n  ", Path::new("/a/b.md"));
    assert_eq!(runbook.cells[0].source, "ls");
}
