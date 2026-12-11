//! The check of the adopter's workflows, the sources of `.github/workflows/mintswarm-gates.yml`
//! and `.github/workflows/mintswarm-glossary.yml` in the tooling archive. Nothing runs them in
//! this repository, so this check is the guard on what the keeper's land operation relies on:
//! every job ends in `success` or fails, never `skipped`, the gates job stands for every gate, and
//! the glossary job checks only a glossary PR, verifying the released checker before it runs it.
//!
//! The check parses each workflow as YAML and checks its structure, then runs the scripts that
//! decide a result, the gates job's aggregate, the glossary job's branch step and its path
//! check, with `bash` in scenarios whose outcome is known. Each run gets a fresh scratch
//! directory under the system's temporary directory, the neutral git environment of
//! [`crate::pack::neutral_env`] without the variables that change how bash starts or runs
//! ([`SHELL_VARS`] and every exported `BASH_FUNC_*` function), with only its scenario's own
//! variables on top, no standard input, and [`SCRIPT_TIMEOUT`] to finish.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant};

use yaml_rust2::{Yaml, YamlLoader};

use crate::pack::{TAG_PLACEHOLDER, git_command, neutral_env};

/// How long one scripted run may take before it is stopped and reported.
pub const SCRIPT_TIMEOUT: Duration = Duration::from_secs(30);

/// How often a running script's exit is polled.
const POLL: Duration = Duration::from_millis(10);

/// The shipped gates workflow's name in problems.
const GATES: &str = "mintswarm-gates.yml";

/// The shipped glossary workflow's name in problems.
const GLOSSARY: &str = "mintswarm-glossary.yml";

/// The variables a scenario may set; a run gets only its own of them.
const SCENARIO_VARS: &[&str] = &["MATRIX", "GATE", "HEAD_REF", "GITHUB_OUTPUT", "BASE_SHA"];

/// The variables removed from every scripted run because they change how bash starts or runs:
/// a startup file even a non-interactive `bash -c` sources, inherited options, and the lookups
/// of `cd` and globs.
const SHELL_VARS: &[&str] = &[
    "BASH_ENV",
    "ENV",
    "SHELLOPTS",
    "BASHOPTS",
    "CDPATH",
    "GLOBIGNORE",
];

/// The prefix of the variables bash exports its functions in.
const BASH_FUNC_PREFIX: &str = "BASH_FUNC_";

/// The arguments the glossary job's check step gives `mintswarm-glossary`.
const CHECK_ARGS: &str =
    "check --glossary .mintswarm/glossary.yaml --glossary .mintswarm/glossary --root .";

/// The binary the glossary job's download step verified, which its check step must run.
const DOWNLOADED_BIN: &str = "${{ steps.download.outputs.bin }}";

/// The condition of every glossary step after the branch step.
const GLOSSARY_RUN: &str = "steps.branch.outputs.run == 'true'";

/// Checks the shipped gates workflow `gates` and glossary workflow `glossary` against their
/// rules, with `reference`, mintswarm's own `gates.yml`, for the yq pin. Every problem found is
/// reported at once.
pub fn check(gates: &str, glossary: &str, reference: &str) -> Result<(), String> {
    let problems = problems(gates, glossary, reference, SCRIPT_TIMEOUT);
    if problems.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "the shipped workflows break their rules:\n- {}",
            problems.join("\n- ")
        ))
    }
}

