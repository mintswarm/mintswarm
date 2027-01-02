//! The `mintswarm-runner` binary: `join`, `run`, `add-service` and `probe` in the runner
//! directory, and the ported dogfood tools under `tool`.
//!
//! Every subcommand runs as `mintswarm-runner [--work-dir DIR] <subcommand>`. The work directory,
//! the current directory unless `--work-dir` names another, is the runner directory: every
//! subcommand reads the runner's config and runner-wide data, `runner.yaml` and the tracker
//! corpus, from it. A worker tool names the job's checkout it works on with `--worktree DIR`, the
//! first argument after the tool's name ([`tool::worktree`]), and never takes the current
//! directory as its checkout.

use std::ffi::OsString;
use std::io;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::process::Stdio;
use std::time::{SystemTime, UNIX_EPOCH};

use clap::{Parser, Subcommand};
use mintswarm_domain::process_log;
use mintswarm_github::GITHUB_API;
use mintswarm_rules::exit::{self, Outcome, Unusable, Verdict};
use mintswarm_runner::corpus::embed::{Embedder, model_dir};
use mintswarm_runner::daemon;
use mintswarm_runner::exec::gate_slots::SLOT_ROOT;
use mintswarm_runner::exec::store::{OutboxMode, Store, StoreError, SystemClock};
use mintswarm_runner::harness::usage::Setup;
use mintswarm_runner::join;
use mintswarm_runner::journal::{self, JOURNAL_ENV};
use mintswarm_runner::popular_names;
use mintswarm_runner::probe;
use mintswarm_runner::runner_dir::{self, ServiceKind};
use mintswarm_runner::tool::ancestor_decisions;
use mintswarm_runner::tool::decision;
use mintswarm_runner::tool::dependencies::{new_packages, prefetch, screen};
use mintswarm_runner::tool::field;
use mintswarm_runner::tool::issue;
use mintswarm_runner::tool::keep_round;
use mintswarm_runner::tool::landing_decision;
use mintswarm_runner::tool::landing_facts;
use mintswarm_runner::tool::landing_floor;
use mintswarm_runner::tool::report_gates;
use mintswarm_runner::tool::worktree;
use mintswarm_runner::tool::{
    address, approval_record, artefact, artefact_name, check, cla, commit, corpus,
    decomposition_floor, fact, frontmatter, gate_launch, gate_paths, gate_select, glossary,
    guideline_pack, identities, intake_trust, job_agent, job_inputs, metrics, msw_tracker, msw_vcs,
    plan_decision, plan_floor, pr, pr_labels, push, readiness, related, render_agents, run_gates,
    save_output, ship, size, template, verdict_subjects, wall_clock,
};

/// The mintswarm runner
#[derive(Debug, Parser)]
#[command(name = "mintswarm-runner", version, arg_required_else_help = true)]
struct Cli {
    /// The runner's work directory, the runner directory every subcommand reads its config and
    /// runner-wide data from; the current directory when not given
    #[arg(long, value_name = "PATH")]
    work_dir: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Make the work directory a runner directory: its store and a runner.yaml; with a connection
    /// string, register with the plane it names and keep the runner's key
    Join {
        /// The connection string `msw1_…` the plane gave for this runner; without it, the
        /// directory is claimed for a development plane
        #[arg(value_name = "CONNECTION_STRING")]
        connection_string: Option<String>,
    },
    /// Run in the work directory, which `join` made a runner directory
    Run,
    /// Write a systemd unit or launchd plist that runs the work directory
    AddService,
    /// Run the capability probes of the work directory's runner and print what they found
    Probe,
    /// Run a ported dogfood tool, with the command line of its Python script
    #[command(subcommand)]
    Tool(Tool),
}

