//! The tools behind `mintswarm-runner tool <name>`. A stderr line a tool's doc promises is the
//! tool's own: the warnings raised while it runs may come before it, each one JSON line of
//! [`mintswarm_domain::process_log`].
//!
//! The ported dogfood tools keep the command
//! line of the Python script each replaces: [`save_output`], the port of `save-output.py`,
//! [`msw_vcs`], the port of the `msw-vcs` shim, and [`plan_floor`] and [`plan_decision`], the
//! ports of `plan-approval/floor.py` and `decision.py`. [`decomposition_floor`] is the port of
//! `decomposition-approval/floor.py`, checked by `rust-test` rather than a self-test.
//! [`plan_args`] holds the argument rules those tools and several others share; its doc names
//! them.
//! [`pr_labels`] and [`gate_select`] have no Python counterpart: they apply the PR labelling rule
//! and the gate selection rule to git's history, and share [`changed`], the paths a change
//! touches. [`cla`] has none either: `cla check` applies the CLA rule of
//! [`mintswarm_rules::cla`] to a saved PR snapshot, the recorded signatures and the commits seen,
//! with `contributions.cla` from the config at a base commit, and prints the status with the
//! signatures and commits to record, making no GitHub call. [`gate_paths`] has none either: it enforces the gate paths rule, exiting 1 on the
//! paths a gate's command loads that the gate's `paths` do not cover, the unknown package names
//! and the crate reads that leave their crate, from the config given as `--config`, the tree at
//! `HEAD` and the workspace members.
//! [`gate_launch`] is the trusted local entry to gate selection: it runs the merge base's own
//! `gate-select.sh`, or selects every gate when the merge base has none it can run.
//! [`run_gates`] is the gate runner, the port of `run-gates.py`: it runs a job's gates round,
//! selecting in-process with [`gate_select`]'s local selection, while holding one gate slot, and
//! gives the round's verdict and failures; with `--cache DIR` it reports the cached passes, and
//! records new passes in the gate result cache and evicts old ones. [`commit`] is the port of
//! `commit.py`: it formats the staged files with the repository's formatters and commits them as
//! the bot identity, or, with `--hook`, formats them for the pre-commit hook. [`check`]
//! holds the live checks, each run as a gate on the files given as its arguments:
//! [`check::config`] checks a repository config and a project setup file and prints what it
//! resolved from them, [`check::experimental`] checks that production code names no path into an
//! experimental folder, [`check::otlp_boundary`] checks that no manifest adds an OTLP crate and no
//! source outside the given exceptions names the generated OTLP types, [`check::pipelines`]
//! checks pipeline definitions and packs against a config's tracker actions and settings, and
//! [`check::sync`] checks
//! the quoted stage rules, the rendered agents, the runner's sources and the Cargo and Docker
//! manifests, and prints the agents' generator and the Docker inclusions.
//!
//! [`report_gates`] is the port of `report-gates.py` and `reporters/ctrf-to-junit.py`: it converts
//! a gates round's CTRF report into the configured report formats, the built-in `junit` in-process
//! and the configured converters as processes, and deletes an earlier round's reports.
//!
//! [`keep_round`] is the port of `landing/keep-round.py`: it keeps one gates or review round's
//! documents under its round number in the job's runner state, at the commit the round judged.
//! [`landing_facts`] is the port of both halves of `landing/collect-facts.py`: `fetch` saves a
//! pull request's GitHub pages byte for byte, and `assemble` builds its landing facts from those
//! saved pages, those kept rounds and the session's arguments, over
//! [`mintswarm_rules::landing_facts`], checking `--rounds` with `keep_round`'s check.
//! [`landing_floor`] is the port of `landing/floor.py`: it checks a finished change against its
//! approved plan over [`mintswarm_rules::landing_floor`], from one fresh object store holding the
//! base and the head, and is checked by `rust-test` rather than a self-test.
//! [`landing_decision`] is the port of `landing/decision.py` and its judgement layer,
//! `landing/judgement.py`: it combines the landing floor's verdict and the landing stage's
//! document into the landing decision over [`mintswarm_rules::landing_decision`], and is checked
//! by `rust-test`.
//!
//! [`dependencies`] holds the dependency tools: [`dependencies::new_packages`] is the port of
//! `dependencies/new-packages.py`, which lists the packages a change adds or upgrades,
//! [`dependencies::prefetch`] is the port of `dependencies/prefetch.py`, which fetches their
//! registry metadata and build or install code, [`dependencies::screen`] is the port of
//! `dependencies/screen.py`, which screens the packages a plan declares for the plan approval and
//! those a change brings in, flagging what needs a closer look, and
//! [`dependencies::archive`] is the bounded streaming reader for crate and npm tarballs. Beside
//! them sit the dependency transport, their only HTTP client, and the advisory source over it,
//! with OSV as its first implementation.
//!
//! [`artefact`] and [`pr`] are the tracker writes, with no Python counterpart, over
//! `mintswarm_github`: publishing a stage artefact on an issue under its rendered name and
//! checking it reads back with the bound sha256, and opening a job's draft PR.
//! [`artefact_name`] prints the name an artefact of a kind, issue and round carries, from the one
//! renderer [`artefact`] names by. [`approval_record`] prints the keeper's approval or rejection
//! record from a package and the approval's facts, through the plane's own record renderer, after
//! checking each listed artefact's canonical sha256 on the issue for an approval, or a judged-80
//! record from its data, each with the edited message templates of a definitions directory.
//! [`tracker`] holds the helpers [`artefact`], [`pr`], [`field`], [`intake_trust`] and [`glossary`] share: the token
//! read, the repository split, the runtime and the reads client.
//!
//! [`push`] pushes a job branch to GitHub as the bee, the port of `github/push.sh`, refusing what
//! the script refuses before anything reaches the network.
//!
//! [`field`] replaces `msw-state.py set` and `short-title set` with a command line of its own, as
//! [`run_gates`] does, and is checked by `rust-test` rather than a self-test. It and [`commit`]
//! read project config at a commit of their own checkout through `project_setup`: the record
//! from the setup file at a commit, read from the git store (`field` at `--base`, `commit` at
//! `origin/<BRANCH>` with `--work-branch BRANCH` and at `HEAD` otherwise), and the checkout's
//! repository, read through the git location reader. The floor tools, [`pr_labels`], [`cla`],
//! [`ancestor_decisions`], `new-packages`, [`landing_facts`] and [`readiness`] read the setup file
//! from the git store too, at the commit they read the config at, never from the work tree.
//!
//! [`ship`] is the first-push composite over the single-step tools, under the `ship` step record:
//! it commits the staged work as the bot, writes the review inputs, runs the local gates round
//! when asked, pushes the job branch, opens its draft PR, publishes the handoff artefact, updates
//! the pipeline state and sets the issue's state to `in review`, and replaces the session's ship
//! wrapper. [`address`] is the second composite, under the `address-N` step record, and replaces
//! the session's address wrapper: each address round commits the staged work, writes the next
//! review's inputs, runs the local gates round when asked, pushes the job branch, with a lease
//! only after a rebase round, publishes the address artefact and sets the state to `in review`.
//! [`composite`] holds what the two share: their settings, step context, driver and the steps both
//! run.
//!
//! [`ancestor_decisions`] is the port of `github/ancestor-decisions.py`: `fetch` saves the GitHub
//! responses on an issue's ancestors with `MSW_TOKEN`, and `assemble` writes the decisions they
//! record. It is checked by `rust-test` rather than a self-test.
//!
//! [`corpus`] has no Python counterpart: `corpus sync` fills the tracker corpus of the work
//! directory, the runner directory, from the project's GitHub trackers with `MSW_TOKEN`, through
//! the GitHub corpus source's incremental pass, or its full pass on `--full`, after 24 hours or
//! when the synced tracker list changes, and `corpus seed` writes an issue's tracker seed, built
//! from that corpus alone in one read snapshot, into the inputs of the job `--worktree` names,
//! with the `attempt.json` that names the attempt's stage and round. It is checked by `rust-test`
//! rather than a self-test. [`msw_tracker`] has none either: `tool tracker search` and `view`
//! read that corpus, with no network, from any session or worker, and with `--worktree` append
//! every call to that job's served-results log; the per-attempt server of [`crate::exec::tools`],
//! the `msw-tracker` stages run, runs the same pipeline. It is checked by `rust-test` too.
//!
//! [`render_agents`] is the port of `render-agents.py`: it writes the Claude agents from the
//! stages, or reports their drift, in the format `check sync` checks. [`size`] is the port of
//! `plan-approval/size.py`: it reads an analysis's or a plan's size from its frontmatter, and
//! prints a plan's size, raised to the lines floor of its footprint's production lines. As [`field`] is, both
//! are checked by `rust-test` rather than a self-test.
//!
//! [`readiness`] is the port of `readiness/check.py`: it reports which pipeline features the
//! repository is missing at one commit, over [`mintswarm_rules::readiness`], and with
//! `--run-gates` runs each gate in a worktree of its own. It is checked by `rust-test` rather
//! than a self-test.
//!
//! [`guideline_pack`] is the port of `packs/pack.py`: it checks the guideline packs under
//! `defaults/packs` against their README, with the version rule against a merge base, and renders
//! one, over [`mintswarm_rules::guideline_pack`]. It is checked by `rust-test` rather than a
//! self-test.
//!
//! [`fact`] has no Python counterpart: `fact append` deserialises one fact, encodes it as a
//! journal line with `proto::otlp` and appends it through [`crate::journal`], the one journal
//! writer, printing its id. [`fact::end`], `fact end`, is the second writer through
//! [`crate::journal`]: it harvests a stage run's transcript and writes the run's stage-run,
//! phase, turn and tool-call spans, over [`mintswarm_rules::run_facts`]. [`fact::sweep`], `fact
//! sweep`, writes through [`crate::journal`] over [`mintswarm_rules::run_facts`] too: it closes
//! and reconstructs, from their transcripts, the stage runs with no end in the journal.
//! [`fact::backfill`], `fact backfill`, writes through [`crate::journal`] over the sweep's code
//! too: it reconstructs stage runs and judges' scores from backed-up transcripts, job records and
//! kept rounds. All four are checked by `rust-test` rather than a self-test.
//!
//! [`metrics`] has no Python counterpart: `metrics report` reads the fact journal through
//! [`crate::journal`], writing nothing, and prints a window's figures in Markdown, JSON Lines or
//! CSV, over [`mintswarm_rules::metrics`], where every figure is defined. It is checked by
//! `rust-test` rather than a self-test.
//!
//! [`verdict_subjects`] and [`identities`] take over what `msw-judged-land/preconditions.py`
//! loaded from the ported dogfood scripts: `verdict-subjects protected` and `gate-words` read the
//! paths that need a safe verdict by the plan floor's glob and gate words, and `identities` prints
//! the bee's and the keeper's logins and the bee cut-over. Both are checked by `rust-test`, and the
//! session-skills self-test runs them in its Rust mode.
//!
//! [`wall_clock`] has no Python counterpart: it prints every stage's wall-clock limit and the
//! default as one JSON object, in whole seconds, from the work directory's `runner.yaml`. It is
//! checked by `rust-test` rather than a self-test.
//!
//! [`frontmatter`] has no Python counterpart: `show` prints a stage artefact's frontmatter as JSON
//! once it reads as its kind's, and `render --key` prints a data key as markdown for people,
//! both over [`mintswarm_rules::frontmatter`], whose renderer table it passes the key to. It is
//! checked by `rust-test` rather than a self-test.
//!
//! [`template`] has no Python counterpart: `template render` renders one template of a
//! definitions directory and pack directories over example data files and prints the text, or
//! with `--each` the `texts` kind as JSON, an authoring aid that is never a gate. It is checked by `rust-test` rather than a self-test.
//!
//! [`related`] has no Python counterpart: `check --artefact` applies the relation stop rule of
//! [`mintswarm_rules::related`], the one the plan and decomposition floors apply, to a design
//! before its approval package is posted, exiting 1 on each `duplicate` or `contradicts` row that
//! no `must_decide` question names. It is checked by `rust-test` rather than a self-test.
//!
//! [`job_inputs`] has no Python counterpart: it hands upstream stages' saved documents to a new
//! job, copying the one document each given result record lists, sha256-checked, into the job's
//! `inputs/artefacts/` with the record beside it, all or none. It is checked by `rust-test` rather
//! than a self-test.
//!
//! [`intake_trust`] has no Python counterpart: it says whether an issue is eligible for work and
//! whether its title and body, and its parent's, may be handed to a job, by
//! [`Trust::accepts`](mintswarm_config::Trust::accepts), which extends the
//! [`Trust::eligible`](mintswarm_config::Trust::eligible) the plane applies, from the config at a
//! base commit and the issue's history, read with `MSW_TOKEN`. It writes the text it judged, and
//! exits 1 with `refused: issue-not-eligible` or `refused: issue-text-not-accepted`, writing
//! nothing. It is checked by `rust-test` rather than a self-test.
//!
//! [`issue`] has no Python counterpart: `issue file` files one issue as the bee, once for an
//! idempotency key, over [`mintswarm_github::IssueFiling`], with the kind's type or label from
//! `tracker.kinds` and the component labels from `tracker.components` at a base commit, and
//! field ids from [`field_ids`], which it shares with [`field`]. It reads `MSW_TOKEN`, never
//! mints, prints `N URL` and exits 0 for filed or 3 for found. It is checked by `rust-test`
//! rather than a self-test.
//!
//! [`decision`] has no Python counterpart: `decision file`, `cite`, `reword`, `revoke` and `list`
//! file and change Decision issues on the project's decision tracker as the bee, over the same
//! filing, the field writes and field ids of [`field_ids`], and an issue text update, with the
//! kind, the decision state's mapping and the component labels read at a base commit. It reads
//! `MSW_TOKEN`, never mints, and is checked by `rust-test` rather than a self-test.
//!
//! [`job_agent`] has no Python counterpart: run by the dogfood session, it binds a stage of a job
//! on the runner daemon over the job tools socket and writes the git-ignored per-job agent
//! `.claude/agents/msw-job-<job>--<step>.md`, the stage's agent with the job MCP's tools and its
//! inline `mcpServers` entry, or with `--remove` ends the job and deletes its agents. It is checked by `rust-test` rather than a self-test.
//!
//! [`atomic_write`] is the runner's one single-file atomic writer, which `save_output`,
//! [`render_agents`], [`job_agent`] and [`step_record`] write through. [`step_record`] is the composites' driver
//! over an ordered list of named steps, whose record of completed steps lets a rerun resume after
//! the last of them.
//!
//! [`worktree`] parses the `--worktree DIR` every worker tool takes as the first argument after
//! its name: the job's checkout the tool works on, resolved against the current directory, and
//! the directory its relative operands resolve against. A worker tool never takes the current
//! directory as its checkout. The worker tools require it: msw-vcs, plan-floor,
//! decomposition-floor, plan-decision, pr-labels, cla, gate-select, gate-launch, glossary, gate-paths,
//! run-gates, commit, report-gates, keep-round, job-inputs, new-packages, landing-facts,
//! landing-floor, landing-decision, pr, push, field, issue, decision, ship, address, ancestor-decisions, render-agents, job-agent,
//! intake-trust, readiness and guideline-pack. The path-only tools, which open no checkout and resolve their path operands
//! against the current directory, refuse it: save-output, artefact, artefact-name, approval-record, size,
//! frontmatter, check, template, prefetch, screen, metrics, wall-clock, verdict-subjects and
//! identities. corpus, fact and related decide per subcommand:
//! corpus seed, fact end, fact sweep, fact backfill, fact root, fact append with `--repo` and related write
//! require it, and corpus sync, fact request, fact decision, plain fact append and related check
//! refuse it.
//! tracker takes it optionally, to name the job whose served-results log records the call. The
//! runner-wide inputs, `runner.yaml` and the tracker corpus, come from the work directory, the
//! binary's `--work-dir`, never from a worktree.

