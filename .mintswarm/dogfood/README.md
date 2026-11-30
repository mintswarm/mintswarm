# Dogfooding tools

The scripts here run mintswarm's pipeline by hand while the Rust runner is being built. Each is a transient stand-in for a `mintswarm-runner tool <name>` command.

## Project setup

`project-setup.yaml` stands in for the setting the plane stores with a project's setup: the factory's branches, starting with `branches.work`, the work branch the factory integrates into (`master` here). It is read from the checkout, never at a ref, and is not part of `.mintswarm/config.yaml`, which itself lives on the work branch.

- `project-setup.py work-branch` is its one reader outside Rust. The `whitespace` and `packs-check` gates run its `diff-check` and `packs-check` subcommands, which check against `origin/<work branch>`, `github/common.sh` wraps it as `msw_work_branch` for `push.sh`, and the Python tools in `github/` load it by path for their `--base` defaults and `land.py`'s base.
- `load_project_setup` in `crates/config` is its schema: `branches` and `branches.work` are required, any other key is refused, and the name must be a valid branch name (`git check-ref-format refs/heads/<name>` accepts it, it does not start with `-` and it is not `HEAD`).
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

## Running a ported tool

The session runs a ported tool from a `mintswarm-runner` built at the work branch, never at the job's own branch, so a change cannot rewrite the tools that judge it:

```sh
bash <work-branch checkout>/.mintswarm/dogfood/runner-at-base.sh [--base REF] [--head REF] <tool> [ARGS...]
```

- It runs from the job worktree as its working directory, using the work-branch checkout's copy of `runner-at-base.sh`, never the job worktree's own copy.
- `--base` defaults to `origin/<work branch>`, read by `project-setup.py`, and `--head` to `HEAD`. The helper never fetches, so callers fetch `origin/<work branch>` first; a stale ref gives an older merge base, and a missing one a refusal, never a build from `HEAD`.
- The binary is built at the one merge base of `--base` and `--head`, under `build/runner-at-base/<merge-base>/` of the working directory's repository, with a shared cargo target and `flock` locks under `build/runner-at-base/`; the three most recently used merge bases are kept. `MSW_RUNNER_AT_BASE_BACKSTOP`, `MSW_RUNNER_AT_BASE_RUSTUP_CAP` and `MSW_RUNNER_AT_BASE_BUILD_CAP` bound the lock waits, `rustup` and `cargo`.
- Everything after the tool name goes to `mintswarm-runner tool <tool>` unchanged, and stdout belongs to the tool alone. The helper exits with the tool's own code, and with 2 and one `runner-at-base.sh: ` line on stderr for any failure of its own: usage, setup, merge base, lock, build or cap.
- `gate-select.sh` is a caller of the helper: it keeps its `--protocol` handshake and runs `runner-at-base.sh --base B --head H gate-select ARGS`. `gate-select-selftest` covers both.