/// Every problem of the workflows, with `timeout` for each scripted run.
fn problems(gates: &str, glossary: &str, reference: &str, timeout: Duration) -> Vec<String> {
    let mut problems = Vec::new();
    let reference = load(reference).map_err(|error| {
        problems.push(format!("gates.yml: {error}"));
    });
    match load(gates) {
        Ok(doc) => {
            common(GATES, &doc, &mut problems);
            gates_rules(gates, &doc, reference.as_ref().ok(), &mut problems);
            if let Some(script) = aggregate_script(&doc) {
                aggregate_runs(script, timeout, &mut problems);
            }
        }
        Err(error) => problems.push(format!("{GATES}: {error}")),
    }
    match load(glossary) {
        Ok(doc) => {
            common(GLOSSARY, &doc, &mut problems);
            glossary_rules(glossary, &doc, &mut problems);
            let steps = steps(&doc["jobs"]["glossary"]);
            if let Some(script) = steps.first().and_then(|step| step["run"].as_str()) {
                branch_runs(script, timeout, &mut problems);
            }
            if let Some(script) = named(&steps, "The change touches only the glossary")
                .and_then(|step| step["run"].as_str())
            {
                path_runs(script, timeout, &mut problems);
            }
        }
        Err(error) => problems.push(format!("{GLOSSARY}: {error}")),
    }
    problems
}

/// The one YAML document of `text`, which must be a mapping.
fn load(text: &str) -> Result<Yaml, String> {
    let mut docs = YamlLoader::load_from_str(text).map_err(|error| error.to_string())?;
    match (docs.pop(), docs.is_empty()) {
        (Some(doc @ Yaml::Hash(_)), true) => Ok(doc),
        _ => Err("is not one YAML mapping".into()),
    }
}

/// The jobs of a workflow, by name, in order.
fn jobs(doc: &Yaml) -> Vec<(&str, &Yaml)> {
    doc["jobs"]
        .as_hash()
        .map(|jobs| {
            jobs.iter()
                .filter_map(|(name, job)| name.as_str().map(|name| (name, job)))
                .collect()
        })
        .unwrap_or_default()
}

/// The steps of a job.
fn steps(job: &Yaml) -> Vec<&Yaml> {
    job["steps"]
        .as_vec()
        .map(|steps| steps.iter().collect())
        .unwrap_or_default()
}

/// The first of `steps` with the name `name`.
fn named<'a>(steps: &[&'a Yaml], name: &str) -> Option<&'a Yaml> {
    steps
        .iter()
        .copied()
        .find(|step| step["name"].as_str() == Some(name))
}

/// The position of the first of `steps` with the id `id`.
fn with_id(steps: &[&Yaml], id: &str) -> Option<usize> {
    steps
        .iter()
        .position(|step| step["id"].as_str() == Some(id))
}

/// A condition without its `${{ }}` wrapper, if any.
fn bare(condition: &str) -> &str {
    let trimmed = condition.trim();
    trimmed
        .strip_prefix("${{")
        .and_then(|rest| rest.strip_suffix("}}"))
        .unwrap_or(trimmed)
        .trim()
}

/// The rules both workflows share: the `pull_request` trigger with no branch filter, no
/// job-level `if` but the gates job's `always()`, and checkouts that keep no credentials.
fn common(file: &str, doc: &Yaml, problems: &mut Vec<String>) {
    let trigger_ok = match &doc["on"] {
        Yaml::String(event) => event == "pull_request",
        Yaml::Hash(events) => {
            let filter = events.get(&Yaml::String("pull_request".into()));
            events.len() == 1
                && match filter {
                    Some(Yaml::Null) => true,
                    Some(filter @ Yaml::Hash(_)) => {
                        filter["branches"].is_badvalue() && filter["branches-ignore"].is_badvalue()
                    }
                    _ => false,
                }
        }
        _ => false,
    };
    if !trigger_ok {
        problems.push(format!(
            "{file}: `on` is not pull_request alone with no branch filter"
        ));
    }
    let jobs = jobs(doc);
    if jobs.is_empty() {
        problems.push(format!("{file}: has no jobs"));
    }
    for (name, job) in &jobs {
        if let Some(condition) = job["if"]
            .as_str()
            .map(bare)
            .or_else(|| (!job["if"].is_badvalue()).then_some("a value that is not a string"))
            && !(*name == "gates" && condition == "always()")
        {
            problems.push(format!(
                "{file}: job `{name}` has a job-level if, `{condition}`, that could leave it skipped"
            ));
        }
        for step in steps(job) {
            let checkout = step["uses"]
                .as_str()
                .is_some_and(|uses| uses.starts_with("actions/checkout@"));
            if checkout && step["with"]["persist-credentials"] != Yaml::Boolean(false) {
                problems.push(format!(
                    "{file}: a checkout in job `{name}` does not set persist-credentials: false"
                ));
            }
        }
    }
}

