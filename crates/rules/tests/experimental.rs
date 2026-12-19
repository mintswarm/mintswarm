//! The experimental dependency rule for a folder `lab`: each form that names a path into it, the
//! look-alikes that do not, and the line and path each reference gives.

use mintswarm_rules::experimental::{
    Reference, command_references, inside, points_into, references,
};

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
        ("package.json", "\"dependencies\": { \"@lab/x\": \"1\" }"),
        ("web/src/a.ts", "import a from \"@lab/x\";"),
        ("a.sh", "pnpm add -D @lab/x"),
        ("a.sh", "# the lab, a lab and cd: lab"),
        ("a.sh", "cd labs && make -C my-lab; abcd lab; cd tests/lab"),
        ("a.sh", "git -C \"$lab\" status; cd $lab"),
        ("a.sh", "cp a lab"),
        ("a.py", "from tests.lab import run"),
        ("a.py", "from tests import lab"),
        ("a.py", "import laboratory, tests.lab, x as lab"),
        ("a.py", "# import lab results from lab to lab"),
        ("a.rs", "import lab"),
        ("a.py", "p = Path(\"tests\") / \"lab\""),
        ("a.py", "p = ROOT / \"tests\" / \"lab\" / \"a\""),
        ("a.py", "open(\"lab\"); names = [\"lab\"]"),
        ("a.ts", "join(root, \"tests\", \"lab\", \"a.js\")"),
        ("a.ts", "resolve(\"lab\")"),
        ("a.ts", "join(root, \"lab\" + version)"),
        ("a.rs", "root.join(\"tests\").join(\"lab\")"),
        ("a.rs", "Image { name: \"lab\", size: 1 }"),
        ("Dockerfile", "COPY x lab"),
        ("Dockerfile", "COPY --from=builder lab /x"),
        ("Dockerfile", "# COPY lab /x"),
        ("a.sql", "COPY lab FROM stdin"),
        ("a.yaml", "- lab notes"),
        ("a.yaml", "- name: lab"),
        ("a.yaml", "path: lab notes"),
        ("a.yaml", "text: \"see [lab](https://x.invalid)\""),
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

#[test]
fn a_folder_named_without_a_slash_is_found_where_it_is_a_path() {
    for (file, text, path) in [
        ("a.sh", "cd lab && bash a.sh", "lab"),
        ("a.sh", "(cd \"lab\"; make)", "lab"),
        ("a.sh", "pushd lab", "lab"),
        ("a.mk", "\t$(MAKE) -C lab", "lab"),
        ("a.sh", "git -C 'lab' status", "lab"),
        ("a.sh", "make -Clab", "lab"),
        ("a.ts", "spawn(\"git\", [\"-C\", \"lab\", \"x\"])", "lab"),
        ("Dockerfile", "COPY lab /x", "lab"),
        ("Dockerfile", "add --chown=a:b x lab /x", "lab"),
        (
            "docker/Dockerfile.dev",
            "ONBUILD COPY [\"lab\", \"/x\"]",
            "lab",
        ),
        ("a.py", "import lab", "lab"),
        ("a.py", "import lab.model", "lab.model"),
        ("a.py", "    import os, lab.model as m  # here", "lab.model"),
        ("a.py", "from lab import run", "lab"),
        ("a.py", "from lab.model import (run, go)", "lab.model"),
        ("a.py", "try: from ..lab.model import run", "..lab.model"),
        ("a.py", "from . import a, lab", ".lab"),
        ("a.py", "p = Path(\"lab\") / \"a.sh\"", "lab"),
        ("a.py", "p = ROOT / \"lab\" / \"a.sh\"", "lab"),
        ("a.py", "p = Path(__file__).parent / 'lab'", "lab"),
        ("a.py", "os.path.join(root, \"lab\", name)", "lab"),
        ("a.py", "os.chdir(\"lab\")", "lab"),
        ("a.sh", "bash \"$ROOT\"/\"lab\"/a.sh", "lab"),
        ("a.ts", "join(root, \"lab\", \"a.js\")", "lab"),
        ("a.ts", "path.resolve(\"lab\")", "lab"),
        ("a.ts", "resolve(dirname(url), \"..\", \"lab\")", "../lab"),
        ("a.rs", "root.join(\"lab\").join(\"a\")", "lab"),
        ("a.rs", "Path::new(\"lab\").exists()", "lab"),
        ("pnpm-workspace.yaml", "  - lab", "lab"),
        ("pnpm-workspace.yaml", "  - lab # here", "lab"),
        ("a.yaml", "paths: [web, lab]", "lab"),
        (".github/workflows/a.yml", "    path: lab", "lab"),
        ("compose.yaml", "build: { context: lab, target: x }", "lab"),
    ] {
        assert_eq!(named(file, text), [format!("1: {path}")], "{file}: {text}");
    }
}

