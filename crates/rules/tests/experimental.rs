//! The experimental dependency rule for a folder `lab`: each form that names a path into it, the
//! look-alikes that do not, and the line and path each reference gives.

use mintswarm_rules::experimental::{Reference, inside, points_into, references};

fn lab() -> Vec<String> {
    vec!["lab".to_owned()]
}

/// The references of the one-line file `file`, as `<line>: <path>`.
fn named(file: &str, text: &str) -> Vec<String> {
    references(&lab(), file, text)
        .iter()
        .map(|Reference { line, path }| format!("{line}: {path}"))
        .collect()
}

#[test]
fn every_form_of_a_path_into_the_folder_is_found() {
    for (file, text, path) in [
        (
            "crates/x/Cargo.toml",
            "a = { path = \"../../lab/a\" }",
            "../../lab/a",
        ),
        ("Cargo.toml", "members = [\"crates/x\", \"lab\"]", "lab"),
        (
            "crates/x/src/lib.rs",
            "include_str!(\"../../../lab/a.txt\")",
            "../../../lab/a.txt",
        ),
        (
            "crates/x/src/lib.rs",
            "#[path = \"../../../lab/a.rs\"]",
            "../../../lab/a.rs",
        ),
        (
            "crates/x/src/lib.rs",
            "open(\"crates/x/../../lab/a\")",
            "crates/x/../../lab/a",
        ),
        (
            "web/src/a.ts",
            "import { a } from \"../../lab/a\";",
            "../../lab/a",
        ),
        (
            "web/src/a.ts",
            "import a from '../../lab/@x/a.js'",
            "../../lab/@x/a.js",
        ),
        ("web/package.json", "\"a\": \"file:../lab/a\"", "../lab/a"),
        ("package.json", "\"workspaces\": [\"lab\"]", "lab"),
        ("web/tsconfig.base.json", "\"include\": ['lab']", "lab"),
        ("docker/Dockerfile", "COPY lab/x /x", "lab/x"),
        ("docker/Dockerfile", "COPY lab/ /x", "lab/"),
        ("a.sh", "\"$ROOT/lab/x\"", "/lab/x"),
        ("a.sh", "\"${ROOT}/lab/x\"", "/lab/x"),
        ("a.sh", "$ROOT_2/../lab/x", "/../lab/x"),
        ("a.sh", "cp lab/*.txt .", "lab/*.txt"),
        (".github/workflows/a.yml", "- run: lab/x.sh", "lab/x.sh"),
        (
            ".github/workflows/a.yml",
            "    working-directory: lab",
            "lab",
        ),
        (
            ".github/workflows/a.yml",
            "    working-directory: 'lab' # here",
            "lab",
        ),
        (
            ".github/workflows/a.yaml",
            "{ \"working-directory\" : \"lab\" }",
            "lab",
        ),
        (
            ".github/workflows/a.yaml",
            "working-directory: ./lab/a",
            "./lab/a",
        ),
        (".github/workflows/a.yaml", "paths: [\"lab\"]", "lab"),
    ] {
        assert_eq!(named(file, text), [format!("1: {path}")], "{file}: {text}");
    }
}

#[test]
fn what_only_looks_like_the_folder_is_not() {
    for (file, text) in [
        ("crates/x/src/lib.rs", "let name = \"lab\";"),
        ("web/src/a.ts", "const name = \"lab\";"),
        ("a.sh", "bash tests/lab/x"),
        ("a.sh", "ls build/my-lab/x lab2/x Lab/x @lab/x"),
        ("a.sh", "cat lab/../x"),
        ("a.sh", "echo the lab is open and/or closed"),
        ("a.sh", "echo $lab/x ${lab}/x"),
        ("a.yaml", "not-working-directory: lab"),
        ("a.yaml", "working-directory: web"),
        ("a.yaml", "working-directory:"),
        ("a.yaml", "name: lab"),
        ("a.toml", "members = [\"lab\"]"),
    ] {
        assert_eq!(named(file, text), [""; 0], "{file}: {text}");
    }
}

#[test]
fn references_keep_the_order_of_the_text_and_count_once_a_line() {
    let text = "a\n\nlab/b lab/a lab/b\nworking-directory: \"lab\"\r\nlab/b\n";
    assert_eq!(
        named("a.yaml", text),
        ["3: lab/b", "3: lab/a", "4: lab", "5: lab/b"]
    );
}

#[test]
fn a_path_is_joined_to_every_directory_above_the_file() {
    let folders = vec!["web/lab".to_owned(), "lab".to_owned()];
    assert!(points_into(&folders, "web/src/a.ts", "lab/x"));
    assert!(points_into(&folders, "web/src/a.ts", "../lab"));
    assert!(points_into(&folders, "a", "../../lab"));
    assert!(!points_into(&folders[..1], "docs/a", "lab/x"));
    assert!(!points_into(&folders, "web/src/a.ts", "web/laboratory"));
    assert!(!points_into(&[], "a", "lab/x"));
}

#[test]
fn inside_compares_whole_segments() {
    assert!(inside(&lab(), "lab") && inside(&lab(), "lab/a/b"));
    for path in ["", "lab2/x", "Lab/x", "a/lab/x"] {
        assert!(!inside(&lab(), path), "{path}");
    }
}
