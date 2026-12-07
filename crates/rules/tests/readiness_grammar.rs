//! The readiness gate-command reader: every construct it refuses, each a separate case, and what
//! an accepted command yields.

use std::collections::BTreeSet;

use mintswarm_rules::readiness::grammar::{
    cd_chain, command_word, locked_binary, read_gate, script_problem, simple_commands,
};

fn set(items: &[&str]) -> BTreeSet<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

fn words(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

/// The directories of a tree holding `web/package.json`, `scripts/check.sh` and `tests/run.sh`.
fn directories() -> BTreeSet<String> {
    set(&["", "web", "scripts", "tests"])
}

/// Why `command` cannot be read, failing the test when it can.
fn refused(command: &str) -> String {
    match read_gate(command, &directories()) {
        Ok(read) => panic!("{command:?} was read as {read:?}"),
        Err(error) => error.message().to_owned(),
    }
}

/// The problem a single readable simple command has, over a small tree holding a tracked
/// `Makefile`.
fn problem(command: &str) -> Option<String> {
    let regular = set(&[
        "Makefile",
        "scripts/check.sh",
        "tests/run.sh",
        "web/pnpm-lock.yaml",
        "web/package.json",
    ]);
    let blobs = {
        let mut blobs = regular.clone();
        blobs.insert("scripts/link.sh".to_owned());
        blobs
    };
    let read = read_gate(command, &directories()).expect("readable");
    read.iter()
        .find_map(|(cwd, words)| script_problem(words, &regular, &blobs, cwd, &directories()))
}

#[test]
fn refuses_command_substitution() {
    assert!(refused("echo $(cat x)").contains("'$'"));
    assert!(refused("echo `cat x`").contains("'`'"));
}

#[test]
fn refuses_unknown_control_operators() {
    for command in ["a & b", "a >> b", "a |& b", "a 2>&3", "a &&"] {
        refused(command);
    }
    assert!(refused("a &&").contains("ends with '&&'"));
    assert!(refused("a & b").contains("'&'"));
    assert!(refused("&& a").contains("without a command before it"));
}

#[test]
fn refuses_cd_to_an_untracked_directory() {
    let reason = refused("cd ./nowhere && ./run.sh");
    assert!(
        reason.contains("cd ./nowhere, which is not a tracked directory"),
        "{reason}"
    );
    let reason = refused("cd ./web && cd ./src && true");
    assert!(reason.contains("(as web/src)"), "{reason}");
}

#[test]
fn refuses_a_script_no_tracked_file_holds() {
    assert_eq!(
        problem("bash scripts/missing.sh").as_deref(),
        Some("bash runs scripts/missing.sh, which is not a tracked file")
    );
    assert_eq!(
        problem("./scripts/missing").as_deref(),
        Some("it runs ./scripts/missing, which is not a tracked file")
    );
}

#[test]
fn refuses_other_characters() {
    for command in [
        "echo 'a'",
        "echo \"a\"",
        "echo a\\b",
        "echo\ta",
        "echo a\r",
        "echo {a}",
        "echo a*",
        "echo ~",
        "echo !a",
        "echo #a",
        "a < b",
        "(a)",
    ] {
        refused(command);
    }
}

#[test]
fn refuses_prefixes() {
    for prefix in ["env", "exec", "time", "command"] {
        let reason = refused(&format!("{prefix} cargo test"));
        assert!(
            reason.contains("a prefix the check does not read"),
            "{reason}"
        );
    }
}

#[test]
fn refuses_assignment_words_and_a_leading_plus() {
    assert!(refused("FOO=1 cargo test").contains("holds ="));
    assert!(refused("PATH+=x cargo").contains("holds ="));
    assert!(refused("+x").contains("starts with +"));
}

#[test]
fn refuses_disallowed_builtins() {
    for builtin in [
        "set", "printf", "export", "eval", "trap", "read", "for", "case",
    ] {
        let reason = refused(&format!("{builtin} x"));
        assert!(
            reason.contains("a builtin the check does not read"),
            "{reason}"
        );
    }
    for allowed in [
        ":", "true", "false", "echo", "test", "pwd", "exit", "shift", "wait",
    ] {
        read_gate(&format!("{allowed} x"), &directories()).expect(allowed);
    }
}

#[test]
fn refuses_an_interpreter_with_no_script_or_with_an_option() {
    assert!(refused("bash").contains("bash is given no script"));
    assert!(refused("python3 -c x").contains("given -c before its script"));
    assert!(refused("sh - x").contains("given - before its script"));
    assert!(refused("bash +x run.sh").contains("given +x before its script"));
}

#[test]
fn refuses_cd_outside_a_pure_and_chain() {
    assert!(refused("cd ./web; true").contains("not joined by && alone"));
    assert!(refused("cd ./web || true").contains("not joined by && alone"));
    assert!(refused("cd ./web&&true").contains("not joined by && alone"));
    assert!(refused("cd ./web\ntrue").contains("not joined by && alone"));
    assert!(refused("if cd ./web && true").contains("with if"));
}

#[test]
fn refuses_cd_with_a_redirection_two_arguments_or_without_dot_slash() {
    assert!(refused("cd ./web >/dev/null && true").contains("with a redirection"));
    assert!(refused("cd ./web ./x && true").contains("with 2 arguments"));
    assert!(refused("cd web && true").contains("does not start with ./"));
    assert!(refused("cd ./web/../x && true").contains("empty or .. segment"));
    assert!(refused("cd .//web && true").contains("empty or .. segment"));
    assert_eq!(cd_chain("cd ./web && true").unwrap(), words(&["./web"]));
}

#[test]
fn refuses_wrappers_and_find_exec() {
    for wrapper in ["timeout 5 x", "nohup x", "xargs x", "sudo x", "npx tsc"] {
        let found = problem(wrapper).unwrap();
        assert!(found.contains("runs another command"), "{found}");
    }
    let found = problem("find . -exec rm x").unwrap();
    assert!(found.contains("it runs find"), "{found}");
    assert_eq!(problem("find . -name x"), None);
}

#[test]
fn refuses_task_and_subcommand_runners() {
    for runner in ["make test", "pnpm install", "yarn", "just x"] {
        let found = problem(runner).unwrap();
        assert!(found.contains("untracked recipe"), "{found}");
    }
    for runner in [
        "npm run x",
        "npm test",
        "bun x y",
        "uv run x",
        "bundle exec x",
    ] {
        let found = problem(runner).unwrap();
        assert!(found.contains("untracked recipe"), "{found}");
    }
    assert_eq!(problem("npm ci"), None);
}

#[test]
fn accepts_make_with_a_tracked_file_goal_and_words_after_a_double_dash() {
    for command in [
        "make -f Makefile cargo-build",
        "make -f Makefile cargo-build -- -p x",
        "gmake -f Makefile cargo-build -- -p x",
        "make -f ./Makefile cargo-nextest -- --no-tests pass --workspace",
        "make -f Makefile cargo-build -- -f x -C dir -e",
    ] {
        assert_eq!(problem(command), None, "{command}");
    }
}

#[test]
fn refuses_make_with_an_untracked_file() {
    let found = problem("make -f Other.mk cargo-build -- -p x").unwrap();
    assert!(found.contains("make runs Other.mk"), "{found}");
    assert!(found.contains("not a tracked file"), "{found}");
}

#[test]
fn refuses_make_options_between_the_file_and_the_double_dash() {
    for command in [
        "make -f Makefile -f Other.mk cargo-build -- -p x",
        "make -f Makefile -C dir cargo-build -- -p x",
        "make -f Makefile -e cargo-build -- -p x",
        "make -f Makefile cargo-build -f Other.mk",
        "make -f Makefile cargo-build -C dir",
        "make -f Makefile cargo-build -e",
        "make -f Makefile cargo-build test",
        "make -f Makefile",
        "make -C dir -f Makefile cargo-build",
    ] {
        let found = problem(command).unwrap();
        assert!(found.contains("untracked recipe"), "{command}: {found}");
    }
}

#[test]
fn refuses_make_with_a_variable_before_or_after_the_double_dash() {
    for command in [
        "make -f Makefile SHELL=/bin/echo cargo-build",
        "make -f Makefile cargo-build SHELL=/bin/echo",
        "make -f Makefile cargo-build -- SHELL=/bin/echo",
        "make -f Makefile cargo-build -- --features x=y",
    ] {
        let found = problem(command).unwrap();
        assert!(found.contains("holding ="), "{command}: {found}");
    }
}

#[test]
fn refuses_unmodelled_and_versioned_interpreters() {
    for interpreter in [
        "awk x",
        "deno run x",
        "python3.12 x",
        "node18 x",
        "ts-node x",
    ] {
        let found = problem(interpreter).unwrap();
        assert!(
            found.contains("an interpreter the check does not read"),
            "{found}"
        );
    }
    assert_eq!(problem("python3x y"), None);
}

#[test]
fn refuses_a_symlinked_script() {
    assert_eq!(
        problem("bash scripts/link.sh").as_deref(),
        Some("bash runs scripts/link.sh, which is a tracked symbolic link, not a regular file")
    );
}

#[test]
fn relaxes_a_locked_node_modules_binary() {
    assert_eq!(
        problem("cd ./web && ./node_modules/.bin/tsc --noEmit"),
        None
    );
    let regular = set(&["web/pnpm-lock.yaml"]);
    assert!(locked_binary("web/node_modules/.bin/tsc", &regular));
    assert!(!locked_binary("node_modules/.bin/tsc", &regular));
    assert!(!locked_binary("web/node_modules/.bin/..", &regular));
    assert!(!locked_binary(
        "web/node_modules/x/node_modules/.bin/tsc",
        &regular
    ));
}

#[test]
fn refuses_a_node_modules_binary_without_a_lockfile_or_under_a_link() {
    let found = problem("./node_modules/.bin/tsc").unwrap();
    assert!(found.contains("which is not a tracked file"), "{found}");
    let regular = set(&["web/pnpm-lock.yaml"]);
    let blobs = set(&["web/pnpm-lock.yaml", "web/node_modules"]);
    let found = script_problem(
        &words(&["./web/node_modules/.bin/tsc"]),
        &regular,
        &blobs,
        "",
        &set(&["", "web"]),
    )
    .unwrap();
    assert!(
        found.contains("under the tracked symbolic link web/node_modules"),
        "{found}"
    );
    let found = script_problem(
        &words(&["./app/node_modules/.bin/tsc"]),
        &set(&["pnpm-lock.yaml"]),
        &set(&["pnpm-lock.yaml"]),
        "",
        &set(&[""]),
    )
    .unwrap();
    assert!(
        found.contains("whose directory app is not a tracked directory"),
        "{found}"
    );
}

#[test]
fn accepted_commands_yield_simple_commands_and_cd_directories() {
    let read = read_gate(
        "cd ./web && ./node_modules/.bin/tsc --noEmit",
        &directories(),
    )
    .unwrap();
    assert_eq!(
        read,
        vec![
            ("web".to_owned(), words(&["cd", "./web"])),
            (
                "web".to_owned(),
                words(&["./node_modules/.bin/tsc", "--noEmit"])
            ),
        ]
    );
    assert_eq!(
        simple_commands("a >/dev/null 2>&1; b").unwrap(),
        vec![words(&["a"]), words(&["b"])]
    );
    assert_eq!(
        simple_commands("a || b | c\nd").unwrap(),
        vec![words(&["a"]), words(&["b"]), words(&["c"]), words(&["d"])]
    );
    assert_eq!(
        command_word(&words(&["if", "test", "-f", "x"])).unwrap(),
        words(&["test", "-f", "x"])
    );
    assert_eq!(
        command_word(&words(&["then", "fi"])).unwrap(),
        Vec::<String>::new()
    );
    let read = read_gate("cd ./web && cd . && true", &directories()).unwrap();
    assert_eq!(read[2].0, "web");
    assert_eq!(problem("bash tests/run.sh"), None);
    assert_eq!(problem("cargo test --workspace"), None);
}