#[test]
fn a_path_behind_an_option_or_a_conversion_is_found() {
    for (file, text, path) in [
        ("a.sh", "cc -Ilab/include x.c", "lab/include"),
        ("a.sh", "cc -Llab x.c", "lab"),
        ("a.sh", "curl -d @lab/a.sh x", "lab/a.sh"),
        ("a.sh", "curl -d@lab/a.sh x", "lab/a.sh"),
        ("a.sh", "curl --data-binary \"@lab/a.sh\" x", "lab/a.sh"),
        ("a.sh", "curl -F file=@lab/a.sh x", "lab/a.sh"),
        ("a.sh", "printf '%s/lab/a.sh' \"$ROOT\"", "/lab/a.sh"),
        ("a.c", "printf(\"%-5.3ld/lab/a\", x)", "/lab/a"),
    ] {
        assert_eq!(named(file, text), [format!("1: {path}")], "{file}: {text}");
    }
}

#[test]
fn a_form_over_several_lines_is_reported_where_it_names_the_folder() {
    for (file, text, line) in [
        ("a.ts", "join(\n  root,\n  \"lab\",\n  \"a.js\",\n)", 3),
        ("Dockerfile", "COPY a \\\n  # why\n  lab \\\n  /x\nRUN x", 3),
        ("a.yaml", "a: [\n  web,\n  lab,\n]", 3),
        ("a.py", "x\r\nimport lab\r\n", 2),
    ] {
        assert_eq!(
            named(file, text),
            [format!("{line}: lab")],
            "{file}: {text}"
        );
    }
}

#[test]
fn a_nested_folder_is_found_by_its_parts() {
    let folders = vec!["web/lab".to_owned()];
    for (file, text) in [
        ("a.ts", "join(root, \"web\", \"lab\")"),
        ("a.py", "ROOT / \"web\" / \"lab\""),
        ("a.py", "from web import lab"),
        ("web/a.sh", "cd lab"),
    ] {
        assert_eq!(references(&folders, file, text).len(), 1, "{file}: {text}");
    }
    assert!(references(&folders, "a.sh", "cd lab").is_empty());
}