#[derive(Debug, Subcommand)]
enum Tool {
    /// Save a stage's output document and result record from its reply or transcript
    #[command(
        disable_help_flag = true,
        override_usage = "mintswarm-runner tool save-output [--text] --round N INPUT OUTPUT.md"
    )]
    SaveOutput {
        /// `[--text] --round N INPUT OUTPUT.md`, checked by the tool itself
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        operands: Vec<OsString>,
    },
    /// Read the history of the job whose worktree --worktree names: msw-vcs log, diff and show
    #[command(
        name = "msw-vcs",
        disable_help_flag = true,
        override_usage = "mintswarm-runner tool msw-vcs --worktree DIR (log | diff | show) ..."
    )]
    MswVcs {
        /// The arguments of `msw-vcs`, checked by the tool itself
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        operands: Vec<OsString>,
    },
    /// Search and view the work directory's tracker corpus; with --worktree, log every call in
    /// that job's served-results log
    #[command(
        name = "tracker",
        disable_help_flag = true,
        override_usage = "mintswarm-runner [--work-dir DIR] tool tracker [--worktree DIR] (search QUERY [--state open|closed|all] [--type T]... [--tracker KEY] [--limit N] | view N [--tracker KEY])"
    )]
    Tracker {
        /// The arguments of `msw-tracker`, checked by the tool itself
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        operands: Vec<OsString>,
    },
    /// Apply the plan floor to a plan at a base commit: the port of `plan-approval/floor.py`
    #[command(
        name = "plan-floor",
        disable_help_flag = true,
        override_usage = "mintswarm-runner tool plan-floor --worktree DIR --plan PATH --components NAMES --base REF [--issue-document PATH] [--analysis PATH] [--screen PATH]"
    )]
    PlanFloor {
        /// The arguments of `floor.py`, checked by the tool itself
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        operands: Vec<OsString>,
    },
    /// Apply the decomposition floor to a decomposition at a base commit: the port of
    /// `decomposition-approval/floor.py`
    #[command(
        name = "decomposition-floor",
        disable_help_flag = true,
        override_usage = "mintswarm-runner tool decomposition-floor --worktree DIR --decomposition PATH --issue-document PATH --base REF"
    )]
    DecompositionFloor {
        /// The arguments of `floor.py`, checked by the tool itself
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        operands: Vec<OsString>,
    },
    /// Decide whether a plan needs a human: the port of `plan-approval/decision.py`
    #[command(
        name = "plan-decision",
        disable_help_flag = true,
        override_usage = "mintswarm-runner tool plan-decision --worktree DIR --issue N --components NAMES --plan PATH --issue-document PATH --analysis PATH --assessment PATH --assessment-artefact N --repo OWNER/NAME --base REF --harness NAME --model NAME [--screen PATH]"
    )]
    PlanDecision {
        /// The arguments of `decision.py`, checked by the tool itself
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        operands: Vec<OsString>,
    },
    /// Print the label changes for a PR from its diff at a base commit, without calling GitHub
    #[command(
        name = "pr-labels",
        disable_help_flag = true,
        override_usage = "mintswarm-runner tool pr-labels --worktree DIR --base COMMIT --pr-labels PATH --repo-labels PATH [--head COMMIT] [--band BAND]"
    )]
    PrLabels {
        /// The tool's arguments, checked by the tool itself
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        operands: Vec<OsString>,
    },
    /// Print a PR's CLA status, with the signatures and commits to record, from saved PR data and
    /// the config at a base commit, without calling GitHub
    #[command(
        name = "cla",
        disable_help_flag = true,
        override_usage = "mintswarm-runner tool cla --worktree DIR check --base COMMIT --pr PATH --signatures PATH --commits PATH"
    )]
    Cla {
        /// `check --base COMMIT --pr PATH --signatures PATH --commits PATH`, checked by the tool
        /// itself
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        operands: Vec<OsString>,
    },
    /// Print the gates a change selects, as gates.json, from its diff and the config at a commit
    #[command(
        name = "gate-select",
        disable_help_flag = true,
        override_usage = "mintswarm-runner tool gate-select --worktree DIR --base COMMIT [--head COMMIT] [--tree COMMIT] [--all] [--checkout DIR] [--cache DIR] [--no-cache]"
    )]
    GateSelect {
        /// The tool's arguments, checked by the tool itself
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        operands: Vec<OsString>,
    },
    /// Print the gates a change selects through the merge base's own gate-select.sh, or every gate
    #[command(
        name = "gate-launch",
        disable_help_flag = true,
        override_usage = "mintswarm-runner tool gate-launch --worktree DIR --base COMMIT [--head COMMIT] [--tree COMMIT] [--all] [--checkout DIR] [--cache DIR] [--no-cache]"
    )]
    GateLaunch {
        /// The tool's arguments, checked by the tool itself
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        operands: Vec<OsString>,
    },
    /// Propose changes to the project's glossary as a labelled PR (propose), or list a stage
    /// artefact's glossary changes against the glossary at a base commit as JSON (changes)
    #[command(
        name = "glossary",
        disable_help_flag = true,
        override_usage = "mintswarm-runner tool glossary --worktree DIR propose (--changes FILE | --changes-from ARTEFACT.md) --base COMMIT --into BRANCH --branch mintswarm-glossary/NAME --repo OWNER/NAME --source URL [--title TITLE]\n       \
                          mintswarm-runner tool glossary --worktree DIR changes --changes-from ARTEFACT.md --base COMMIT"
    )]
    Glossary {
        /// The tool's arguments, checked by the tool itself
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        operands: Vec<OsString>,
    },
    /// Check the gate paths rule and exit 1 on any finding: loads a gate's paths do not cover,
    /// unknown package names and crate reads that leave their crate, from the project config of
    /// the setup file `--setup` with its in-tree location at `--location`, both read from the
    /// working tree, the scripts in the tree at HEAD and the workspace members. A command word
    /// naming the repository root, such as `.`, is not a load: only `**` could cover it, which
    /// would select the gate on every change
    #[command(
        name = "gate-paths",
        disable_help_flag = true,
        override_usage = "mintswarm-runner tool gate-paths --worktree DIR --setup FILE --location DIR"
    )]
    GatePaths {
        /// `--setup FILE --location DIR`, checked by the tool itself
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        operands: Vec<OsString>,
    },
    /// Run the job's gates round in the worktree root, with the gate result cache in --cache DIR, or
    /// read its verdict or failures
    #[command(
        name = "run-gates",
        disable_help_flag = true,
        override_usage = "mintswarm-runner tool run-gates --worktree DIR [--cache DIR | --verdict | --failures]"
    )]
    RunGates {
        /// `[--cache DIR | --verdict | --failures]`, checked by the tool itself
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        operands: Vec<OsString>,
    },
    /// Format the staged files with the repository's formatters, then commit them as the bot
    /// identity; with --hook, format them for the pre-commit hook: the port of `commit.py`
    #[command(
        name = "commit",
        disable_help_flag = true,
        override_usage = "mintswarm-runner tool commit --worktree DIR [-m MSG]... [--config PATH] [--work-branch BRANCH] [--hook] [-- PATHS...]"
    )]
    Commit {
        /// The tool's arguments, checked by the tool itself
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        operands: Vec<OsString>,
    },
    /// Convert the job's CTRF report into the configured report formats, check them, or delete an
    /// earlier round's reports. The config names the converters that run, so callers pass the
    /// work branch's config
    #[command(
        name = "report-gates",
        disable_help_flag = true,
        override_usage = "mintswarm-runner tool report-gates --worktree DIR --config PATH [--check] | --clean"
    )]
    ReportGates {
        /// `--config PATH [--check] | --clean`, checked by the tool itself
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        operands: Vec<OsString>,
    },
    /// Keep a gates or review round's documents under its round number: the port of
    /// `landing/keep-round.py`
    #[command(
        name = "keep-round",
        disable_help_flag = true,
        override_usage = "mintswarm-runner tool keep-round --worktree DIR gates N --head SHA --rounds DIR; \
                          mintswarm-runner tool keep-round --worktree DIR review N --head SHA --rounds DIR \
                          [--no-address]"
    )]
    KeepRound {
        /// The arguments of `keep-round.py`, checked by the tool itself
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        operands: Vec<OsString>,
    },
    /// Hand upstream stages' saved documents to a new job from their result records
    #[command(
        name = "job-inputs",
        disable_help_flag = true,
        override_usage = "mintswarm-runner tool job-inputs --worktree DIR RECORD..."
    )]
    JobInputs {
        /// The result records, checked by the tool itself
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        operands: Vec<OsString>,
    },
    /// List the packages a change adds or upgrades, for the review stage's dependency verdict:
    /// the port of `dependencies/new-packages.py`
    #[command(
        name = "new-packages",
        disable_help_flag = true,
        override_usage = "mintswarm-runner tool new-packages --worktree DIR --base REF --head REV --out DIR"
    )]
    NewPackages {
        /// The arguments of `new-packages.py`, checked by the tool itself
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        operands: Vec<OsString>,
    },
    /// Fetch the registry metadata and the build or install code of the packages new-packages
    /// listed, for the review stage's dependency verdict: the port of `dependencies/prefetch.py`
    #[command(
        name = "prefetch",
        disable_help_flag = true,
        override_usage = "mintswarm-runner tool prefetch --dir DIR"
    )]
    Prefetch {
        /// The arguments of `prefetch.py`, checked by the tool itself
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        operands: Vec<OsString>,
    },
    /// Screen the packages a plan declares, from the registries, for the plan approval (plan),
    /// or the packages prefetch fetched, from their registry metadata, for the review stage's
    /// dependency verdict (review), each with the OSV advisories and the typosquat rule: the port
    /// of `dependencies/screen.py`; or print the packages of a plan-mode screen record as the
    /// plan floor reads it (packages)
    #[command(
        name = "screen",
        disable_help_flag = true,
        override_usage = "mintswarm-runner tool screen plan --plan PATH --root DIR --out FILE\n       \
                          mintswarm-runner tool screen review --dir DIR\n       \
                          mintswarm-runner tool screen packages --record FILE"
    )]
    Screen {
        /// The arguments of `screen.py`, checked by the tool itself
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        operands: Vec<OsString>,
    },
    /// Save a pull request's GitHub pages (fetch), or build its landing facts from those saved
    /// pages and kept rounds (assemble): the port of `landing/collect-facts.py`
    #[command(
        name = "landing-facts",
        disable_help_flag = true,
        override_usage = "mintswarm-runner tool landing-facts --worktree DIR fetch --repo OWNER/NAME --pr N \
                          --issue N --head SHA [--out DIR]\n       \
                          mintswarm-runner tool landing-facts --worktree DIR assemble --responses DIR --pr N \
                          --issue N --head REF --base REF --approver LOGIN --approved-at TIME \
                          [--approval-url URL] [--approval-id ID] [--decision PATH] \
                          [--kickoff-floor PATH] [--assessment PATH] --rounds DIR"
    )]
    LandingFacts {
        /// `fetch` or `assemble` and its arguments, checked by the tool itself
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        operands: Vec<OsString>,
    },
    /// Check a finished change against its approved plan: the port of `landing/floor.py`
    #[command(
        name = "landing-floor",
        disable_help_flag = true,
        override_usage = "mintswarm-runner tool landing-floor --worktree DIR --plan PATH --components NAMES --base REF --head REF --facts PATH"
    )]
    LandingFloor {
        /// The arguments of `floor.py`, checked by the tool itself
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        operands: Vec<OsString>,
    },
    /// Decide whether a finished change needs a human, from the landing floor and the landing
    /// stage: the port of `landing/decision.py`
    #[command(
        name = "landing-decision",
        disable_help_flag = true,
        override_usage = "mintswarm-runner tool landing-decision --worktree DIR --pr N --components NAMES --plan PATH --base REF --head REF --facts PATH [--landing PATH [--landing-model MODEL]]"
    )]
    LandingDecision {
        /// The arguments of `decision.py`, checked by the tool itself
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        operands: Vec<OsString>,
    },
    /// Publish a saved output under its rendered name, check it reads back with the bound
    /// sha256 and print its binding line; or update the pipeline state
    #[command(
        name = "artefact",
        disable_help_flag = true,
        override_usage = "mintswarm-runner tool artefact publish --repo OWNER/NAME --issue N (--result PATH | --kind KIND --file PATH)\n       mintswarm-runner tool artefact state --repo OWNER/NAME --issue N --file PATH"
    )]
    Artefact {
        /// The tool's arguments, checked by the tool itself
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        operands: Vec<OsString>,
    },
    /// Print the keeper's approval or rejection record of a package, as the plane posts it,
    /// after checking each listed artefact for an approval, or a judged-80 record from its data,
    /// with the edited message templates of --definitions
    #[command(
        name = "approval-record",
        disable_help_flag = true,
        override_usage = "mintswarm-runner tool approval-record --repo OWNER/NAME --issue N --package PATH --package-url URL --ruling approved|changes_requested|rejected --approver LOGIN --time TIME [--answer ID] [--command PATH | --note TEXT] [--definitions DIR]\n       mintswarm-runner tool approval-record --policy judged-80 --data PATH [--definitions DIR]"
    )]
    ApprovalRecord {
        /// The tool's arguments, checked by the tool itself
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        operands: Vec<OsString>,
    },
    /// Print the name an artefact of a kind carries on an issue at a round
    #[command(
        name = "artefact-name",
        disable_help_flag = true,
        override_usage = "mintswarm-runner tool artefact-name --kind KIND --issue N --round R"
    )]
    ArtefactName {
        /// The tool's arguments, checked by the tool itself
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        operands: Vec<OsString>,
    },
    /// Open a labelled draft PR from a branch, or label the branch's open one, and print its
    /// number
    #[command(
        name = "pr",
        disable_help_flag = true,
        override_usage = "mintswarm-runner tool pr --worktree DIR open --repo OWNER/NAME --head BRANCH --base BRANCH --title TITLE --body-file PATH --issue N --config-commit COMMIT [--labels NAMES]"
    )]
    Pr {
        /// The tool's arguments, checked by the tool itself
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        operands: Vec<OsString>,
    },
    /// Push a job branch to GitHub as the bee, with MSW_TOKEN, refusing what push.sh refuses
    #[command(
        name = "push",
        disable_help_flag = true,
        override_usage = "mintswarm-runner tool push --worktree DIR BRANCH --repo OWNER/NAME --work-branch BRANCH [--force-with-lease=SHA] [--workflows-write]"
    )]
    Push {
        /// The tool's arguments, checked by the tool itself
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        operands: Vec<OsString>,
    },
    /// Write one tracker role of an issue, state or short-title, in field or labels mode as the
    /// config at the base says
    #[command(
        name = "field",
        disable_help_flag = true,
        override_usage = "mintswarm-runner tool field --worktree DIR <name> set <value> --issue N --base COMMIT --repo OWNER/NAME"
    )]
    Field {
        /// The tool's arguments, checked by the tool itself
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        operands: Vec<OsString>,
    },
    /// File one issue as the bee, once for an idempotency key: prints `N URL`, exits 0 when it
    /// filed the issue and 3 when one of the bee's issues already carried the key
    #[command(
        name = "issue",
        disable_help_flag = true,
        override_usage = "mintswarm-runner tool issue --worktree DIR file --title TEXT --body-file FILE --key KEY --base COMMIT --repo OWNER/NAME [--kind design|plan|implementation|goal|idea] [--labels A,B] [--components X,Y] [--milestone N] [--fields FILE] [--closed completed|not_planned|duplicate] [--duplicate-of N] [--since YYYY-MM-DDTHH:MM:SSZ]"
    )]
    Issue {
        /// The tool's arguments, checked by the tool itself
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        operands: Vec<OsString>,
    },
    /// File, cite, reword, revoke and list Decision issues on the project's decision tracker as
    /// the bee: file prints `N URL` and exits 0 when it filed and 3 when the decision's key was
    /// found; cite and reword exit 3 when there is nothing to write
    #[command(
        name = "decision",
        disable_help_flag = true,
        override_usage = "mintswarm-runner tool decision --worktree DIR <file|cite|reword|revoke|list> … --base COMMIT"
    )]
    Decision {
        /// The tool's arguments, checked by the tool itself
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        operands: Vec<OsString>,
    },
    /// Say whether an issue is eligible for work and write the text judged: it carries a trusted
    /// label that a trusted actor set, by the config at the base, and only trusted actors edited
    /// its title and body since; with --parent-text, judge and write its parent's text too. Exits
    /// 1 with refused: issue-not-eligible or refused: issue-text-not-accepted, writing nothing
    #[command(
        name = "intake-trust",
        disable_help_flag = true,
        override_usage = "mintswarm-runner tool intake-trust --worktree DIR --issue N --base COMMIT --repo OWNER/NAME --issue-text FILE [--parent-text FILE]"
    )]
    IntakeTrust {
        /// The tool's arguments, checked by the tool itself
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        operands: Vec<OsString>,
    },
    /// A job's first push: commit the staged work as the bot, write the review inputs, run the
    /// local gates with --local-gates, push, open the draft PR, publish the handoff, update the
    /// Pipeline state and set the state to in review, resuming after the last completed step
    #[command(
        name = "ship",
        disable_help_flag = true,
        override_usage = "mintswarm-runner tool ship --worktree DIR --repo OWNER/NAME --issue N --branch mintswarm/NAME --work-branch BRANCH --title TITLE --body-file PATH --handoff PATH [--round N] [--refs] [--local-gates --rounds DIR] [--workflows-write]"
    )]
    Ship {
        /// The tool's arguments, checked by the tool itself
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        operands: Vec<OsString>,
    },
    /// Save the GitHub responses on an issue's ancestors (fetch), or write the decisions they
    /// record to .mintswarm/job/inputs/ancestors.md (assemble): the port of
    /// `github/ancestor-decisions.py`
    #[command(
        name = "ancestor-decisions",
        disable_help_flag = true,
        override_usage = "mintswarm-runner tool ancestor-decisions --worktree DIR fetch --repo OWNER/NAME --issue N [--out DIR]\n       mintswarm-runner tool ancestor-decisions --worktree DIR assemble --responses DIR --issue N --base COMMIT"
    )]
    AncestorDecisions {
        /// The tool's arguments, checked by the tool itself
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        operands: Vec<OsString>,
    },
    /// Fill the work directory's tracker corpus from the project's GitHub tracker with
    /// MSW_TOKEN, in one incremental or full pass (sync), or write an issue's tracker seed from it
    /// into the inputs of the job --worktree names (seed)
    #[command(
        name = "corpus",
        disable_help_flag = true,
        override_usage = "mintswarm-runner [--work-dir DIR] tool corpus sync --project-setup FILE [--rebuild] [--full]\n       mintswarm-runner [--work-dir DIR] tool corpus --worktree DIR seed --issue N --stage S --round R"
    )]
    Corpus {
        /// `sync ...` or `seed ...`, checked by the tool itself
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        operands: Vec<OsString>,
    },
    /// One address round: commit the staged work as the bot, write the next review's inputs, run
    /// the local gates with --local-gates, push (with a lease only after a rebase round), resolve
    /// the review threads of the findings it fixed, publish the address document and set the
    /// state to in review, resuming after the last completed step
    #[command(
        name = "address",
        disable_help_flag = true,
        override_usage = "mintswarm-runner tool address --worktree DIR N --repo OWNER/NAME --issue N --branch mintswarm/NAME --work-branch BRANCH --title TITLE --address PATH [--local-gates --rounds DIR] [--force-with-lease=SHA] [--workflows-write]"
    )]
    Address {
        /// The tool's arguments, checked by the tool itself
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        operands: Vec<OsString>,
    },
    /// Write the Claude agents from the stages in the worktree, or with --check report their
    /// drift: the port of `render-agents.py`
    #[command(
        name = "render-agents",
        disable_help_flag = true,
        override_usage = "mintswarm-runner tool render-agents --worktree DIR [--check]"
    )]
    RenderAgents {
        /// `[--check]`, checked by the tool itself
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        operands: Vec<OsString>,
    },
    /// Bind a stage of a job on the runner daemon and write its per-job agent in the main
    /// checkout, or with --remove end the job and delete its agents
    #[command(
        name = "job-agent",
        disable_help_flag = true,
        override_usage = "mintswarm-runner tool job-agent --worktree DIR --job JOB (--stage STAGE | --remove)"
    )]
    JobAgent {
        /// `--job JOB (--stage STAGE | --remove)`, checked by the tool itself
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        operands: Vec<OsString>,
    },
    /// Report which pipeline features the repository is missing at a ref: the port of
    /// `readiness/check.py`
    #[command(
        name = "readiness",
        disable_help_flag = true,
        override_usage = "mintswarm-runner tool readiness --worktree DIR --ref REF [--json PATH] [--run-gates]"
    )]
    Readiness {
        /// `--ref REF [--json PATH] [--run-gates]`, checked by the tool itself
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        operands: Vec<OsString>,
    },
    /// Read the size an analysis or a plan states, and print a plan's size raised to the lines
    /// floor: the port of `plan-approval/size.py`
    #[command(
        name = "size",
        disable_help_flag = true,
        override_usage = "mintswarm-runner tool size analysis PATH | mintswarm-runner tool size plan PATH"
    )]
    Size {
        /// `analysis PATH | plan PATH`, checked by the tool itself
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        operands: Vec<OsString>,
    },
    /// Print a stage artefact's frontmatter as JSON (show), or render one of its data keys as
    /// markdown (render)
    #[command(
        name = "frontmatter",
        disable_help_flag = true,
        override_usage = "mintswarm-runner tool frontmatter show PATH | mintswarm-runner tool frontmatter render PATH --key KEY"
    )]
    Frontmatter {
        /// `show PATH | render PATH --key KEY`, checked by the tool itself
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        operands: Vec<OsString>,
    },
    /// Check a stage artefact's related list: each duplicate or contradicts row needs a
    /// must_decide question naming its item; or write an approved artefact's relations as
    /// tracker links
    #[command(
        name = "related",
        disable_help_flag = true,
        override_usage = "mintswarm-runner tool related check --artefact PATH | mintswarm-runner tool related --worktree DIR write --artefact PATH --repo OWNER/NAME --issue N --project-setup FILE --config-commit COMMIT"
    )]
    Related {
        /// `check --artefact PATH | write --artefact PATH --repo OWNER/NAME --issue N
        /// --project-setup FILE --config-commit COMMIT`, checked by the tool itself
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        operands: Vec<OsString>,
    },
    /// Check the guideline packs against their README, or render one: the port of
    /// `packs/pack.py`
    #[command(
        name = "guideline-pack",
        disable_help_flag = true,
        override_usage = "mintswarm-runner tool guideline-pack --worktree DIR check [--root DIR] [--base REF] | mintswarm-runner tool guideline-pack --worktree DIR render PACK [--root DIR] [name=value ...]"
    )]
    GuidelinePack {
        /// `check ...` or `render ...`, checked by the tool itself
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        operands: Vec<OsString>,
    },
    /// Append one fact, as JSON from --json or stdin, to the fact journal and print its id
    /// (append, with --repo --issue --base filling its item from the issue), write a stage run's
    /// spans from its transcript (end), write reconstructed stage runs for the transcripts of runs
    /// with no end (sweep, which reads MSW_TOKEN too), write reconstructed stage runs and
    /// judges' scores from backed-up transcripts, job records and kept rounds (backfill, which
    /// reads MSW_TOKEN too), record a decision's request and wait (request), the decision taken
    /// and its human wait span (decision), or an item's root span (root)
    #[command(
        name = "fact",
        disable_help_flag = true,
        override_usage = "mintswarm-runner tool fact append [--json TEXT]\n       \
                          mintswarm-runner tool fact --worktree DIR append --repo OWNER/NAME --issue N --base COMMIT [--json TEXT]\n       \
                          mintswarm-runner tool fact --worktree DIR end --run ID --outcome PATH\n       \
                          mintswarm-runner tool fact --worktree DIR sweep --repo OWNER/NAME --base COMMIT [--since DATE]\n       \
                          mintswarm-runner tool fact --worktree DIR backfill --repo OWNER/NAME --base COMMIT --since DATE --transcripts DIR [--transcripts DIR ...] [--jobs DIR ...] [--rounds DIR ...]\n       \
                          mintswarm-runner tool fact request --repo OWNER/NAME --issue N --kind K --stage S [--stage S ...] [--url U] [--time RFC3339] [--where github|session]\n       \
                          mintswarm-runner tool fact decision --repo OWNER/NAME --issue N --kind K --stage S [--stage S ...] [--url U] [--request-url R] --time RFC3339 --actor-kind A --actor LOGIN --verdict V [--where github|session]\n       \
                          mintswarm-runner tool fact --worktree DIR root --repo OWNER/NAME --issue N --base COMMIT --outcome merged|decomposed|closed --end RFC3339 [--landed-by PR] [--require-kind KIND]"
    )]
    Fact {
        /// `append ...`, `end ...`, `sweep ...`, `backfill ...`, `request ...`, `decision ...` or
        /// `root ...`, checked by the tool itself
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        operands: Vec<OsString>,
    },
    /// Print a window's metrics report from the fact journal, in Markdown, JSON Lines or CSV
    #[command(
        name = "metrics",
        disable_help_flag = true,
        override_usage = "mintswarm-runner tool metrics report --window FROM..TO --by item|stage|week --format md|jsonl|csv [--journal DIR]"
    )]
    Metrics {
        /// `report --window FROM..TO --by item|stage|week --format md|jsonl|csv [--journal DIR]`,
        /// checked by the tool itself
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        operands: Vec<OsString>,
    },
    /// Run a live check on the files given as its arguments
    #[command(
        name = "check",
        disable_help_flag = true,
        override_usage = "mintswarm-runner tool check config --config FILE --setup FILE; \
                          mintswarm-runner tool check experimental --worktree DIR --config FILE \
                          [--markdown PATH...]; \
                          mintswarm-runner tool check otlp-boundary --manifests PATH... \
                          --sources PATH... [--except PATH...]; \
                          mintswarm-runner tool check pipelines --definitions DIR --packs DIR... \
                          --config FILE [--settings DIR]; \
                          mintswarm-runner tool check sync --stages FILE --stage-dir DIR \
                          --fragment-dir DIR --agents DIR --runner-sources DIR --cargo-toml FILE \
                          --toolchain FILE --dockerignore FILE"
    )]
    Check {
        /// The check's name and its arguments, checked by the tool itself
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        operands: Vec<OsString>,
    },
    /// Render a template of a definitions directory and pack directories over example data and
    /// print the text, or with `--each` the `texts` kind as JSON, an authoring aid
    #[command(
        name = "template",
        disable_help_flag = true,
        override_usage = "mintswarm-runner tool template render --definitions DIR [--packs DIR]... \
                          --template REF --with NAME=FILE... [--path NAME=PATH]... [--each PATH] \
                          [--strict]"
    )]
    Template {
        /// `render ...`, checked by the tool itself
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        operands: Vec<OsString>,
    },
    /// Print the paths a glob matches case-insensitively (protected), or the config and the words
    /// the gate commands may name (gate-words), as the plan floor reads them, as one JSON array
    #[command(
        name = "verdict-subjects",
        disable_help_flag = true,
        override_usage = "mintswarm-runner tool verdict-subjects protected --globs FILE --paths FILE\n       \
                          mintswarm-runner tool verdict-subjects gate-words --gates FILE"
    )]
    VerdictSubjects {
        /// The tool's arguments, checked by the tool itself
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        operands: Vec<OsString>,
    },
    /// Print the bee's login, the keeper's login and the bee cut-over, one per line
    #[command(
        name = "identities",
        disable_help_flag = true,
        override_usage = "mintswarm-runner tool identities"
    )]
    Identities {
        /// No operands; any is refused by the tool itself
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        operands: Vec<OsString>,
    },
    /// Print every stage's wall-clock limit and the default, in whole seconds, as one JSON object
    #[command(
        name = "wall-clock",
        disable_help_flag = true,
        override_usage = "mintswarm-runner tool wall-clock"
    )]
    WallClock {
        /// No operands; any is refused by the tool itself
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, num_args = 0..)]
        operands: Vec<OsString>,
    },
}