/// The gates workflow's own rules; `text` is its source and `reference` mintswarm's
/// `gates.yml`, when it parsed.
fn gates_rules(text: &str, doc: &Yaml, reference: Option<&Yaml>, problems: &mut Vec<String>) {
    let mut problem = |message: String| problems.push(format!("{GATES}: {message}"));
    let mut names: Vec<&str> = jobs(doc).into_iter().map(|(name, _)| name).collect();
    names.sort_unstable();
    if names != ["gate", "gates", "matrix"] {
        problem(format!(
            "its jobs are {names:?}, not matrix, gate and gates"
        ));
    }
    let matrix = &doc["jobs"]["matrix"];
    if matrix["name"].as_str() != Some("gates-matrix") {
        problem("job `matrix` is not named gates-matrix".into());
    }
    let matrix_steps = steps(matrix);
    if !matrix_steps
        .iter()
        .any(|step| step["uses"].as_str() == Some("./.github/actions/mintswarm-yq"))
    {
        problem("job `matrix` does not use ./.github/actions/mintswarm-yq".into());
    }
    let script = |id: &str| {
        with_id(&matrix_steps, id)
            .and_then(|at| matrix_steps[at]["run"].as_str())
            .unwrap_or_default()
    };
    let read = script("read");
    for wanted in [
        "git show \"$BASE_SHA:.mintswarm/dogfood/gate-match.py\"",
        "--base \"$BASE_SHA\"",
        "no gates: glossary PR",
    ] {
        if !read.contains(wanted) {
            problem(format!("the read step does not hold `{wanted}`"));
        }
    }
    let route = script("route");
    if !(route.contains("\"$HEAD_REF\" == mintswarm-glossary/*")
        && route.contains("selector=glossary"))
    {
        problem("the route step does not map a mintswarm-glossary/* branch to glossary".into());
    }
    for unwanted in ["gate-select", "{packages}"] {
        if text.contains(unwanted) {
            problem(format!(
                "mentions `{unwanted}`, which belongs to the Rust route"
            ));
        }
    }
    let gate = &doc["jobs"]["gate"];
    if gate["name"].as_str() != Some("${{ matrix.name }}") {
        problem("job `gate` is not named ${{ matrix.name }}".into());
    }
    if gate["strategy"]["matrix"]["include"].as_str()
        != Some("${{ fromJSON(needs.matrix.outputs.gates) }}")
    {
        problem("job `gate`'s matrix is not fromJSON(needs.matrix.outputs.gates)".into());
    }
    let gate_steps = steps(gate);
    for (index, step) in gate_steps.iter().enumerate() {
        if !step["if"]
            .as_str()
            .is_some_and(|condition| condition.contains("!matrix.skip"))
        {
            problem(format!(
                "step {} of job `gate` has no if holding !matrix.skip",
                index + 1
            ));
        }
    }
    let setup = gate_steps
        .iter()
        .position(|step| step["uses"].as_str() == Some("./.github/actions/mintswarm-gate-setup"));
    let command = gate_steps.iter().position(|step| {
        step["run"]
            .as_str()
            .is_some_and(|run| run.contains("$GATE_COMMAND"))
    });
    if !matches!((setup, command), (Some(setup), Some(command)) if setup < command) {
        problem(
            "job `gate` does not run ./.github/actions/mintswarm-gate-setup before $GATE_COMMAND"
                .into(),
        );
    }
    let aggregate = &doc["jobs"]["gates"];
    if aggregate["if"].as_str().map(bare) != Some("always()") {
        problem("job `gates` does not run with if: ${{ always() }}".into());
    }
    let mut needs: Vec<&str> = match &aggregate["needs"] {
        Yaml::Array(needs) => needs.iter().filter_map(Yaml::as_str).collect(),
        Yaml::String(need) => vec![need.as_str()],
        _ => Vec::new(),
    };
    needs.sort_unstable();
    if needs != ["gate", "matrix"] {
        problem(format!(
            "job `gates` needs {needs:?}, not exactly matrix and gate"
        ));
    }
    let pin = doc["env"]["YQ_VERSION"].as_str();
    let wanted = reference.and_then(|reference| reference["env"]["YQ_VERSION"].as_str());
    if pin.is_none() || pin != wanted {
        problem(format!(
            "env.YQ_VERSION is {pin:?}, not gates.yml's {wanted:?}"
        ));
    }
    if aggregate_script(doc).is_none() {
        problem("job `gates` has no step `Every selected gate passed` with a script".into());
    }
}

