//! The gate paths rule's argument coverage: each Python, shell and command-word load site
//! reported when the gate's `paths` miss it and silent when they cover it, transitive loads, data
//! that is not a load, `NAME=path` values, the directory rule, the `build/` exemption, undeclared
//! gates, the word after `cargo` and its global flags read as a subcommand and never a load, the
//! config never covered implicitly, case-insensitive matching, and sorted,
//! deduplicated findings. The lexers are checked on the shapes the dogfood scripts use:
//! docstrings that hold paths, comments that hold `HERE / "x"` and line continuations.

use std::collections::BTreeMap;

use mintswarm_config::{CONFIG_FILE, Crates, DEFINITIONS_DIR, RunGate};
use mintswarm_rules::exit::Unusable;
use mintswarm_rules::gate_paths::{Finding, Inputs, Site, findings};
use mintswarm_rules::gate_select::load;

/// The paths of the config's source documents: the one transitional `config.yaml`.
fn sources() -> Vec<String> {
    vec![format!("{DEFINITIONS_DIR}/{CONFIG_FILE}")]
}

/// The sections every config needs besides `pipeline.gates`.
const PIPELINE: &str = "components: {}
pipeline:
  plan:
    approval:
      mode: human
      limits: { files: 10, lines: 500, new_files: 3 }
  plan-review: { max_rounds: 3 }
  design-review: { max_rounds: 3 }
  decomposition-review: { max_rounds: 3 }
  review: { max_rounds: 5 }
  landing:
    mode: human
    footprint: { lines_factor: 1.5 }
";