pub mod address;
pub mod ancestor_decisions;
pub mod approval_record;
pub mod artefact;
pub mod artefact_name;
pub mod atomic_write;
pub mod changed;
pub mod check;
pub mod cla;
pub mod commit;
pub(crate) mod composite;
pub mod corpus;
pub mod decision;
pub mod decomposition_floor;
pub mod dependencies;
pub mod fact;
pub mod field;
pub(crate) mod field_ids;
pub mod frontmatter;
pub mod gate_launch;
pub mod gate_paths;
pub mod gate_select;
pub mod glossary;
pub mod guideline_pack;
pub mod identities;
pub mod intake_trust;
pub mod issue;
pub mod job_agent;
pub mod job_inputs;
pub mod keep_round;
pub mod landing_decision;
pub mod landing_facts;
pub mod landing_floor;
pub mod metrics;
pub mod msw_tracker;
pub mod msw_vcs;
pub mod plan_args;
pub mod plan_decision;
pub mod plan_floor;
pub mod pr;
pub mod pr_labels;
pub(crate) mod project_setup;
pub mod push;
pub mod readiness;
pub mod related;
pub mod render_agents;
pub mod report_gates;
pub mod run_gates;
pub mod save_output;
pub mod ship;
pub mod size;
pub mod step_record;
pub mod template;
pub mod tracker;
pub mod verdict_subjects;
pub mod wall_clock;
pub mod worktree;