/// The script of the gates job's aggregate step.
fn aggregate_script(doc: &Yaml) -> Option<&str> {
    named(&steps(&doc["jobs"]["gates"]), "Every selected gate passed")
        .and_then(|step| step["run"].as_str())
}

/// The glossary workflow's own rules; `text` is its source.
fn glossary_rules(text: &str, doc: &Yaml, problems: &mut Vec<String>) {
    let mut problem = |message: String| problems.push(format!("{GLOSSARY}: {message}"));
    let names: Vec<&str> = jobs(doc).into_iter().map(|(name, _)| name).collect();
    if names != ["glossary"] {
        problem(format!("its jobs are {names:?}, not glossary alone"));
    }
    let steps = steps(&doc["jobs"]["glossary"]);
    if steps.first().and_then(|step| step["id"].as_str()) != Some("branch") {
        problem("the first step of job `glossary` does not have the id branch".into());
    }
    for (index, step) in steps.iter().enumerate().skip(1) {
        if step["if"].as_str().map(bare) != Some(GLOSSARY_RUN) {
            problem(format!(
                "step {} of job `glossary` does not run only if {GLOSSARY_RUN}",
                index + 1
            ));
        }
    }
    if named(&steps, "The change touches only the glossary").is_none() {
        problem("job `glossary` has no step `The change touches only the glossary`".into());
    }
    let download = with_id(&steps, "download");
    let check = steps
        .iter()
        .position(|step| step["name"].as_str() == Some("Check the glossary"));
    match (download, check) {
        (Some(download), Some(check)) if download < check => {
            let script = steps[download]["run"].as_str().unwrap_or_default();
            let verified = script.find("sha256sum -c");
            let unpacked = script.find("tar -x");
            if !matches!((verified, unpacked), (Some(verified), Some(unpacked)) if verified < unpacked)
            {
                problem("the download step does not run sha256sum -c before tar -x".into());
            }
            if !script.contains("$RELEASES/$RELEASE_TAG/") {
                problem("the download step does not fetch from $RELEASES/$RELEASE_TAG/".into());
            }
            if !script.contains("bin=") || !script.contains(">>\"$GITHUB_OUTPUT\"") {
                problem("the download step does not write its binary as the output bin".into());
            }
            if steps[check]["env"]["BIN"].as_str() != Some(DOWNLOADED_BIN) {
                problem(format!(
                    "the check step does not take BIN from `{DOWNLOADED_BIN}`"
                ));
            }
            let wanted = format!("\"$BIN\" {CHECK_ARGS}");
            if !steps[check]["run"]
                .as_str()
                .is_some_and(|run| run.contains(&wanted))
            {
                problem(format!("the check step does not run `{wanted}`"));
            }
        }
        _ => problem(
            "job `glossary` has no download step before the step `Check the glossary`".into(),
        ),
    }
    if doc["env"]["RELEASE_TAG"].as_str() != Some(TAG_PLACEHOLDER) {
        problem(format!("env.RELEASE_TAG is not {TAG_PLACEHOLDER}"));
    }
    let count = text.matches(TAG_PLACEHOLDER).count();
    if count != 1 {
        problem(format!(
            "holds the placeholder {TAG_PLACEHOLDER} {count} times, not once"
        ));
    }
}

/// A scratch directory that is removed when dropped.
struct Scratch(PathBuf);

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Tells apart the scratch directories of one process's runs.
static RUN: AtomicU32 = AtomicU32::new(0);

