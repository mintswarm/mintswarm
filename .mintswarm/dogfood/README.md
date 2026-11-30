# Dogfooding tools

The scripts here run mintswarm's pipeline by hand while the Rust runner is being built. Each is a transient stand-in for a `mintswarm-runner tool <name>` command.

## Project setup

`project-setup.yaml` stands in for the project record the plane will store (design #892 §4, §5.7): the project's repositories, trackers, factory definitions and settings locations, memory store and decision tracker. Each repository's `work_branch` is the branch the factory integrates into (`master` here). The file is read from the checkout, never at a ref, and is not part of `.mintswarm/config.yaml`, which itself lives on the work branch.

- `project-setup.py` is its one reader outside Rust. Its `work-branch` prints the work branch, the `whitespace` and `packs-check` gates run its `diff-check` and `packs-check` subcommands, which check against `origin/<work branch>`, `github/common.sh` wraps it as `msw_work_branch` for `push.sh`, and the Python tools in `github/` load it by path for their `--base` defaults and `land.py`'s base. `load_setup()` returns the checked document.
- `load_project_setup` in `crates/config` is its schema and returns the `ProjectRecord`. The root is a mapping with six keys, each required and checked in this order, and any other key is refused as `unknown key` at its path:
  - `project`: a non-empty string, the project's id and name.
  - `repositories`: a non-empty list of `{repo_key, repo, work_branch}`.
  - `trackers`: a non-empty list of `{tracker_key, repo}`.
  - `locations`: `definitions` and `settings`, each `{repo, ref, path}`.
  - `memories`: `{backend: github-branch, repo, branch}`.
  - `decision_tracker`: the `tracker_key` of one of the trackers.
- A repo key or tracker key is one path component: not empty, not starting with `.`, with no `/` or NUL. A `repo` is `owner/name`. A location `path` is empty or `/`-separated segments none of which is empty, `.` or `..`. A branch name (`work_branch`, `ref`, `branch`) must be valid: `git check-ref-format refs/heads/<name>` accepts it, it does not start with `-` and it is not `HEAD`. A repo key, tracker key or `repo` already given in its list, the `repo` compared in ASCII lower case, is refused at the later entry. Every refusal names the key path it is at, such as `repositories[1].repo_key` or `decision_tracker`.
- The file names none of the record's other fields, and the Rust reader fills them in as dogfood stand-ins, not settings: no owner, mode `owned`, weight 1, every host `github`, every tracker `tracking` with mapping `default`, and no installations.
- The work branch `project-setup.py` reports is the one of the repository whose remote is the checkout's. With one repository it is that one's, without asking git. With several, it is the one whose `repo` matches the `owner/name` of `origin` in the setup file's directory, ignoring ASCII case; no origin or no match is refused at `repositories`.
- Both readers run the case table `crates/config/tests/conformance/project-setup.json`: the Rust one in `crates/config/tests/setup.rs`, the Python one in `github/selftest.sh`.

## Lockstep with Rust

While a tool exists both as a Python script here and as a Rust command, the two change together:

- A change to the tool's behaviour or wording changes the Python script and the Rust command in the same PR.
- Rust's wording is the reference. Where the two differ, the Python script takes the Rust text.
- Once the tool's gate lands, its self-test runs against either implementation. Unset, it runs the Python script; with `MSW_IMPL=rust` and `MSW_RUST_BIN=<path of mintswarm-runner>`, it runs `<path> tool <name>`. Any other `MSW_IMPL`, or a `MSW_RUST_BIN` that is not an executable file, exits 2.
- The gate is the self-test's gate name followed by `-rust` in `pipeline.gates.run`, so one gate can serve two tools. It builds `mintswarm-runner` into `build/target` and runs the self-test with the switch on. Only tools whose gate is named in the table below have one.
- Under the switch, a case or wording that only the Python has is skipped, and the self-test prints the Rust test that mirrors it: `skip <check>: under Rust, <test> in <path> covers it`, or `skip <check>: under Rust, <test> and <test> in <path> cover it` when two tests in one file mirror it. The self-test fails unless each named `#[test]` fn exists in that file.
- Once that gate passes, the session moves from the Python script to `mintswarm-runner tool <name>` (#410).

Ported tools:

| Tool | Python | Rust | Gate |
| --- | --- | --- | --- |
| `save-output` | `save-output.py` | `mintswarm-runner tool save-output` | `save-output-selftest-rust` |
| `msw-vcs` | `msw-vcs` | `mintswarm-runner tool msw-vcs` | `msw-vcs-selftest-rust` |
| `plan-floor` | `plan-approval/floor.py` | `mintswarm-runner tool plan-floor` | `plan-approval-selftest-rust` |
| `plan-decision` | `plan-approval/decision.py` | `mintswarm-runner tool plan-decision` | `plan-approval-selftest-rust` |