/// One gate: its name, its command and its `paths`, if any.
type GateSpec<'a> = (&'a str, &'a str, Option<&'a [&'a str]>);

/// The YAML list `items`, each quoted.
fn list(items: &[&str]) -> String {
    let items: Vec<String> = items
        .iter()
        .map(|item| serde_json::to_string(item).expect("a string"))
        .collect();
    format!("[{}]", items.join(", "))
}

/// The findings, as printed, of the config with `gates`, then a `whitespace` gate without paths,
/// and `run_all` over the tracked `files`.
fn report(gates: &[GateSpec<'_>], run_all: &[&str], files: &[(&str, &str)]) -> Vec<String> {
    let mut yaml = format!(
        "{PIPELINE}  gates:\n    run_all: {}\n    run:\n",
        list(run_all)
    );
    for (name, command, paths) in gates {
        yaml.push_str(&format!(
            "      - name: {name}\n        command: {}\n",
            serde_json::to_string(command).expect("a string")
        ));
        if let Some(paths) = paths {
            yaml.push_str(&format!("        paths: {}\n", list(paths)));
        }
    }
    // The schema needs a gate without paths; it covers everything, so it reports nothing.
    yaml.push_str("      - name: whitespace\n        command: \"true\"\n");
    let sources = sources();
    let config = load(&sources[0], yaml.as_bytes()).expect("the config loads");
    run(Inputs::new(&config, &sources), files)
        .iter()
        .map(Finding::to_string)
        .collect()
}

/// The findings of `inputs` over the tracked `files`, read from memory, with no workspace
/// members.
fn run(inputs: Inputs<'_>, files: &[(&str, &str)]) -> Vec<Finding> {
    let contents: BTreeMap<&str, &str> = files.iter().copied().collect();
    let names: Vec<String> = contents.keys().map(|name| (*name).to_owned()).collect();
    let mut read = |path: &str| -> Result<Option<Vec<u8>>, Unusable> {
        Ok(contents.get(path).map(|text| text.as_bytes().to_vec()))
    };
    findings(inputs, &[], &names, &mut read).expect("findings")
}

/// The coverage findings, as printed, of the gates `gates` with `run_all` over the tracked
/// `files`; with no members, the package names of `crates` are not checked here.
fn report_gates(gates: &[RunGate], run_all: &[String], files: &[(&str, &str)]) -> Vec<String> {
    let crate_inputs = BTreeMap::new();
    let sources = sources();
    let inputs = Inputs {
        run: gates,
        run_all,
        crate_inputs: &crate_inputs,
        sources: &sources,
    };
    run(inputs, files)
        .iter()
        .filter(|finding| matches!(finding, Finding::Uncovered { .. }))
        .map(Finding::to_string)
        .collect()
}

/// A gate `g` running `command`, with `paths` and `crates`.
fn gate(command: &str, paths: Option<&[&str]>, crates: Option<&[&str]>) -> RunGate {
    let owned = |items: &[&str]| items.iter().map(|item| (*item).to_owned()).collect();
    RunGate {
        name: "g".to_owned(),
        command: command.to_owned(),
        timeout: 1800,
        paths: paths.map(owned),
        crates: crates.map(|names| Crates::List(owned(names))),
        cache: true,
    }
}

/// The finding line for `path` in gate `gate`, loaded at `site`.
fn line(gate: &str, path: &str, site: &str) -> String {
    format!("{gate}: {path} is not covered by its paths, loaded at {site}")
}

/// The command that runs `script`.
fn command(script: &str) -> String {
    if script.ends_with(".sh") {
        format!("bash {script}")
    } else {
        format!("python3 {script}")
    }
}

/// `script` with `text`, run by gate `g`, loads `target` at `site`: reported while the gate's
/// paths name only the script, and silent once they name the target too.
fn loads(script: &str, text: &str, target: &str, site: &str) {
    let files = [(script, text), (target, "data\n")];
    let command = command(script);
    assert_eq!(
        report(&[("g", &command, Some(&[script]))], &[], &files),
        [line("g", target, site)],
        "uncovered {target}"
    );
    assert_eq!(
        report(&[("g", &command, Some(&[script, target]))], &[], &files),
        Vec::<String>::new(),
        "covered {target}"
    );
}

#[test]
fn spec_from_file_location_with_a_literal() {
    loads(
        "tools/a.py",
        "import importlib.util\n\
         spec = importlib.util.spec_from_file_location(\"b\", \"lib/b.py\")\n",
        "lib/b.py",
        "tools/a.py:2",
    );
}

#[test]
fn spec_from_file_location_with_a_constant() {
    // The constant's definition is itself a load at line 3, which sorts first.
    loads(
        "tools/a.py",
        "from pathlib import Path\n\
         HERE = Path(__file__).resolve().parent\n\
         FLOOR = HERE.parent / \"lib\" / \"floor.py\"\n\
         spec = importlib.util.spec_from_file_location(\"floor\", FLOOR)\n",
        "lib/floor.py",
        "tools/a.py:3",
    );
}

#[test]
fn subprocess_argv_entries() {
    loads(
        "tools/a.py",
        "import subprocess\n\
         subprocess.run([\"python3\", \"lib/b.py\"], check=True)\n",
        "lib/b.py",
        "tools/a.py:2",
    );
    loads(
        "tools/a.py",
        "import subprocess, sys\n\
         subprocess.check_output(\n    [\n        sys.executable,\n        \"lib/b.py\",\n    ]\n)\n",
        "lib/b.py",
        "tools/a.py:5",
    );
}

#[test]
fn subprocess_argv_constants_and_str() {
    let script = "from pathlib import Path\n\
                  import subprocess\n\
                  ROOT = Path(__file__).resolve().parents[1]\n\
                  TOOL = ROOT / \"lib\" / \"b.py\"\n\
                  subprocess.run([\"python3\", str(TOOL)])\n";
    // TOOL's definition sorts before the argv entry.
    loads("tools/a.py", script, "lib/b.py", "tools/a.py:4");
}

#[test]
fn chain_on_file() {
    loads(
        "tools/a.py",
        "from pathlib import Path\n\
         text = (Path(__file__).parent / \"c.txt\").read_text()\n",
        "tools/c.txt",
        "tools/a.py:2",
    );
    loads(
        "tools/a.py",
        "import pathlib\n\
         text = pathlib.Path(__file__).resolve().parent.parent / \"lib/c.txt\"\n",
        "lib/c.txt",
        "tools/a.py:2",
    );
}

#[test]
fn chain_on_here() {
    loads(
        "tools/a.py",
        "from pathlib import Path\n\
         HERE = Path(__file__).resolve().parent\n\
         \n\
         def main():\n    return HERE / \"c.txt\"\n",
        "tools/c.txt",
        "tools/a.py:5",
    );
}

#[test]
fn constants_like_floor() {
    loads(
        "tools/sub/a.py",
        "from pathlib import Path\n\
         ROOT = Path(__file__).resolve().parents[2]\n\
         FLOOR = ROOT / \"lib\" / \"floor.py\"\n",
        "lib/floor.py",
        "tools/sub/a.py:3",
    );
}

#[test]
fn a_fixtures_directory_loads_its_files_without_reading_them() {
    let files = [
        (
            "tools/a.py",
            "from pathlib import Path\n\
             HERE = Path(__file__).resolve().parent\n\
             FIXTURES = HERE / \"fixtures\"\n",
        ),
        ("tools/fixtures/one.txt", "1\n"),
        (
            "tools/fixtures/two.py",
            "import subprocess\nsubprocess.run([\"python3\", \"lib/b.py\"])\n",
        ),
        ("lib/b.py", "\n"),
    ];
    assert_eq!(
        report(
            &[("g", "python3 tools/a.py", Some(&["tools/a.py"]))],
            &[],
            &files
        ),
        [
            line("g", "tools/fixtures/one.txt", "tools/a.py:3"),
            line("g", "tools/fixtures/two.py", "tools/a.py:3"),
        ]
    );
    assert!(
        report(
            &[("g", "python3 tools/a.py", Some(&["tools/**"]))],
            &[],
            &files
        )
        .is_empty()
    );
}

#[test]
fn with_name() {
    loads(
        "tools/a.py",
        "from pathlib import Path\n\
         spec = spec_from_file_location(\"e\", Path(__file__).with_name(\"errors.py\"))\n",
        "tools/errors.py",
        "tools/a.py:2",
    );
    loads(
        "tools/a.py",
        "from pathlib import Path\n\
         PACK = Path(__file__).with_name(\"packs\") / \"pack.py\"\n",
        "tools/packs/pack.py",
        "tools/a.py:2",
    );
}

#[test]
fn shell_source_and_dot() {
    loads(
        "tools/a.sh",
        "#!/usr/bin/env bash\nset -eu\nsource lib/common.sh\n",
        "lib/common.sh",
        "tools/a.sh:3",
    );
    // From the script's own directory first.
    loads(
        "tools/a.sh",
        "set -eu; . ./common.sh # shared helpers\n",
        "tools/common.sh",
        "tools/a.sh:1",
    );
}

#[test]
fn shell_bash_and_python3() {
    loads(
        "tools/a.sh",
        "echo start && bash -e -u lib/b.sh\n",
        "lib/b.sh",
        "tools/a.sh:1",
    );
    loads(
        "tools/a.sh",
        "if true; then\n  :\nelse python3 -I lib/b.py; fi\n",
        "lib/b.py",
        "tools/a.sh:3",
    );
    // An option's own argument is not the script.
    loads(
        "tools/a.sh",
        "bash -o pipefail lib/b.sh\n",
        "lib/b.sh",
        "tools/a.sh:1",
    );
    loads(
        "tools/a.sh",
        "python3 -W error lib/b.py\n",
        "lib/b.py",
        "tools/a.sh:1",
    );
    // `-c` and `-m` run no script file.
    let files = [
        (
            "tools/a.sh",
            "bash -c lib/b.sh\npython3 -c lib/b.py\npython3 -m lib/b.py\n",
        ),
        ("lib/b.sh", "\n"),
        ("lib/b.py", "\n"),
    ];
    assert!(
        report(
            &[("g", "bash tools/a.sh", Some(&["tools/a.sh"]))],
            &[],
            &files
        )
        .is_empty()
    );
}

#[test]
fn shell_paths_must_be_literal_at_a_command_position() {
    let files = [
        (
            "tools/a.sh",
            "source \"$here/lib/b.sh\"\n\
             echo bash lib/b.sh\n\
             # source lib/b.sh\n\
             bash lib/*.sh\n\
             printf '%s' 'source lib/b.sh'\n",
        ),
        ("lib/b.sh", "\n"),
    ];
    assert!(
        report(
            &[("g", "bash tools/a.sh", Some(&["tools/a.sh"]))],
            &[],
            &files
        )
        .is_empty()
    );
}

#[test]
fn command_words() {
    let files = [
        ("tools/a.py", "\n"),
        ("lib/data.txt", "\n"),
        ("api/proto/a.proto", "\n"),
        ("api/proto/b.proto", "\n"),
        ("web/run.sh", "\n"),
    ];
    let command = "python3 tools/a.py lib/data.txt && buf lint api/proto && cd ./web && ./run.sh";
    assert_eq!(
        report(&[("g", command, Some(&["tools/**"]))], &[], &files),
        [
            line("g", "api/proto/", "command"),
            line("g", "lib/data.txt", "command"),
            line("g", "web/", "command"),
            line("g", "web/run.sh", "command"),
        ]
    );
    assert!(
        report(
            &[(
                "g",
                command,
                Some(&["tools/**", "lib/**", "api/**", "web/**"])
            )],
            &[],
            &files
        )
        .is_empty()
    );
}

#[test]
fn a_cargo_subcommand_is_not_a_load() {
    let files = [("xtask/src/main.rs", "\n"), ("api/a.txt", "\n")];
    let command = "cargo xtask schemas --api api";
    assert!(report(&[("g", command, Some(&["api/**"]))], &[], &files).is_empty());
    assert_eq!(
        report(&[("g", command, Some(&["tools/**"]))], &[], &files),
        [line("g", "api/", "command")]
    );
}

#[test]
fn a_cargo_subcommand_after_cd_is_not_a_load() {
    let files = [
        ("xtask/src/main.rs", "\n"),
        ("crates/xtask/src/main.rs", "\n"),
    ];
    assert_eq!(
        report(
            &[("g", "cd crates && cargo xtask", Some(&["tools/**"]))],
            &[],
            &files
        ),
        [line("g", "crates/", "command")]
    );
}

#[test]
fn cargo_global_flags_are_skipped() {
    let files = [("xtask/src/main.rs", "\n"), ("always/a.txt", "\n")];
    for command in [
        "cargo --color always xtask",
        "cargo +nightly --locked xtask",
    ] {
        assert!(
            report(&[("g", command, Some(&["tools/**"]))], &[], &files).is_empty(),
            "{command}"
        );
    }
}

#[test]
fn a_cargo_directory_flag_value_is_still_a_load() {
    let files = [("crates/foo/Cargo.toml", "\n")];
    assert_eq!(
        report(
            &[("g", "cargo -C crates/foo build", Some(&["tools/**"]))],
            &[],
            &files
        ),
        [line("g", "crates/foo/", "command")]
    );
}

#[test]
fn a_later_word_equal_to_the_subcommand_is_still_a_load() {
    let files = [("xtask/src/main.rs", "\n")];
    assert_eq!(
        report(
            &[("g", "cargo xtask foo && ls xtask", Some(&["tools/**"]))],
            &[],
            &files
        ),
        [line("g", "xtask/", "command")]
    );
}

#[test]
fn cargo_run_arguments_are_still_checked() {
    let files = [("xtask/src/main.rs", "\n"), ("some/dir/a.txt", "\n")];
    assert_eq!(
        report(
            &[("g", "cargo run -p x -- some/dir", Some(&["tools/**"]))],
            &[],
            &files
        ),
        [line("g", "some/dir/", "command")]
    );
}

#[test]
fn a_non_cargo_word_naming_a_directory_is_still_a_load() {
    let files = [("xtask/src/main.rs", "\n")];
    assert_eq!(
        report(&[("g", "ls xtask", Some(&["tools/**"]))], &[], &files),
        [line("g", "xtask/", "command")]
    );
}

#[test]
fn a_literal_resolves_from_the_cd_directory() {
    // `web` itself is a command word naming a directory, so `web/**` covers it.
    let files = [
        (
            "web/tool.py",
            "import subprocess\nsubprocess.run([\"python3\", \"../lib/helper.py\"])\n",
        ),
        ("lib/helper.py", "\n"),
    ];
    assert_eq!(
        report(
            &[("g", "cd web && python3 tool.py", Some(&["web/**"]))],
            &[],
            &files
        ),
        [line("g", "lib/helper.py", "web/tool.py:2")]
    );
}

#[test]
fn loads_are_followed_two_levels_down() {
    let files = [
        (
            "tools/a.py",
            "spec = importlib.util.spec_from_file_location(\"b\", \"lib/b.py\")\n",
        ),
        (
            "lib/b.py",
            "from pathlib import Path\nHERE = Path(__file__).resolve().parent\nTOOL = HERE / \"run\"\n",
        ),
        (
            "lib/run",
            "#!/usr/bin/env python3\nfrom pathlib import Path\nDATA = Path(__file__).with_name(\"c.json\")\n",
        ),
        ("lib/c.json", "{}\n"),
    ];
    assert_eq!(
        report(
            &[("g", "python3 tools/a.py", Some(&["tools/**"]))],
            &[],
            &files
        ),
        [
            line("g", "lib/b.py", "tools/a.py:1"),
            line("g", "lib/c.json", "lib/run:3"),
            line("g", "lib/run", "lib/b.py:3"),
        ]
    );
}

#[test]
fn a_cycle_is_read_once() {
    let files = [
        ("tools/a.sh", "source b.sh\n"),
        ("tools/b.sh", "source a.sh\n"),
    ];
    assert!(
        report(
            &[("g", "bash tools/a.sh", Some(&["tools/**"]))],
            &[],
            &files
        )
        .is_empty()
    );
}

/// A selftest-like script whose tracked paths are all data.
const SELFTEST: &str = r#"#!/usr/bin/env python3
"""Selftest for lib/b.py.

It checks that HERE / "c.txt" and spec_from_file_location("x", "lib/b.py") are read,
and that subprocess.run(["python3", "lib/b.py"]) runs.
"""
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parent

CASES = [
    ("lib/b.py", "accepted"),
    ('lib/c.json', 'refused'),
]
# FIXTURE = HERE / "c.txt"
x = 1  # also HERE / "c.txt" in a trailing comment
NOTE = '''Single-quoted docstring with """ inside and HERE / "c.txt".'''
ESCAPED = """an escaped \""" quote, then HERE / "c.txt" """
RAW = r"""a raw one with \""" and Path(__file__).parent / "c.txt" """


def check(path="lib/b.py"):
    """Reads ROOT / "lib/b.py" only in prose."""
    return {"path": "lib/c.json", "where": str(ROOT)}
"#;

#[test]
fn data_paths_are_not_loads() {
    let files = [
        ("tools/selftest.py", SELFTEST),
        ("lib/b.py", "\n"),
        ("lib/c.json", "{}\n"),
        ("tools/c.txt", "\n"),
    ];
    assert_eq!(
        report(
            &[(
                "g",
                "python3 tools/selftest.py",
                Some(&["tools/selftest.py"])
            )],
            &[],
            &files
        ),
        Vec::<String>::new()
    );
}

#[test]
fn line_numbers_survive_multiline_strings_and_continuations() {
    let script = "from pathlib import Path\n\
                  \"\"\"A docstring\n\
                  over three lines, with HERE / \"c.txt\".\"\"\"\n\
                  HERE = Path(__file__) \\\n    .resolve().parent\n\
                  FLOOR = HERE \\\n    / \"c.txt\"\n\
                  s = \"one \\\ntwo # not a comment\"; NEXT = HERE / \"d.txt\"\n\
                  BRACKETS = (\n    HERE\n    / \"e.txt\"\n)\n";
    let files = [
        ("tools/a.py", script),
        ("tools/c.txt", "\n"),
        ("tools/d.txt", "\n"),
        ("tools/e.txt", "\n"),
    ];
    assert_eq!(
        report(
            &[("g", "python3 tools/a.py", Some(&["tools/a.py"]))],
            &[],
            &files
        ),
        [
            line("g", "tools/c.txt", "tools/a.py:6"),
            line("g", "tools/d.txt", "tools/a.py:9"),
            line("g", "tools/e.txt", "tools/a.py:11"),
        ]
    );
}

#[test]
fn a_continued_definition_is_a_constant() {
    let script = "from pathlib import Path\n\
                  HERE = \\\nPath(__file__).resolve().parent\n\
                  print(HERE / \"c.txt\")\n";
    loads("tools/a.py", script, "tools/c.txt", "tools/a.py:4");
}

#[test]
fn chains_that_navigate_only_or_climb_out_are_not_loads() {
    let files = [
        (
            "tools/a.py",
            "from pathlib import Path\n\
             HERE = Path(__file__).resolve().parent\n\
             ROOT = HERE.parents[0]\n\
             OUT = HERE.parents[5] / \"tools\"\n\
             other.HERE / \"c.txt\"\n\
             name = \"c.txt\"\n\
             print(HERE / name, HERE / f\"c.txt\")\n",
        ),
        ("tools/c.txt", "\n"),
    ];
    assert!(
        report(
            &[("g", "python3 tools/a.py", Some(&["tools/a.py"]))],
            &[],
            &files
        )
        .is_empty()
    );
}

#[test]
fn run_all_covers_but_its_config_entry_does_not() {
    let files = [
        (
            "tools/a.py",
            "spec_from_file_location(\"b\", \"lib/b.py\")\n",
        ),
        ("lib/b.py", "\n"),
        (".mintswarm/config.yaml", "\n"),
    ];
    assert!(
        report(
            &[("g", "python3 tools/a.py", Some(&["tools/**"]))],
            &["lib/**"],
            &files
        )
        .is_empty()
    );
    assert_eq!(
        report(
            &[(
                "g",
                "python3 tools/a.py .mintswarm/config.yaml",
                Some(&["tools/**", "lib/**"])
            )],
            &[".mintswarm/config.yaml"],
            &files
        ),
        [line("g", ".mintswarm/config.yaml", "command")]
    );
}

#[test]
fn uncovered_command_words_and_assignments_are_findings() {
    let files = [
        ("tools/x.py", "\n"),
        ("lib/data.txt", "\n"),
        ("fixtures/one.txt", "\n"),
        ("fixtures/sub/two.txt", "\n"),
    ];
    let command = "MSW_BIN=tools/x.py python3 -I lib/data.txt --dir ./fixtures/ OTHER=no/such";
    assert_eq!(
        report(&[("g", command, Some(&["web/**"]))], &[], &files),
        [
            line("g", "fixtures/", "command"),
            line("g", "lib/data.txt", "command"),
            line("g", "tools/x.py", "command"),
        ]
    );
    assert!(
        report(
            &[(
                "g",
                command,
                Some(&["tools/x.py", "lib/*.txt", "fixtures/**"])
            )],
            &[],
            &files
        )
        .is_empty()
    );
}

#[test]
fn a_directory_needs_a_double_star_glob() {
    let files = [("web/src/a.ts", "\n"), ("web/b.ts", "\n")];
    let command = "pnpm --dir web lint";
    let uncovered = [line("g", "web/", "command")];
    for paths in [
        &["web/*"][..],
        &["web/src/**"],
        &["web"],
        &["web/b.ts", "web/src/a.ts"],
    ] {
        assert_eq!(
            report(&[("g", command, Some(paths))], &[], &files),
            uncovered,
            "{paths:?}"
        );
    }
    for paths in [&["web/**"][..], &["**"], &["w*/**"]] {
        assert!(
            report(&[("g", command, Some(paths))], &[], &files).is_empty(),
            "{paths:?}"
        );
    }
    // An ancestor's `/**` covers a nested directory word too, and so does `run_all`.
    let files = [("web/src/a.ts", "\n")];
    let nested = "pnpm lint web/src";
    assert!(report(&[("g", nested, Some(&["web/**"]))], &[], &files).is_empty());
    assert!(report(&[("g", nested, Some(&["x"]))], &["web/**"], &files).is_empty());
}

#[test]
fn build_paths_are_exempt() {
    let files = [("build/out/tool", "\n"), ("build/out/data/a.txt", "\n")];
    let command = "build/out/tool --data build/out/data X=build/out/tool";
    assert!(report(&[("g", command, Some(&["src/**"]))], &[], &files).is_empty());
}

#[test]
fn the_root_word_is_not_a_load() {
    // Only `**` could cover the root, and `**` would select the gate on every change, so `.` and
    // the forms that resolve to it are exempt; a directory below the root is still held to `/**`.
    let files = [("tools/a.py", "\n"), ("web/a.ts", "\n")];
    for command in [
        "black --check .",
        "black ./",
        "black tools/..",
        "cd ./web && eslint .",
    ] {
        let expected: Vec<String> = if command.starts_with("cd") {
            vec![line("g", "web/", "command")]
        } else {
            Vec::new()
        };
        assert_eq!(
            report(&[("g", command, Some(&["tools/a.py"]))], &[], &files),
            expected,
            "{command}"
        );
    }
}

#[test]
fn an_undeclared_gate_gives_no_finding() {
    let files = [
        (
            "tools/a.py",
            "spec_from_file_location(\"b\", \"lib/b.py\")\n",
        ),
        ("lib/b.py", "\n"),
        (".mintswarm/glossary.yaml", "\n"),
        ("web/a.ts", "\n"),
    ];
    let command = "python3 tools/a.py --glossary .mintswarm/glossary.yaml --root web";
    assert!(report(&[("g", command, None)], &[], &files).is_empty());
    for gate in [gate(command, None, None), gate(command, Some(&[]), None)] {
        assert!(report_gates(&[gate], &[], &files).is_empty());
    }
    // `paths: []` is exempt even with `crates`.
    let declared = gate(command, Some(&[]), Some(&["mintswarm-runner"]));
    assert!(report_gates(&[declared], &[], &files).is_empty());
}

#[test]
fn a_gate_with_crates_alone_is_checked_against_run_all() {
    let files = [("tools/a.py", "\n"), ("lib/b.txt", "\n")];
    let command = "python3 tools/a.py lib/b.txt";
    let crates = gate(command, None, Some(&["mintswarm-runner"]));
    assert_eq!(
        report_gates(
            std::slice::from_ref(&crates),
            &["tools/**".to_owned()],
            &files
        ),
        [line("g", "lib/b.txt", "command")]
    );
    let all = ["tools/**".to_owned(), "lib/**".to_owned()];
    assert!(report_gates(&[crates], &all, &files).is_empty());
}

#[test]
fn the_config_is_never_covered_implicitly() {
    let config = ".mintswarm/config.yaml";
    let files = [
        (
            "tools/a.py",
            "spec_from_file_location(\"c\", \".mintswarm/config.yaml\")\n",
        ),
        (config, "\n"),
    ];
    let word = format!("python3 tools/b.py {config}");
    let files_word = [("tools/b.py", "\n"), (config, "\n")];
    // Only in `run_all`, and missing from the gate's `paths`: a word and a script load.
    assert_eq!(
        report(&[("g", &word, Some(&["tools/**"]))], &[config], &files_word),
        [line("g", config, "command")]
    );
    assert_eq!(
        report(
            &[("g", "python3 tools/a.py", Some(&["tools/**"]))],
            &[config],
            &files
        ),
        [line("g", config, "tools/a.py:1")]
    );
    // Listed in the gate's own `paths`: covered.
    assert!(
        report(
            &[("g", &word, Some(&["tools/**", config]))],
            &[],
            &files_word
        )
        .is_empty()
    );
    assert!(
        report(
            &[("g", "python3 tools/a.py", Some(&["tools/**", config]))],
            &[],
            &files
        )
        .is_empty()
    );
}

#[test]
fn a_gate_without_paths_covers_everything() {
    let files = [
        (
            "tools/a.py",
            "spec_from_file_location(\"b\", \"lib/b.py\")\n",
        ),
        ("lib/b.py", "\n"),
    ];
    assert!(report(&[("g", "python3 tools/a.py", None)], &[], &files).is_empty());
    let gate = RunGate {
        name: "g".to_owned(),
        command: "python3 tools/a.py".to_owned(),
        timeout: 1800,
        paths: Some(Vec::new()),
        crates: None,
        cache: true,
    };
    assert!(report_gates(&[gate], &[], &files).is_empty());
}

#[test]
fn matching_is_case_insensitive() {
    let files = [
        (
            "tools/a.py",
            "spec_from_file_location(\"b\", \"lib/b.py\")\n",
        ),
        ("lib/b.py", "\n"),
    ];
    assert!(
        report(
            &[("g", "python3 tools/a.py", Some(&["TOOLS/A.PY", "LIB/B.PY"]))],
            &[],
            &files
        )
        .is_empty()
    );
}

#[test]
fn findings_are_sorted_and_deduplicated() {
    let files = [
        (
            "tools/a.py",
            "spec_from_file_location(\"z\", \"lib/z.py\")\n\
             spec_from_file_location(\"b\", \"lib/b.py\")\n\
             spec_from_file_location(\"b\", \"lib/b.py\")\n",
        ),
        ("lib/b.py", "\n"),
        ("lib/z.py", "\n"),
    ];
    let paths: &[&str] = &["tools/a.py"];
    assert_eq!(
        report(
            &[
                ("zeta", "python3 tools/a.py", Some(paths)),
                ("alpha", "python3 tools/a.py lib/z.py", Some(paths)),
            ],
            &[],
            &files
        ),
        [
            line("zeta", "lib/b.py", "tools/a.py:2"),
            line("zeta", "lib/z.py", "tools/a.py:1"),
            line("alpha", "lib/b.py", "tools/a.py:2"),
            line("alpha", "lib/z.py", "command"),
        ]
    );
}

#[test]
fn sites_sort_commands_first_then_by_file_and_line() {
    let command = Site::Command;
    let early = Site::Line {
        file: "a".to_owned(),
        line: 9,
    };
    let late = Site::Line {
        file: "b".to_owned(),
        line: 1,
    };
    assert!(command < early && early < late);
    assert_eq!(early.to_string(), "a:9");
}