#[test]
fn what_keeps_the_folder_out_is_no_dependency() {
    for (file, text) in [
        (".gitignore", "lab/"),
        ("web/.prettierignore", "../lab/x"),
        ("docker/Dockerfile.dockerignore", "lab/**"),
        ("Cargo.toml", "exclude = [\"lab\", \"lab/x\"]"),
        ("Cargo.toml", "exclude = [\n  \"x\", # a ] here\n]"),
        ("Cargo.toml", "exclude = [\n  \"lab\",\n]"),
        ("tsconfig.json", "\"exclude\": [\"lab\"]"),
        (
            "web/eslint.config.mjs",
            "export default [{ ignores: [\"lab/**\"] }];",
        ),
        (
            ".github/workflows/a.yml",
            "paths-ignore:\n  - lab\n  # x\n  - 'lab/**'",
        ),
        (".github/workflows/a.yml", "paths: ['**', '!lab/**']"),
        ("pnpm-workspace.yaml", "- '!lab/x'"),
        ("a.yaml", "exclude: lab/"),
        ("a.yaml", "- exclude: lab/x # here"),
        ("a.yaml", "exclude: ^(web/|lab/)"),
        ("a.yaml", "on: { push: { paths-ignore: [web, lab] } }"),
        ("a.yaml", "{ path: web, \"exclude\": \"lab/x\" }"),
        ("a.yaml", "{ path: web, ignore: lab/x }"),
        ("web/eslint.config.mjs", "globalIgnores([\"lab/**\"])"),
        ("web/a.ts", "files: [\"**\", \"!../lab/**\"]"),
        ("package.json", "\"ignorePatterns\": [\"lab\"]"),
        (
            ".pre-commit-config.yaml",
            "- id: x\n  exclude: |\n    (?x)^(\n      lab/a\\.py|\n\n      web/b\\.py\n    )$",
        ),
        (
            "a.yaml",
            "- exclude: >-  # why\r\n    lab/a|\r\n    lab/b\r\n",
        ),
        ("pyproject.toml", "exclude = '''\n(\n  ^lab/\n)\n'''"),
        ("pyproject.toml", "exclude = \"\"\"\n\\\"\"\" ^lab/\n\"\"\""),
        (
            "pyproject.toml",
            "exclude = [\n  '''\n^web(a)]\n''',\n  \"lab/a\",\n]",
        ),
        ("a.yml", "exclude: web/**, lab/**"),
        ("a.yml", "exclude: web/** ,  lab/**,lab/x"),
        ("a.yml", "ignore: \"web/** lab/**\""),
        (
            "pyproject.toml",
            "exclude = [\n  \"web\",  # generated by tool(x) ]\n  \"lab/a\",\n]",
        ),
        (
            "a.yml",
            "exclude: [\n  web, # generated by tool(x)\n  lab/a,\n]",
        ),
        ("a.yml", "exclude:\n  - web # tool(x)\n  - lab/a"),
        (
            "web/eslint.config.mjs",
            "ignores: [\n  \"web\", // by tool(x)\n  /* tool(y) */\n  \"lab/a\",\n]",
        ),
        ("a.sh", "git diff -- . ':!lab/' ':(exclude)lab/x' ':^lab/y'"),
        ("a.sh", "tar --exclude=lab/x --exclude './lab/y' ."),
        ("a.sh", "find . -not -path './lab/*' ! -path \"./lab/x\""),
    ] {
        assert_eq!(named(file, text), [""; 0], "{file}: {text}");
    }
}