/// The arguments after `tool <name>` in `args`, the binary's arguments after its own name,
/// exactly as given: clap drops a `--` separator, and the tools check their arguments
/// themselves. The global `--work-dir X` or `--work-dir=X` before `tool` is skipped, so a work
/// directory named `tool` is not taken for the subcommand.
fn tool_operands_of(args: impl IntoIterator<Item = OsString>) -> Vec<OsString> {
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        if arg == "--work-dir" {
            args.next();
        } else if arg == "tool" {
            args.next();
            return args.collect();
        }
    }
    Vec::new()
}

/// The arguments after `tool <name>`, exactly as given.
fn tool_operands() -> Vec<OsString> {
    tool_operands_of(std::env::args_os().skip(1))
}

/// The current directory; an unreadable one is then not in a repository.
fn cwd() -> PathBuf {
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

/// A refusal of a tool's `--worktree`: one `mintswarm-runner: tool <name>: ` line, exit 2.
fn refuse(name: &str, message: &str) -> ExitCode {
    eprintln!("mintswarm-runner: tool {name}: {message}");
    ExitCode::from(2)
}

/// The tool's operands after its leading `--worktree`, and the worktree it names, if any; a
/// malformed `--worktree` is refused.
fn split_worktree(name: &str) -> Result<(Vec<OsString>, Option<PathBuf>), ExitCode> {
    match worktree::split(&tool_operands(), &cwd()) {
        Ok((worktree, operands)) => Ok((operands, worktree)),
        Err(err) => Err(refuse(name, &err.to_string())),
    }
}

/// A worker tool's operands and the job's worktree, which it requires.
fn worker(name: &str) -> Result<(Vec<OsString>, PathBuf), ExitCode> {
    match split_worktree(name)? {
        (operands, Some(worktree)) => Ok((operands, worktree)),
        (_, None) => Err(refuse(
            name,
            "needs --worktree DIR, the job's checkout, as its first argument",
        )),
    }
}

/// A path-only tool's operands and the current directory, which its paths resolve against; it
/// opens no checkout, so a `--worktree` is refused.
fn path_only(name: &str) -> Result<(Vec<OsString>, PathBuf), ExitCode> {
    match split_worktree(name)? {
        (operands, None) => Ok((operands, cwd())),
        (_, Some(_)) => Err(refuse(
            name,
            "opens no checkout and takes no --worktree; its paths resolve against the current directory",
        )),
    }
}

/// The value of `result`, or the exit code it gives.
macro_rules! or_exit {
    ($result:expr) => {
        match $result {
            Ok(value) => value,
            Err(code) => return code,
        }
    };
}

/// `error` and its sources, each after a `: `.
fn chain(error: &dyn std::error::Error) -> String {
    let mut text = error.to_string();
    let mut source = error.source();
    while let Some(cause) = source {
        text.push_str(&format!(": {cause}"));
        source = cause.source();
    }
    text
}

/// The work directory, the runner directory of every command: `--work-dir`, resolved against the
/// current directory, or the current directory itself.
fn work_dir(given: Option<&Path>) -> Result<PathBuf, Unusable> {
    let cwd = std::env::current_dir()
        .map_err(|err| Unusable::new(format!("cannot read the current directory: {err}")))?;
    Ok(match given {
        Some(dir) => cwd.join(dir).components().collect(),
        None => cwd,
    })
}

/// `mintswarm-runner join`: without a connection string, claim the directory; with one, join the
/// plane it names on a current-thread tokio runtime ([`join::join`]). It never prints the token.
fn join(dir: &Path, connection_string: Option<&str>) -> Result<Verdict, Unusable> {
    let Some(text) = connection_string else {
        runner_dir::claim(dir).map_err(|err| Unusable::new(chain(&err)))?;
        println!("joined {}", dir.display());
        return Ok(Verdict::Clean);
    };
    let connection =
        join::ConnectionString::decode(text).map_err(|err| Unusable::new(chain(&err)))?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|err| Unusable::new(format!("cannot start the tokio runtime: {err}")))?;
    let runner_id = runtime
        .block_on(join::join(dir, &connection))
        .map_err(|err| Unusable::new(chain(&err)))?;
    println!("joined {} as {runner_id}", dir.display());
    Ok(Verdict::Clean)
}