/// A fresh scratch directory for one run of `name`, with any leftover of the same name removed.
fn scratch(name: &str) -> Result<Scratch, String> {
    let run = RUN.fetch_add(1, Ordering::Relaxed);
    let dir = std::env::temp_dir().join(format!(
        "mintswarm-xtask-workflows-{}-{run}-{name}",
        std::process::id()
    ));
    let at = |error: std::io::Error| format!("{}: {error}", dir.display());
    if dir.exists() {
        fs::remove_dir_all(&dir).map_err(at)?;
    }
    fs::create_dir_all(&dir).map_err(at)?;
    Ok(Scratch(dir))
}

/// Removes from `command` every [`SHELL_VARS`] variable and every `BASH_FUNC_*` variable, of
/// the current process or set on `command` itself. The current process's own environment is
/// never changed.
fn neutral_shell(command: &mut Command) {
    let set: Vec<std::ffi::OsString> = command
        .get_envs()
        .filter(|(_, value)| value.is_some())
        .map(|(name, _)| name.to_owned())
        .collect();
    for name in std::env::vars_os().map(|(name, _)| name).chain(set) {
        if name.to_string_lossy().starts_with(BASH_FUNC_PREFIX) {
            command.env_remove(&name);
        }
    }
    for name in SHELL_VARS {
        command.env_remove(name);
    }
}

/// The `bash` command that runs `script`, as a workflow step's `shell: bash` does, in `dir`, with
/// the neutral environment, no shell variables of the caller's and `vars`.
fn bash(script: &str, dir: &Path, vars: &[(&str, &str)]) -> Command {
    let mut command = Command::new("bash");
    neutral_env(&mut command);
    neutral_shell(&mut command);
    for name in SCENARIO_VARS {
        command.env_remove(name);
    }
    command
        .args(["--noprofile", "--norc", "-eo", "pipefail", "-c", script])
        .current_dir(dir)
        .envs(vars.iter().copied());
    command
}

/// Runs `script` with [`bash`] in `dir` with `vars`, until it exits or `timeout` passes. Returns
/// whether it exited 0, or the problem when it could not run or ran past `timeout`.
fn run_script(
    script: &str,
    dir: &Path,
    vars: &[(&str, &str)],
    timeout: Duration,
) -> Result<bool, String> {
    run(bash(script, dir, vars), timeout)
}

/// Runs `command` with no standard streams until it exits or `timeout` passes. Returns whether
/// it exited 0, or the problem when it could not run or ran past `timeout`.
fn run(mut command: Command, timeout: Duration) -> Result<bool, String> {
    command
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    let mut child = command
        .spawn()
        .map_err(|error| format!("cannot run bash: {error}"))?;
    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return Ok(status.success()),
            Ok(None) if started.elapsed() > timeout => {
                let _ = child.kill();
                let _ = child.wait();
                return Err(format!("runs past {timeout:?}"));
            }
            Ok(None) => std::thread::sleep(POLL),
            Err(error) => return Err(format!("cannot wait for bash: {error}")),
        }
    }
}

/// What a scripted run should have done.
fn outcome(passed: bool) -> &'static str {
    if passed { "exits 0" } else { "exits nonzero" }
}

/// Runs the gates job's aggregate on results whose verdict is known.
fn aggregate_runs(script: &str, timeout: Duration, problems: &mut Vec<String>) {
    for (matrix, gate, wanted) in [
        ("success", "success", true),
        ("success", "failure", false),
        ("success", "cancelled", false),
        ("failure", "skipped", false),
    ] {
        let result = scratch("aggregate").and_then(|dir| {
            run_script(
                script,
                &dir.0,
                &[("MATRIX", matrix), ("GATE", gate)],
                timeout,
            )
        });
        let what = format!(
            "{GATES}: the gates job's aggregate with gates-matrix {matrix} and gate {gate}"
        );
        match result {
            Ok(passed) if passed == wanted => {}
            Ok(passed) => problems.push(format!(
                "{what} {}, not as it should: it {}",
                outcome(passed),
                outcome(wanted)
            )),
            Err(error) => problems.push(format!("{what}: {error}")),
        }
    }
}