#[test]
fn a_dependency_beside_an_exclusion_is_found() {
    for (file, text, found) in [
        (
            "Cargo.toml",
            "exclude = [\"lab\"]\nmembers = [\"lab\"]",
            "2: lab",
        ),
        (
            "Cargo.toml",
            "w = { exclude = [\"lab\"], members = [\"lab\"] }",
            "1: lab",
        ),
        ("a.yml", "paths-ignore:\n  - lab\npaths:\n  - lab", "4: lab"),
        ("a.yml", "- exclude:\n    - lab\n- lab", "3: lab"),
        ("a.sh", "rg --glob '!lab/**'; bash lab/a.sh", "1: lab/a.sh"),
        ("a.sh", "if ! lab/a.sh; then", "1: lab/a.sh"),
        ("a.sh", "tar --exclude-from lab/list .", "1: lab/list"),
        ("a.py", "exclude = [\"lab/a\"]", "1: lab/a"),
        ("w.yml", "- { exclude: web, path: lab }", "1: lab"),
        (
            "w.yml",
            "- { ignore: true, run: \"bash lab/a.sh\" }",
            "1: lab/a.sh",
        ),
        (
            "w.yml",
            "with: { exclude: docs, args: lab/a.sh }",
            "1: lab/a.sh",
        ),
        ("w.yml", "run: exclude=web; bash lab/a.sh", "1: lab/a.sh"),
        (
            "w.yml",
            "run: echo \"ignore: ok\" && bash lab/a.sh",
            "1: lab/a.sh",
        ),
        ("w.yml", "run: |\n  ignore=1 bash lab/a.sh", "2: lab/a.sh"),
        ("w.yml", "[{ignore: web},lab/a.sh]", "1: lab/a.sh"),
        ("w.yml", "ignore: web; bash lab/a.sh", "1: lab/a.sh"),
        (
            "w.yml",
            "- exclude: |\n    lab/x\n  run: bash lab/a.sh",
            "3: lab/a.sh",
        ),
        (
            "w.yml",
            "exclude: >\n  lab/x\n\nrun: bash lab/a.sh",
            "4: lab/a.sh",
        ),
        (
            "w.yml",
            "run: |\n  ignore: |\n    lab/x\n  bash lab/a.sh",
            "4: lab/a.sh",
        ),
        (
            "w.yml",
            "run: |\n  exclude: web\n  bash lab/a.sh",
            "3: lab/a.sh",
        ),
        ("w.yml", "ignore: | bash lab/a.sh", "1: lab/a.sh"),
        ("w.yml", "ignore: > lab/a.sh", "1: lab/a.sh"),
        ("w.yml", "ignore: web, lab/x bash lab/a.sh", "1: lab/a.sh"),
        ("w.yml", "ignore: web, lab/x\nrun: lab/a.sh", "2: lab/a.sh"),
        ("w.yml", "ignore: web,\nrun: lab/a.sh", "2: lab/a.sh"),
        ("w.yml", "{ ignore: web, run: lab/a.sh }", "1: lab/a.sh"),
        ("w.yml", "ignore: web/** lab/**", "1: lab/**"),
        (
            "w.yml",
            "ignore: [\n  web, # tool(x)\n]\nrun: bash lab/a.sh",
            "4: lab/a.sh",
        ),
        ("w.yml", "ignore: [web#x]\nrun: [lab/a.sh]", "2: lab/a.sh"),
        (
            "pyproject.toml",
            "exclude = '''\n^lab/\n'''\nrun = '''\nbash lab/a.sh\n'''",
            "5: lab/a.sh",
        ),
        (
            "pyproject.toml",
            "x = { exclude = \"\"\"lab/x\"\"\"\"\", run = \"lab/a.sh\" }",
            "1: lab/a.sh",
        ),
        (
            "pyproject.toml",
            "exclude = ['''\n]''', \"lab\"] # x\nrun = [\"lab/a.sh\"]",
            "3: lab/a.sh",
        ),
        (
            "web/eslint.config.mjs",
            "ignores: [`a // b`], x: [\"../lab/a\"]",
            "1: ../lab/a",
        ),
        ("a.ipynb", "\"!lab/run.sh\\n\"", "1: lab/run.sh"),
        (
            "web/src/a.ts",
            "import x from \"!../../lab/a.css\"",
            "1: ../../lab/a.css",
        ),
        (
            "web/src/a.ts",
            "require('!../../lab/a.css')",
            "1: ../../lab/a.css",
        ),
        (
            "package.json",
            "\"ignore\": \"bash lab/a.sh\"",
            "1: lab/a.sh",
        ),
        (
            "web/eslint.config.mjs",
            "globalIgnores([require(\"../lab/a\")])",
            "1: ../lab/a",
        ),
    ] {
        assert_eq!(named(file, text), [found], "{file}: {text}");
    }
}

#[test]
fn an_exclusion_word_keeps_nothing_out_of_a_command() {
    for (command, path) in [
        ("bash lab/a.sh", "lab/a.sh"),
        ("exclude=web bash lab/a.sh", "lab/a.sh"),
        ("echo ignore: x; cd lab", "lab"),
        ("ignore: lab/a.sh", "lab/a.sh"),
        ("ignore: web, lab/a.sh", "lab/a.sh"),
        ("ignore: |\n  web\nbash lab/a.sh", "lab/a.sh"),
        ("ignore: |\n  bash lab/a.sh", "lab/a.sh"),
        ("exclude = '''\nweb\n'''\nbash lab/a.sh", "lab/a.sh"),
    ] {
        let found = command_references(&lab(), "c.yaml", command);
        let paths: Vec<&str> = found.iter().map(|found| found.path.as_str()).collect();
        assert_eq!(paths, [path], "{command}");
    }
    assert!(command_references(&lab(), "c.yaml", "rg --glob '!lab/**'").is_empty());
}