/// `mintswarm-runner run`: hold the runner directory, keep a session with the plane, poll the
/// harness accounts' usage limits and serve the job tools socket, on a current-thread tokio
/// runtime, until SIGINT or SIGTERM.
///
/// On either signal it stops the job tools server and the usage polls together, at most
/// [`daemon::SHUTDOWN_GRACE`], and removes the server's socket, then shuts the runtime down, giving
/// handlers and blocking work [`daemon::SHUTDOWN_GRACE`] to end, drops the daemon, which releases
/// the runner directory's lock, and exits cleanly.
fn run(dir: &Path) -> Result<Verdict, Unusable> {
    use tokio::signal::unix::{SignalKind, signal};

    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|err| Unusable::new(format!("cannot start the tokio runtime: {err}")))?;
    let daemon = runtime.block_on(async {
        let listen = |kind| {
            signal(kind).map_err(|err| Unusable::new(format!("cannot listen for signals: {err}")))
        };
        let mut interrupt = listen(SignalKind::interrupt())?;
        let mut terminate = listen(SignalKind::terminate())?;
        let mut daemon =
            daemon::start(dir, io::stderr()).map_err(|err| Unusable::new(chain(&err)))?;
        // The job loop attaches here.
        tokio::select! {
            _ = interrupt.recv() => {}
            _ = terminate.recv() => {}
        }
        daemon.shutdown().await;
        Ok::<_, Unusable>(daemon)
    })?;
    runtime.shutdown_timeout(daemon::SHUTDOWN_GRACE);
    drop(daemon);
    Ok(Verdict::Clean)
}