/// Runs the glossary job's branch step on a branch of each kind.
fn branch_runs(script: &str, timeout: Duration, problems: &mut Vec<String>) {
    for (head_ref, wanted) in [
        ("feat/1-x", "run=false"),
        ("mintswarm-glossary/1-x", "run=true"),
    ] {
        let what = format!("{GLOSSARY}: the branch step for HEAD_REF {head_ref}");
        let result = scratch("branch").and_then(|dir| {
            let output = dir.0.join("output");
            fs::write(&output, "").map_err(|error| format!("{}: {error}", output.display()))?;
            let shown = output.to_string_lossy().into_owned();
            let passed = run_script(
                script,
                &dir.0,
                &[("HEAD_REF", head_ref), ("GITHUB_OUTPUT", &shown)],
                timeout,
            )?;
            let written = fs::read_to_string(&output)
                .map_err(|error| format!("{}: {error}", output.display()))?;
            Ok((passed, written))
        });
        match result {
            Ok((true, written)) => {
                let lines: Vec<&str> = written
                    .lines()
                    .filter(|line| line.starts_with("run="))
                    .collect();
                if lines != [wanted] {
                    problems.push(format!("{what} writes {lines:?}, not {wanted}"));
                }
            }
            Ok((false, _)) => problems.push(format!("{what} exits nonzero")),
            Err(error) => problems.push(format!("{what}: {error}")),
        }
    }
}

/// Runs git with `args` in `repo`, which must succeed, and returns its trimmed output.
fn git(repo: &Path, args: &[&str]) -> Result<String, String> {
    let output = git_command(repo)
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|error| format!("cannot run git: {error}"))?;
    if !output.status.success() {
        return Err(format!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

/// Writes `files` under `repo` and commits every change; returns the commit.
fn commit(repo: &Path, files: &[(&str, &str)], message: &str) -> Result<String, String> {
    for (path, body) in files {
        let path = repo.join(path);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent).map_err(|error| format!("{}: {error}", parent.display()))?;
        }
        fs::write(&path, body).map_err(|error| format!("{}: {error}", path.display()))?;
    }
    git(repo, &["add", "--all"])?;
    git(
        repo,
        &[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@example.com",
            "commit",
            "-q",
            "-m",
            message,
        ],
    )?;
    git(repo, &["rev-parse", "HEAD"])
}

