//! `mintswarm-runner tool template render` on the fixture pack under `fixtures/template-render/`
//! and on variants of it written to a temporary directory: the render prints what
//! `TemplateSet::render` gives, pack references, includes, local references and overrides
//! resolve, inputs read by path and prose, `--path` narrows, `--strict` fails on a missing value,
//! `--each` prints the texts `TemplateSet::render_each` gives, and faults and unusable arguments give their exit codes, an empty stdout and stderr lines in
//! the tool's own words.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use mintswarm_config::parse_yaml;
use mintswarm_domain::data_kinds::{IndexedText, TextsData};
use mintswarm_rules::frontmatter;
use mintswarm_rules::template::{Input, Missing, TemplateSet, ValuePath};
use tempfile::TempDir;

const BIN: &str = env!("CARGO_BIN_EXE_mintswarm-runner");

const PREFIX: &str = "template render: ";

/// The fixture directory.
fn fixtures() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/template-render")
}

/// `tool template render` run in `dir` with `args`.
fn render_in(dir: &Path, args: &[&str]) -> Output {
    Command::new(BIN)
        .args(["tool", "template", "render"])
        .args(args)
        .current_dir(dir)
        .output()
        .expect("the runner runs")
}

/// The render of `template` from the fixture definitions and pack with the two fixture inputs,
/// and `extra` arguments.
fn render_fixture(template: &str, extra: &[&str]) -> Output {
    let mut args = vec![
        "--definitions",
        "definitions",
        "--packs",
        "packs",
        "--template",
        template,
        "--with",
        "review=data/review.md",
        "--with",
        "extra=data/extra.json",
    ];
    args.extend(extra);
    render_in(&fixtures(), &args)
}

fn stdout(output: &Output) -> &str {
    std::str::from_utf8(&output.stdout).expect("stdout is UTF-8")
}

fn stderr(output: &Output) -> &str {
    std::str::from_utf8(&output.stderr).expect("stderr is UTF-8")
}

/// Asserts `output` exited with `code` and printed nothing on stdout.
fn assert_failed(output: &Output, code: i32) {
    assert_eq!(output.status.code(), Some(code), "{}", stderr(output));
    assert!(output.stdout.is_empty(), "{}", stdout(output));
}

/// Asserts `output` is one usage refusal: exit 2, an empty stdout and one stderr line.
fn assert_usage(output: &Output) {
    assert_failed(output, 2);
    let lines: Vec<&str> = stderr(output).lines().collect();
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].starts_with(PREFIX), "{lines:?}");
}

/// Copies the directory `from` into `to`.
fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).expect("the directory is made");
    for entry in fs::read_dir(from).expect("the directory reads") {
        let entry = entry.expect("the entry reads");
        let target = to.join(entry.file_name());
        if entry.path().is_dir() {
            copy_dir(&entry.path(), &target);
        } else {
            fs::copy(entry.path(), target).expect("the file is copied");
        }
    }
}

/// Writes `text` at `path`, making its directory.
fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().expect("a parent")).expect("the directory is made");
    fs::write(path, text).expect("the file is written");
}

/// A copy of the fixtures in a temporary directory.
fn copy_fixtures() -> TempDir {
    let dir = TempDir::new().expect("a temporary directory");
    copy_dir(&fixtures(), dir.path());
    dir
}

/// The temporary fixture copy with the pack template `templates/<name>` holding `source`.
fn with_pack_template(name: &str, source: &str) -> TempDir {
    let dir = copy_fixtures();
    write(&dir.path().join("packs/o/p/templates").join(name), source);
    dir
}