/// `mintswarm-runner add-service`.
fn add_service(dir: &Path) -> Result<Verdict, Unusable> {
    let binary = std::env::current_exe()
        .and_then(std::path::absolute)
        .map_err(|err| Unusable::new(format!("cannot find this binary: {err}")))?;
    let (path, instructions) = runner_dir::add_service(dir, &binary, ServiceKind::host())
        .map_err(|err| Unusable::new(chain(&err)))?;
    println!("wrote {}\n\n{instructions}", path.display());
    Ok(Verdict::Clean)
}

/// `mintswarm-runner probe`: run the built-in and machine probes of the runner directory on a
/// current-thread tokio runtime, with this process's environment, and print one line per result
/// in id order: its id, its source, then its version and facts, `known` when it has neither, or
/// `unknown`.
///
/// It then records them in the store and prints `changed` or `unchanged`. While another runner,
/// such as the daemon, holds the directory's lock, it prints that they were not stored instead.
/// What the probes found never makes it fail.
fn probe_command(dir: &Path) -> Result<Verdict, Unusable> {
    let config = runner_dir::read_config(dir).map_err(|err| Unusable::new(chain(&err)))?;
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|err| Unusable::new(format!("cannot start the tokio runtime: {err}")))?;
    let capabilities = runtime.block_on(async {
        let merged = probe::local(dir, &mut io::stderr());
        let setup = Setup::new(std::env::vars_os().collect());
        probe::probe(&merged, config.harnesses(), &setup, &mut io::stderr()).await
    });
    for result in &capabilities.results {
        println!("{}", probe_line(result));
    }
    let recorded = Store::open(dir, SystemClock, OutboxMode::Suppressed)
        .and_then(|mut store| store.record_probes(&capabilities.results));
    match recorded {
        Ok(true) => println!("changed"),
        Ok(false) => println!("unchanged"),
        Err(StoreError::Locked { .. }) => println!(
            "not stored: another runner holds the runner directory; its own probes store theirs"
        ),
        Err(err) => return Err(Unusable::new(chain(&err))),
    }
    Ok(Verdict::Clean)
}