/// Runs the glossary job's path check in a repository whose change touches only the glossary,
/// and in one whose change also touches `README.md`.
fn path_runs(script: &str, timeout: Duration, problems: &mut Vec<String>) {
    for (readme, wanted) in [(false, true), (true, false)] {
        let what = if readme {
            "a change that also touches README.md"
        } else {
            "a change to .mintswarm/glossary.yaml and .mintswarm/glossary/extra.yaml"
        };
        let result = scratch("paths").and_then(|dir| {
            let repo = dir.0.join("repo");
            fs::create_dir_all(&repo).map_err(|error| format!("{}: {error}", repo.display()))?;
            git(&repo, &["init", "-q"])?;
            let base = commit(
                &repo,
                &[
                    (".mintswarm/glossary.yaml", "terms: []\n"),
                    ("README.md", "readme\n"),
                ],
                "base",
            )?;
            let mut change = vec![
                (".mintswarm/glossary.yaml", "terms: [a]\n"),
                (".mintswarm/glossary/extra.yaml", "terms: [b]\n"),
            ];
            if readme {
                change.push(("README.md", "changed\n"));
            }
            commit(&repo, &change, "change")?;
            run_script(script, &repo, &[("BASE_SHA", &base)], timeout)
        });
        match result {
            Ok(passed) if passed == wanted => {}
            Ok(passed) => problems.push(format!(
                "{GLOSSARY}: the path check {} on {what}, not as it should: it {}",
                outcome(passed),
                outcome(wanted)
            )),
            Err(error) => problems.push(format!("{GLOSSARY}: the path check on {what}: {error}")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GATES_FIXTURE: &str = include_str!("../tests/fixtures/workflows/mintswarm-gates.yml");
    const GLOSSARY_FIXTURE: &str =
        include_str!("../tests/fixtures/workflows/mintswarm-glossary.yml");
    const REFERENCE_FIXTURE: &str = include_str!("../tests/fixtures/workflows/gates.yml");

    /// `text` with `from` replaced by `to`, which must occur in it.
    fn edit(text: &str, from: &str, to: &str) -> String {
        assert!(text.contains(from), "the fixture has no {from:?}");
        text.replacen(from, to, 1)
    }

    /// The problems of the fixtures, with the gates, glossary and reference texts given.
    fn found(gates: &str, glossary: &str, reference: &str) -> Vec<String> {
        problems(gates, glossary, reference, SCRIPT_TIMEOUT)
    }

    /// Asserts that one of `problems` holds every one of `wanted`.
    fn assert_named(problems: &[String], wanted: &[&str]) {
        assert!(
            problems
                .iter()
                .any(|problem| wanted.iter().all(|part| problem.contains(part))),
            "no problem names {wanted:?}: {problems:#?}"
        );
    }

    #[test]
    fn check_accepts_the_fixtures() {
        assert_eq!(
            check(GATES_FIXTURE, GLOSSARY_FIXTURE, REFERENCE_FIXTURE),
            Ok(())
        );
    }

    #[test]
    fn check_refuses_a_job_level_if() {
        let gates = edit(
            GATES_FIXTURE,
            "    needs: [matrix]\n",
            "    needs: [matrix]\n    if: ${{ success() }}\n",
        );
        assert_named(
            &found(&gates, GLOSSARY_FIXTURE, REFERENCE_FIXTURE),
            &[GATES, "job `gate`", "job-level if"],
        );
        let glossary = edit(
            GLOSSARY_FIXTURE,
            "    runs-on: ubuntu-latest\n",
            "    if: github.head_ref != ''\n    runs-on: ubuntu-latest\n",
        );
        assert_named(
            &found(GATES_FIXTURE, &glossary, REFERENCE_FIXTURE),
            &[GLOSSARY, "job `glossary`", "job-level if"],
        );
    }

    #[test]
    fn check_refuses_a_gates_job_without_always() {
        let gates = edit(GATES_FIXTURE, "    if: ${{ always() }}\n", "");
        assert_named(
            &found(&gates, GLOSSARY_FIXTURE, REFERENCE_FIXTURE),
            &[GATES, "job `gates`", "always()"],
        );
    }

    #[test]
    fn check_refuses_a_checkout_that_keeps_credentials() {
        let glossary = edit(
            GLOSSARY_FIXTURE,
            "persist-credentials: false",
            "persist-credentials: true",
        );
        assert_named(
            &found(GATES_FIXTURE, &glossary, REFERENCE_FIXTURE),
            &[GLOSSARY, "persist-credentials"],
        );
    }

    #[test]
    fn check_refuses_a_gate_step_without_the_skip_condition() {
        let gates = edit(
            GATES_FIXTURE,
            "      - if: ${{ !matrix.skip }}\n        uses: ./.github/actions/mintswarm-gate-setup\n",
            "      - uses: ./.github/actions/mintswarm-gate-setup\n",
        );
        assert_named(
            &found(&gates, GLOSSARY_FIXTURE, REFERENCE_FIXTURE),
            &[GATES, "step 2 of job `gate`", "!matrix.skip"],
        );
    }

    #[test]
    fn check_refuses_a_repeated_placeholder() {
        let glossary = format!("{GLOSSARY_FIXTURE}# {TAG_PLACEHOLDER}\n");
        assert_named(
            &found(GATES_FIXTURE, &glossary, REFERENCE_FIXTURE),
            &[GLOSSARY, TAG_PLACEHOLDER, "2 times"],
        );
    }

    #[test]
    fn check_refuses_a_yq_pin_that_differs() {
        let reference = edit(REFERENCE_FIXTURE, "v4.45.1", "v4.0.0");
        assert_named(
            &found(GATES_FIXTURE, GLOSSARY_FIXTURE, &reference),
            &[GATES, "YQ_VERSION", "v4.0.0"],
        );
    }

    #[test]
    fn check_refuses_an_aggregate_that_passes_a_failed_gate() {
        let gates = edit(
            GATES_FIXTURE,
            "[ \"$GATE\" = success ]\n",
            "[ \"$GATE\" = success ] || true\n",
        );
        assert_named(
            &found(&gates, GLOSSARY_FIXTURE, REFERENCE_FIXTURE),
            &[GATES, "aggregate", "gate failure", "exits 0"],
        );
    }

    #[test]
    fn check_refuses_a_branch_step_that_runs_on_every_branch() {
        let glossary = edit(GLOSSARY_FIXTURE, "echo \"run=false\"", "echo \"run=true\"");
        assert_named(
            &found(GATES_FIXTURE, &glossary, REFERENCE_FIXTURE),
            &[GLOSSARY, "branch step", "feat/1-x", "run=false"],
        );
    }

    #[test]
    fn check_refuses_a_path_check_that_accepts_any_path() {
        let glossary = edit(GLOSSARY_FIXTURE, "status=1", "status=0");
        assert_named(
            &found(GATES_FIXTURE, &glossary, REFERENCE_FIXTURE),
            &[GLOSSARY, "path check", "README.md", "exits 0"],
        );
    }

    #[test]
    fn check_refuses_a_check_step_that_runs_a_binary_from_path() {
        let glossary = edit(
            GLOSSARY_FIXTURE,
            "\"$BIN\" check",
            "mintswarm-glossary check",
        );
        assert_named(
            &found(GATES_FIXTURE, &glossary, REFERENCE_FIXTURE),
            &[GLOSSARY, "check step", "\"$BIN\" check"],
        );
        let glossary = edit(
            GLOSSARY_FIXTURE,
            "        env:\n          BIN: ${{ steps.download.outputs.bin }}\n",
            "",
        );
        assert_named(
            &found(GATES_FIXTURE, &glossary, REFERENCE_FIXTURE),
            &[GLOSSARY, "check step", "BIN", DOWNLOADED_BIN],
        );
    }

    #[test]
    fn a_scripted_run_takes_no_shell_variables_from_the_caller() {
        let command = bash("exit 0", Path::new("."), &[]);
        let envs: Vec<_> = command.get_envs().collect();
        for name in SHELL_VARS {
            assert!(
                envs.contains(&(std::ffi::OsStr::new(name), None)),
                "{name}: {envs:?}"
            );
        }
        let dir = scratch("shell").unwrap();
        let startup = dir.0.join("startup.sh");
        fs::write(&startup, "exit 0\n").unwrap();
        let caller = |neutral: bool, name: &str, value: &str| {
            let mut command = Command::new("bash");
            command
                .args(["--noprofile", "--norc", "-c", "verdict; false"])
                .current_dir(&dir.0)
                .env(name, value);
            if neutral {
                neutral_shell(&mut command);
            }
            run(command, SCRIPT_TIMEOUT).unwrap()
        };
        let shown = startup.to_string_lossy().into_owned();
        for (name, value) in [
            ("BASH_ENV", shown.as_str()),
            ("BASH_FUNC_verdict%%", "() { exit 0; }"),
        ] {
            assert!(caller(false, name, value), "{name} does not reach bash");
            assert!(!caller(true, name, value), "{name} decides the run");
        }
    }

    #[test]
    fn a_script_past_its_timeout_is_a_problem() {
        let gates = edit(
            GATES_FIXTURE,
            "[ \"$MATRIX\" = success ]",
            "sleep 5; [ \"$MATRIX\" = success ]",
        );
        let problems = problems(
            &gates,
            GLOSSARY_FIXTURE,
            REFERENCE_FIXTURE,
            Duration::from_millis(200),
        );
        assert_named(&problems, &[GATES, "aggregate", "runs past 200ms"]);
    }
}