#[test]
fn renders_like_template_set_render() {
    let output = render_fixture("@o/p/templates/a.md", &[]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));

    let root = fixtures();
    let read = |path: &str| fs::read_to_string(root.join(path)).expect("the fixture reads");
    let files = BTreeMap::from([
        (
            "pipelines/templates/local.md".to_owned(),
            read("definitions/pipelines/templates/local.md"),
        ),
        (
            "@o/p/templates/a.md".to_owned(),
            read("packs/o/p/templates/a.md"),
        ),
        (
            "@o/p/templates/partials/b.md".to_owned(),
            read("packs/o/p/templates/partials/b.md"),
        ),
    ]);
    let set = TemplateSet::load(files, BTreeMap::new()).expect("the set loads");
    let review = read("data/review.md");
    let (block, body) = frontmatter::split(&review).expect("the review splits");
    let inputs = BTreeMap::from([
        (
            "review".to_owned(),
            Input {
                data: parse_yaml(block).expect("the frontmatter reads"),
                prose: Some(body.to_owned()),
                path: None,
            },
        ),
        (
            "extra".to_owned(),
            Input {
                data: serde_json::from_str(&read("data/extra.json")).expect("the data reads"),
                prose: None,
                path: None,
            },
        ),
    ]);
    let expected = set
        .render("@o/p/templates/a.md", &inputs, Missing::Show)
        .expect("the render succeeds");
    assert_eq!(output.stdout, expected.as_bytes());
}