/// One result as `probe` prints it.
fn probe_line(result: &mintswarm_proto::runner::v1::ProbeResult) -> String {
    use mintswarm_proto::runner::v1::probe_result::{self, fact};

    let mut line = format!("{} {}", result.id, result.source);
    let Some(probe_result::Result::Known(known)) = &result.result else {
        line.push_str(" unknown");
        return line;
    };
    let facts: Vec<(&String, &fact::Value)> = known
        .facts
        .iter()
        .filter_map(|(name, fact)| Some((name, fact.value.as_ref()?)))
        .collect();
    if known.version.is_none() && facts.is_empty() {
        line.push_str(" known");
    }
    if let Some(version) = &known.version {
        line.push_str(&format!(" {version}"));
    }
    for (name, value) in facts {
        let value = match value {
            fact::Value::Flag(flag) => flag.to_string(),
            fact::Value::Integer(integer) => integer.to_string(),
            fact::Value::Text(text) => text.clone(),
        };
        line.push_str(&format!(" {name}={value}"));
    }
    line
}

/// Print an unusable outcome's message to standard error.
fn report(outcome: Outcome) -> Outcome {
    if let Err(err) = &outcome {
        eprintln!("mintswarm-runner: {err}");
    }
    outcome
}

fn main() -> ExitCode {
    process_log::install();
    let cli = Cli::parse();
    let work_dir = match work_dir(cli.work_dir.as_deref()) {
        Ok(dir) => dir,
        Err(err) => return ExitCode::from(exit::code(&report(Err(err)))),
    };
    let outcome = match cli.command {
        Command::Join { connection_string } => {
            report(join(&work_dir, connection_string.as_deref()))
        }
        Command::Run => report(run(&work_dir)),
        Command::AddService => report(add_service(&work_dir)),
        Command::Probe => report(probe_command(&work_dir)),
        Command::Tool(Tool::SaveOutput { .. }) => {
            // clap drops a `--` separator, which save-output.py rejects; the tool checks the
            // arguments after `tool save-output` exactly as given
            let (operands, _) = or_exit!(path_only("save-output"));
            save_output::run(&operands, &mut io::stdout().lock(), &mut io::stderr())
        }
        Command::Tool(Tool::MswVcs { .. }) => {
            // as for save-output: the arguments after `tool msw-vcs`, exactly as given
            let (argv, worktree) = or_exit!(worker("msw-vcs"));
            let code = msw_vcs::run(
                &argv,
                &worktree,
                &mut io::stdout().lock(),
                &mut io::stderr(),
            );
            return ExitCode::from(code);
        }
        Command::Tool(Tool::Tracker { .. }) => {
            // as for msw-vcs: the arguments after `tool tracker`, exactly as given; --worktree
            // names the job whose served-results log records the call, and is optional
            let (argv, worktree) = or_exit!(split_worktree("tracker"));
            let code = msw_tracker::run(
                &argv,
                &msw_tracker::Context {
                    work_dir,
                    worktree,
                    embedder: &|dir| {
                        model_dir::open(dir)
                            .map(|embedder| Box::new(embedder) as Box<dyn Embedder>)
                            .map_err(|err| chain(&err))
                    },
                    clock: SystemTime::now,
                },
                &mut io::stdout().lock(),
                &mut io::stderr(),
            );
            return ExitCode::from(code);
        }
        Command::Tool(Tool::PlanFloor { .. }) => {
            let (argv, worktree) = or_exit!(worker("plan-floor"));
            plan_floor::run(
                &argv,
                &worktree,
                &mut io::stdout().lock(),
                &mut io::stderr(),
            )
        }
        Command::Tool(Tool::DecompositionFloor { .. }) => {
            let (argv, worktree) = or_exit!(worker("decomposition-floor"));
            decomposition_floor::run(
                &argv,
                &worktree,
                &mut io::stdout().lock(),
                &mut io::stderr(),
            )
        }
        Command::Tool(Tool::PlanDecision { .. }) => {
            let (argv, worktree) = or_exit!(worker("plan-decision"));
            plan_decision::run(
                &argv,
                &worktree,
                &mut io::stdout().lock(),
                &mut io::stderr(),
            )
        }
        Command::Tool(Tool::PrLabels { .. }) => {
            let (argv, worktree) = or_exit!(worker("pr-labels"));
            pr_labels::run(
                &argv,
                &worktree,
                &mut io::stdout().lock(),
                &mut io::stderr(),
            )
        }
        Command::Tool(Tool::Cla { .. }) => {
            let (argv, worktree) = or_exit!(worker("cla"));
            cla::run(
                &argv,
                &worktree,
                &mut io::stdout().lock(),
                &mut io::stderr(),
            )
        }
        Command::Tool(Tool::GateSelect { .. }) => {
            let (argv, worktree) = or_exit!(worker("gate-select"));
            gate_select::run(
                &argv,
                &worktree,
                &mut io::stdout().lock(),
                &mut io::stderr(),
            )
        }
        Command::Tool(Tool::GateLaunch { .. }) => {
            // the helper's exit code passes through, so the tool returns its own
            let (argv, worktree) = or_exit!(worker("gate-launch"));
            let code = gate_launch::run(
                &argv,
                &worktree,
                &mut io::stdout().lock(),
                &mut io::stderr(),
            );
            return ExitCode::from(code);
        }
        Command::Tool(Tool::Glossary { .. }) => {
            let (argv, worktree) = or_exit!(worker("glossary"));
            glossary::run(
                &argv,
                &worktree,
                &mut io::stdout().lock(),
                &mut io::stderr(),
            )
        }
        Command::Tool(Tool::GatePaths { .. }) => {
            let (argv, worktree) = or_exit!(worker("gate-paths"));
            gate_paths::run(
                &argv,
                &worktree,
                &mut io::stdout().lock(),
                &mut io::stderr(),
            )
        }
        Command::Tool(Tool::RunGates { .. }) => {
            // the tool's own exit code: 0 passed, 1 failed, 2 could not run
            let (argv, worktree) = or_exit!(worker("run-gates"));
            let code = run_gates::run(
                &argv,
                &worktree,
                &work_dir,
                &|name| std::env::var_os(name),
                std::path::Path::new(SLOT_ROOT),
                Some(std::ffi::OsStr::new("cargo")),
                &mut io::stdout().lock(),
                &mut io::stderr(),
            );
            return ExitCode::from(u8::try_from(code).unwrap_or(2));
        }
        Command::Tool(Tool::Commit { .. }) => {
            // the tool's own exit code: 0 committed, 1 refused, 2 could not run
            let (argv, worktree) = or_exit!(worker("commit"));
            let code = commit::run(
                &argv,
                &worktree,
                &|name| std::env::var_os(name),
                &mut io::stderr(),
            );
            return ExitCode::from(u8::try_from(code).unwrap_or(2));
        }
        Command::Tool(Tool::ReportGates { .. }) => {
            // the tool's own exit code: 0 written, 1 a format failed, 2 could not run
            let (argv, worktree) = or_exit!(worker("report-gates"));
            let code = report_gates::run(
                &argv,
                &worktree,
                &|| Stdio::from(io::stderr()),
                &mut io::stdout().lock(),
                &mut io::stderr(),
            );
            return ExitCode::from(u8::try_from(code).unwrap_or(2));
        }
        Command::Tool(Tool::KeepRound { .. }) => {
            let (argv, worktree) = or_exit!(worker("keep-round"));
            keep_round::run(
                &argv,
                &worktree,
                &mut io::stdout().lock(),
                &mut io::stderr(),
            )
        }
        Command::Tool(Tool::JobInputs { .. }) => {
            let (argv, worktree) = or_exit!(worker("job-inputs"));
            job_inputs::run(
                &argv,
                &worktree,
                &mut io::stdout().lock(),
                &mut io::stderr(),
            )
        }
        Command::Tool(Tool::NewPackages { .. }) => {
            let (argv, worktree) = or_exit!(worker("new-packages"));
            new_packages::run(
                &argv,
                &worktree,
                &mut io::stdout().lock(),
                &mut io::stderr(),
            )
        }
        Command::Tool(Tool::Prefetch { .. }) => {
            let (argv, cwd) = or_exit!(path_only("prefetch"));
            prefetch::run(
                &argv,
                &cwd,
                &mut io::stdout().lock(),
                &mut io::stderr(),
                &*prefetch::live_transport(),
            )
        }
        Command::Tool(Tool::Screen { .. }) => {
            let (argv, cwd) = or_exit!(path_only("screen"));
            screen::run(
                &argv,
                &cwd,
                &mut io::stdout().lock(),
                &mut io::stderr(),
                &*screen::live_transport(&argv),
                popular_names::embedded(),
                screen::today(),
            )
        }
        Command::Tool(Tool::LandingFacts { .. }) => {
            let (argv, worktree) = or_exit!(worker("landing-facts"));
            landing_facts::run(
                &argv,
                &worktree,
                &|name| std::env::var_os(name),
                GITHUB_API,
                &mut io::stdout().lock(),
                &mut io::stderr(),
            )
        }
        Command::Tool(Tool::LandingFloor { .. }) => {
            let (argv, worktree) = or_exit!(worker("landing-floor"));
            landing_floor::run(
                &argv,
                &worktree,
                &mut io::stdout().lock(),
                &mut io::stderr(),
            )
        }
        Command::Tool(Tool::LandingDecision { .. }) => {
            let (argv, worktree) = or_exit!(worker("landing-decision"));
            landing_decision::run(
                &argv,
                &worktree,
                &mut io::stdout().lock(),
                &mut io::stderr(),
            )
        }
        Command::Tool(Tool::Artefact { .. }) => {
            let (argv, _) = or_exit!(path_only("artefact"));
            artefact::run(
                &argv,
                &|name| std::env::var_os(name),
                GITHUB_API,
                &mut io::stdout().lock(),
                &mut io::stderr(),
            )
        }
        Command::Tool(Tool::ApprovalRecord { .. }) => {
            let (argv, _) = or_exit!(path_only("approval-record"));
            approval_record::run(
                &argv,
                &|name| std::env::var_os(name),
                GITHUB_API,
                &mut io::stdout().lock(),
                &mut io::stderr(),
            )
        }
        Command::Tool(Tool::ArtefactName { .. }) => {
            let (argv, _) = or_exit!(path_only("artefact-name"));
            artefact_name::run(&argv, &mut io::stdout().lock(), &mut io::stderr())
        }
        Command::Tool(Tool::Pr { .. }) => {
            let (argv, worktree) = or_exit!(worker("pr"));
            pr::run(
                &argv,
                &worktree,
                &|name| std::env::var_os(name),
                GITHUB_API,
                &mut io::stdout().lock(),
                &mut io::stderr(),
            )
        }
        Command::Tool(Tool::Push { .. }) => {
            let (argv, worktree) = or_exit!(worker("push"));
            push::run(
                &argv,
                &worktree,
                &work_dir,
                &|name| std::env::var_os(name),
                &mut io::stdout().lock(),
                &mut io::stderr(),
            )
        }
        Command::Tool(Tool::Field { .. }) => {
            let (argv, worktree) = or_exit!(worker("field"));
            field::run(
                &argv,
                &worktree,
                &|name| std::env::var_os(name),
                GITHUB_API,
                &mut io::stdout().lock(),
                &mut io::stderr(),
            )
        }
        Command::Tool(Tool::Issue { .. }) => {
            // 0 filed, 3 found, 1 a failure once requests started, 2 unusable input
            let (argv, worktree) = or_exit!(worker("issue"));
            let code = issue::run(
                &argv,
                &worktree,
                &|name| std::env::var_os(name),
                GITHUB_API,
                &mut io::stdout().lock(),
                &mut io::stderr(),
            );
            return ExitCode::from(code);
        }
        Command::Tool(Tool::Decision { .. }) => {
            // 0 done, 3 found or nothing to write, 1 a failure once requests started, 2 unusable
            // input
            let (argv, worktree) = or_exit!(worker("decision"));
            let code = decision::run(
                &argv,
                &worktree,
                &|name| std::env::var_os(name),
                GITHUB_API,
                &mut io::stdout().lock(),
                &mut io::stderr(),
            );
            return ExitCode::from(code);
        }
        Command::Tool(Tool::IntakeTrust { .. }) => {
            let (argv, worktree) = or_exit!(worker("intake-trust"));
            intake_trust::run(
                &argv,
                &worktree,
                &|name| std::env::var_os(name),
                GITHUB_API,
                &mut io::stdout().lock(),
                &mut io::stderr(),
            )
        }
        Command::Tool(Tool::Ship { .. }) => {
            // 0 shipped, 1 the gates verdict failed, 2 any other step stopped the run
            let (argv, worktree) = or_exit!(worker("ship"));
            ship::run(
                &argv,
                &worktree,
                &work_dir,
                &|name| std::env::var_os(name),
                GITHUB_API,
                &mut io::stdout().lock(),
                &mut io::stderr(),
            )
        }
        Command::Tool(Tool::AncestorDecisions { .. }) => {
            let (argv, worktree) = or_exit!(worker("ancestor-decisions"));
            ancestor_decisions::run(
                &argv,
                &worktree,
                &|name| std::env::var_os(name),
                GITHUB_API,
                &mut io::stdout().lock(),
                &mut io::stderr(),
            )
        }
        Command::Tool(Tool::Corpus { .. }) => {
            // the tool's own exit code: seed's set-up and unknown-issue classes pass through
            // seed requires --worktree and sync refuses it, so the tool decides
            let (argv, worktree) = or_exit!(split_worktree("corpus"));
            let code = corpus::dispatch(
                &argv,
                &corpus::Context {
                    cwd: cwd(),
                    work_dir,
                    worktree,
                    env: &|name| std::env::var_os(name),
                    api_base: GITHUB_API,
                    embedder: &|dir| {
                        model_dir::open(dir)
                            .map(|embedder| Box::new(embedder) as Box<dyn Embedder>)
                            .map_err(|err| chain(&err))
                    },
                    // a clock before the epoch reads as 0, which only makes the pass a full one
                    now: SystemTime::now()
                        .duration_since(UNIX_EPOCH)
                        .map_or(0, |since| since.as_secs()),
                },
                &mut io::stdout().lock(),
                &mut io::stderr(),
            );
            return ExitCode::from(code);
        }
        Command::Tool(Tool::RenderAgents { .. }) => {
            let (argv, worktree) = or_exit!(worker("render-agents"));
            render_agents::run(
                &argv,
                &worktree,
                &mut io::stdout().lock(),
                &mut io::stderr(),
            )
        }
        Command::Tool(Tool::JobAgent { .. }) => {
            let (argv, worktree) = or_exit!(worker("job-agent"));
            job_agent::run(
                &argv,
                &worktree,
                &work_dir,
                &mut io::stdout().lock(),
                &mut io::stderr(),
            )
        }
        Command::Tool(Tool::Readiness { .. }) => {
            let (argv, worktree) = or_exit!(worker("readiness"));
            readiness::run(
                &argv,
                &worktree,
                &mut io::stdout().lock(),
                &mut io::stderr(),
            )
        }
        Command::Tool(Tool::Size { .. }) => {
            let (argv, cwd) = or_exit!(path_only("size"));
            size::run(&argv, &cwd, &mut io::stdout().lock(), &mut io::stderr())
        }
        Command::Tool(Tool::Frontmatter { .. }) => {
            let (argv, cwd) = or_exit!(path_only("frontmatter"));
            frontmatter::run(&argv, &cwd, &mut io::stdout().lock(), &mut io::stderr())
        }
        Command::Tool(Tool::Related { .. }) => {
            // 0 clean or every link written, 1 a row no must_decide question names, 2 unusable
            // input or a failed read, write or fact
            // write requires --worktree and check refuses it, so the tool decides
            let (argv, worktree) = or_exit!(split_worktree("related"));
            related::run(
                &argv,
                worktree.as_deref(),
                &cwd(),
                &|name| std::env::var_os(name),
                GITHUB_API,
                &mut io::stdout().lock(),
                &mut io::stderr(),
            )
        }
        Command::Tool(Tool::GuidelinePack { .. }) => {
            let (argv, worktree) = or_exit!(worker("guideline-pack"));
            guideline_pack::run(
                &argv,
                &worktree,
                &mut io::stdout().lock(),
                &mut io::stderr(),
            )
        }
        Command::Tool(Tool::Address { .. }) => {
            // 0 addressed, 1 the gates verdict failed, 2 any other step stopped the run
            let (argv, worktree) = or_exit!(worker("address"));
            address::run(
                &argv,
                &worktree,
                &work_dir,
                &|name| std::env::var_os(name),
                GITHUB_API,
                &mut io::stdout().lock(),
                &mut io::stderr(),
            )
        }
        Command::Tool(Tool::Fact { .. }) => {
            // end, sweep, backfill, root and append --repo require --worktree and the others
            // refuse it, so the tool decides
            let (argv, worktree) = or_exit!(split_worktree("fact"));
            let home = std::env::var_os("HOME");
            let journal =
                journal::directory(std::env::var_os(JOURNAL_ENV).as_deref(), home.as_deref());
            fact::dispatch(
                &argv,
                &mut io::stdin().lock(),
                fact::Context {
                    end: fact::end::Context {
                        journal,
                        home,
                        claude_config_dir: std::env::var_os("CLAUDE_CONFIG_DIR"),
                    },
                    worktree,
                    env: &|name| std::env::var_os(name),
                    api_base: GITHUB_API,
                },
                &fact::origin(),
                SystemTime::now,
                &mut io::stdout().lock(),
                &mut io::stderr(),
            )
        }
        Command::Tool(Tool::Metrics { .. }) => {
            let (argv, cwd) = or_exit!(path_only("metrics"));
            let home = std::env::var_os("HOME");
            metrics::run(
                &argv,
                &cwd,
                journal::directory(std::env::var_os(JOURNAL_ENV).as_deref(), home.as_deref()),
                SystemTime::now,
                &mut io::stdout().lock(),
                &mut io::stderr(),
            )
        }
        Command::Tool(Tool::Check { .. }) => {
            let (argv, cwd) = or_exit!(path_only("check"));
            check::run(&argv, &cwd, &mut io::stdout().lock(), &mut io::stderr())
        }
        Command::Tool(Tool::Template { .. }) => {
            let (argv, cwd) = or_exit!(path_only("template"));
            template::run(&argv, &cwd, &mut io::stdout().lock(), &mut io::stderr())
        }
        Command::Tool(Tool::VerdictSubjects { .. }) => {
            let (argv, cwd) = or_exit!(path_only("verdict-subjects"));
            verdict_subjects::run(&argv, &cwd, &mut io::stdout().lock(), &mut io::stderr())
        }
        Command::Tool(Tool::Identities { .. }) => {
            let (argv, _) = or_exit!(path_only("identities"));
            identities::run(
                &argv,
                &|name| std::env::var_os(name),
                &mut io::stdout().lock(),
                &mut io::stderr(),
            )
        }
        Command::Tool(Tool::WallClock { .. }) => {
            let (argv, _) = or_exit!(path_only("wall-clock"));
            wall_clock::run(
                &argv,
                &work_dir,
                &mut io::stdout().lock(),
                &mut io::stderr(),
            )
        }
    };
    ExitCode::from(exit::code(&outcome))
}

#[cfg(test)]
mod tests {
    use super::{Cli, tool_operands_of};
    use clap::CommandFactory;
    use std::ffi::OsString;

    fn args(words: &[&str]) -> Vec<OsString> {
        words.iter().map(OsString::from).collect()
    }

    #[test]
    fn command_definition_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn tool_operands_skip_the_work_dir() {
        let rest = args(&["--", "x", "--work-dir", "y"]);
        for prefix in [
            &["tool", "save-output"][..],
            &["--work-dir", "w", "tool", "save-output"],
            &["--work-dir=w", "tool", "save-output"],
            &["--work-dir", "tool", "tool", "save-output"],
        ] {
            let mut argv = args(prefix);
            argv.extend(rest.clone());
            assert_eq!(tool_operands_of(argv), rest, "{prefix:?}");
        }
    }
}