#[test]
fn pack_reference_and_its_include_render() {
    let output = render_fixture("@o/p/templates/a.md", &[]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let text = stdout(&output);
    assert!(text.starts_with("# Review one\n"), "{text}");
    assert!(text.contains("Count: 3\n"), "{text}");
    assert!(text.ends_with("The partial b marker.\n"), "{text}");
}

#[test]
fn only_template_files_are_loaded() {
    // `a.example.json` and `pipelines/main.yaml` do not parse as templates.
    let output = render_fixture("@o/p/templates/partials/b.md", &[]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(stdout(&output), "The partial b marker.\n");
}

#[test]
fn local_template_keyed_by_local_reference() {
    let output = render_fixture("pipelines/templates/local.md", &[]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(stdout(&output), "Local extra\n");
}

#[test]
fn dot_named_roots_load() {
    let dir = TempDir::new().expect("a temporary directory");
    copy_dir(
        &fixtures().join("definitions"),
        &dir.path().join(".mintswarm"),
    );
    copy_dir(&fixtures().join("packs"), &dir.path().join(".packs"));
    copy_dir(&fixtures().join("data"), &dir.path().join("data"));
    for template in ["pipelines/templates/local.md", "@o/p/templates/a.md"] {
        let output = render_in(
            dir.path(),
            &[
                "--definitions",
                ".mintswarm",
                "--packs",
                ".packs",
                "--template",
                template,
                "--with",
                "review=data/review.md",
                "--with",
                "extra=data/extra.json",
            ],
        );
        assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
        assert!(!output.stdout.is_empty(), "{template}");
    }
}

#[test]
fn artefact_fields_by_path_and_body_through_prose() {
    let dir = with_pack_template(
        "fields.md",
        "{{ r.title }}|{{ r.items[1] }}\n{{ r | prose }}{{ r }}\n",
    );
    let output = render_in(
        dir.path(),
        &[
            "--definitions",
            "definitions",
            "--packs",
            "packs",
            "--template",
            "@o/p/templates/fields.md",
            "--with",
            "r=data/review.md",
        ],
    );
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let text = stdout(&output);
    let (head, rest) = text.split_once('\n').expect("two lines");
    assert_eq!(head, "Review one|second");
    let (prose, whole) = rest
        .split_once("The body of the review.\n")
        .expect("the body prints through prose");
    assert_eq!(prose, "");
    assert!(whole.contains("Review one"), "{whole}");
    assert!(whole.contains("first"), "{whole}");
    assert!(!whole.contains("The body"), "{whole}");
}

#[test]
fn path_narrows_and_bad_paths_are_usage_errors() {
    let dir = with_pack_template("first.md", "{{ r[0] }}\n");
    write(
        &dir.path().join("packs/o/p/templates/whole.md"),
        "{{ r }}\n",
    );
    let run = |template: &str, extra: &[&str]| {
        let mut args = vec![
            "--definitions",
            "definitions",
            "--packs",
            "packs",
            "--template",
            template,
            "--with",
            "r=data/review.md",
        ];
        args.extend(extra);
        render_in(dir.path(), &args)
    };

    let output = run("@o/p/templates/first.md", &["--path", "r=items"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(stdout(&output), "first\n");

    let output = run("@o/p/templates/whole.md", &["--path", r#"r=map["a=b"]"#]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(stdout(&output), "keyed\n");

    for path in ["r=items[", "other=x"] {
        assert_usage(&run("@o/p/templates/first.md", &["--path", path]));
    }
}

#[test]
fn missing_value_shows_or_fails_under_strict() {
    let dir = with_pack_template("missing.md", "Title {{ r.title }}\nNope {{ r.nope }}\n");
    let run = |extra: &[&str]| {
        let mut args = vec![
            "--definitions",
            "definitions",
            "--packs",
            "packs",
            "--template",
            "@o/p/templates/missing.md",
            "--with",
            "r=data/review.md",
        ];
        args.extend(extra);
        render_in(dir.path(), &args)
    };

    let output = run(&[]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(stdout(&output), "Title Review one\nNope [undefined]\n");

    let output = run(&["--strict"]);
    assert_failed(&output, 1);
    let lines: Vec<&str> = stderr(&output).lines().collect();
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert!(lines[0].starts_with(PREFIX), "{lines:?}");
    assert!(lines[0].contains("missing_value"), "{lines:?}");
    assert!(
        lines[0].contains("`@o/p/templates/missing.md`"),
        "{lines:?}"
    );
    assert!(lines[0].contains("(line 2)"), "{lines:?}");
    assert!(lines[1].starts_with(PREFIX), "{lines:?}");

    let output = run(&["--strict", "--path", "r=nope"]);
    assert_failed(&output, 1);
    let lines: Vec<&str> = stderr(&output).lines().collect();
    assert_eq!(
        lines,
        ["template render: missing_value: the input `r` has no value at `nope`"]
    );
}

/// The `--each` template's source.
const EACH_SOURCE: &str = "{{ index }}: {{ item }}";

/// `tool template render` of the `--each` template in `dir` over the fixture review, with
/// `extra` arguments.
fn render_each_in(dir: &Path, extra: &[&str]) -> Output {
    let mut args = vec![
        "--definitions",
        "definitions",
        "--packs",
        "packs",
        "--template",
        "@o/p/templates/each.md",
        "--with",
        "review=data/review.md",
    ];
    args.extend(extra);
    render_in(dir, &args)
}

#[test]
fn each_prints_the_texts_render_each_gives() {
    let dir = with_pack_template("each.md", EACH_SOURCE);
    let output = render_each_in(dir.path(), &["--each", "review.items"]);
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    let text = stdout(&output);
    let json = text.strip_suffix('\n').expect("one closing line break");
    assert!(!json.contains('\n'), "{text}");
    let texts: TextsData = serde_json::from_str(json).expect("stdout is the texts kind");
    assert_eq!(
        texts,
        TextsData {
            texts: vec![
                IndexedText {
                    index: 0,
                    body: "0: first".to_owned(),
                },
                IndexedText {
                    index: 1,
                    body: "1: second".to_owned(),
                },
            ],
        }
    );

    let set = TemplateSet::load(
        BTreeMap::from([("@o/p/templates/each.md".to_owned(), EACH_SOURCE.to_owned())]),
        BTreeMap::new(),
    )
    .expect("the set loads");
    let review = fs::read_to_string(dir.path().join("data/review.md")).expect("the review reads");
    let (block, body) = frontmatter::split(&review).expect("the review splits");
    let inputs = BTreeMap::from([(
        "review".to_owned(),
        Input {
            data: parse_yaml(block).expect("the frontmatter reads"),
            prose: Some(body.to_owned()),
            path: None,
        },
    )]);
    let expected = set
        .render_each(
            "@o/p/templates/each.md",
            &inputs,
            &ValuePath::parse("review.items").expect("the path parses"),
            Missing::Show,
        )
        .expect("the render succeeds");
    assert_eq!(texts, expected);

    let again = render_each_in(dir.path(), &["--each", "review.items"]);
    assert_eq!(again.stdout, output.stdout);
}

#[test]
fn each_path_that_misses_or_names_no_list_fails_in_both_modes() {
    let dir = with_pack_template("each.md", EACH_SOURCE);
    for path in ["review.nope", "review.title"] {
        for strict in [false, true] {
            let mut extra = vec!["--each", path];
            if strict {
                extra.push("--strict");
            }
            let output = render_each_in(dir.path(), &extra);
            assert_failed(&output, 1);
            let lines: Vec<&str> = stderr(&output).lines().collect();
            assert_eq!(
                lines,
                [format!(
                    "template render: missing_value: the `each` path `{path}` names no list"
                )],
                "{path} strict={strict}"
            );
        }
    }
}

#[test]
fn each_arguments_that_do_not_read_are_usage_errors() {
    let dir = with_pack_template("each.md", EACH_SOURCE);
    for extra in [
        &["--each", "review.items", "--with", "item=data/review.md"][..],
        &["--each", "review.items", "--with", "index=data/extra.json"],
        &["--each", "review.items", "--each", "review.items"],
        &["--each", "review.items["],
    ] {
        let output = render_each_in(dir.path(), extra);
        assert_usage(&output);
        assert!(stderr(&output).contains("usage: "), "{extra:?}");
    }
}

#[test]
fn override_replaces_pack_file() {
    let dir = copy_fixtures();
    write(
        &dir.path()
            .join("definitions/pipelines/overrides/o/p/templates/a.md"),
        "The override of a.\n",
    );
    let output = render_in(
        dir.path(),
        &[
            "--definitions",
            "definitions",
            "--packs",
            "packs",
            "--template",
            "@o/p/templates/a.md",
            "--with",
            "review=data/review.md",
        ],
    );
    assert_eq!(output.status.code(), Some(0), "{}", stderr(&output));
    assert_eq!(stdout(&output), "The override of a.\n");
}

#[test]
fn parse_fault_names_template_and_line() {
    let dir = with_pack_template("broken.md", "one\ntwo\n{% if %}\nfour\nfive\n");
    let output = render_in(
        dir.path(),
        &[
            "--definitions",
            "definitions",
            "--packs",
            "packs",
            "--template",
            "@o/p/templates/a.md",
            "--with",
            "review=data/review.md",
        ],
    );
    assert_failed(&output, 1);
    let lines: Vec<&str> = stderr(&output).lines().collect();
    assert_eq!(lines.len(), 2, "{lines:?}");
    assert_eq!(
        lines[0],
        "template render: the template `@o/p/templates/broken.md` does not parse (line 3)"
    );
    assert!(lines[1].starts_with(PREFIX), "{lines:?}");
}

#[test]
fn name_value_operands_are_checked() {
    for with in ["review", "=data/review.md", "review="] {
        let output = render_in(
            &fixtures(),
            &[
                "--definitions",
                "definitions",
                "--packs",
                "packs",
                "--template",
                "@o/p/templates/a.md",
                "--with",
                with,
            ],
        );
        assert_usage(&output);
    }
}

#[test]
fn unknown_template_is_unusable() {
    let output = render_fixture("@o/p/templates/nope.md", &[]);
    assert_usage(&output);
    assert!(stderr(&output).contains("`@o/p/templates/nope.md`"));
}

#[test]
fn unknown_input_extension_is_unusable() {
    let dir = copy_fixtures();
    write(&dir.path().join("data/notes.txt"), "text\n");
    let output = render_in(
        dir.path(),
        &[
            "--definitions",
            "definitions",
            "--packs",
            "packs",
            "--template",
            "@o/p/templates/a.md",
            "--with",
            "n=data/notes.txt",
        ],
    );
    assert_usage(&output);
}

#[test]
fn unknown_or_missing_tool_name_is_refused() {
    for args in [&["tool", "template"][..], &["tool", "template", "draw"]] {
        let output = Command::new(BIN)
            .args(args)
            .output()
            .expect("the runner runs");
        assert_failed(&output, 2);
        assert!(
            stderr(&output).starts_with("template: "),
            "{}",
            stderr(&output)
        );
    }
}
