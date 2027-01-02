//! The schema of the repository config, `.mintswarm/config.yaml`.
//!
//! The whole document is checked: every key must be known, and the sections the dogfood tools
//! validate are checked as they check them, one check for each of theirs:
//! `plan-approval/floor.py` `validate_config`, `landing/floor.py` `validate_landing`,
//! `dependencies/new-packages.py` `review_mode`, `report-gates.py` `resolve`,
//! `readiness/check.py` `review_config`, and `github/msw-state.py` `settings`, which covers
//! `tracker.state`, `tracker.plan_verdict`, `tracker.decomp_verdict` and `tracker.short_title`. A
//! change to any of those, or to the config's keys, changes this module in the same change. The
//! `tracker.state.options` check is `state.rs` `check_options`, and the shared cases in
//! `tests/conformance/tracker-state.json` hold it and `settings` to the same outcome and key
//! path.
//!
//! The stage settings sit under `pipeline`, which holds two kinds of key: the shared keys
//! `agent`, `clear`, `reviewers`, `non_production`, `experimental_folders`, `retries`,
//! `deadmission_grace_seconds` and `affinity_grace`, owned by no stage, and one block per [`Stage`], keyed by [`Stage::name`]. A block is
//! a mapping or null, null reading as an empty block that is present. Each block allows `agent`,
//! which falls back key by key to `pipeline.agent`, and the stage's own keys, which `block_keys`
//! gives: `pipeline.design.store`, `pipeline.plan.approval`, `pipeline.gates.*`,
//! `pipeline.{design-review,decomposition-review,plan-review}.max_rounds`,
//! `pipeline.review.{max_rounds,dependencies}` and `pipeline.landing.*`. A block is optional
//! unless it holds a required key: `pipeline.plan.approval`, and the review cap `max_rounds` of
//! each of the four review blocks, an integer of 1 or more that fits in a `u32`.
//!
//! The loader is stricter than the dogfood tools. They read only the keys they use and coerce
//! some mismatched types; this module checks every key and rejects each mismatch instead. A
//! config the tools accept can therefore fail here, for example:
//!
//! - a non-string `pipeline.<stage>.agent.effort`, which `landing/decision.py` reads as none;
//! - a `pipeline` key that is neither a stage nor a shared key, which the tools never look up;
//! - a non-string `pipeline.gates.run[].name`, which `plan-approval/floor.py` tolerates;
//! - `pipeline.gates.report.converters: []`, which `report-gates.py` reads as empty;
//! - a key under `pipeline.review` other than `agent`, `max_rounds` and `dependencies`, which
//!   `new-packages.py` ignores;
//! - a `field_id` under `tracker.state`, `tracker.plan_verdict`, `tracker.decomp_verdict` or
//!   `tracker.short_title`, which `msw-state.py` ignores: field ids are resolved per account and
//!   are not configuration.
//!
//! The `pipeline.gates.format` check is the loader's own: no dogfood tool checks it.
//!
//! The `pipeline.retries` check is the loader's own as well. It holds only `max_attempts`, an
//! integer of 1 or more, and `backoff_seconds`, a non-negative integer; each key it lacks, or the
//! whole of it when absent or null, falls back to [`Retries::default`], 3 attempts and 30
//! seconds. Its resolved pair applies to every job kind until a stage block may override it.
//!
//! The `pipeline.deadmission_grace_seconds` check is the loader's own too: a non-negative integer
//! of seconds, the de-admission grace, [`DEFAULT_DEADMISSION_GRACE`] (600 seconds) when absent.
//! Null, a negative number, a fraction, a string or a bool is refused at the key's path.
//!
//! The `pipeline.affinity_grace` check is the loader's own too: a duration as the pipeline
//! definitions write one, a positive integer without a leading zero and then `m`, `h` or `d`,
//! such as `15m`, the time a bound job waits for its run's home runner once the assigner finds
//! the home away, [`DEFAULT_AFFINITY_GRACE`] (15 minutes) when absent. Anything else, null, a
//! number, a bool, an empty string and a duration in seconds included, is refused at the key's
//! path.
//!
//! The `pipeline.experimental_folders` check is the loader's own as well: a list of literal folders,
//! empty when absent or null. An entry is refused when it is blank or listed twice, is absolute,
//! ends in `/`, has an empty, `.` or `..` segment, holds a character other than a letter, a digit
//! and `_-./@`, which the experimental dependency check could not find, or lies in `.mintswarm` or
//! `.git`, so a change to the list itself is never inside a listed folder.
//!
//! The `tracker.kinds` check is the loader's own as well, and builds the [`Kinds`] an issue's kind
//! is resolved through. `source` is `issue_types` or `labels`, `issue_types` when absent. Each of
//! `design`, `plan` and `implementation` is optional, and an absent entry leaves that kind
//! unmapped, so no issue resolves to it. A present entry is a mapping holding only the source's
//! key, `issue_type` or `label`, as a string: the other key is an unknown key, and a missing one is
//! refused as missing. An absent `tracker.kinds` maps no kind, read from issue types. The optional
//! `goal`, `idea` and `decision` entries take the same shape and are held beside the work kinds:
//! they are not work, and are never consulted when an issue's work kind is resolved.
//!
//! The `tracker.decision` check is the loader's own as well, `decision.rs` `check_decision`: the
//! location keys of `tracker.state` and an `options` list holding each decision state exactly
//! once.
//!
//! The `pipeline.gates.run` and `pipeline.gates.run_all` checks below are the loader's own: no
//! dogfood floor refuses them on load. The loader refuses:
//!
//! - a `pipeline.gates.run[].name` that is missing or empty;
//! - the reserved name `gates-matrix`, kept for the CI job that reads `pipeline.gates.run`;
//! - the reserved name `gates`, kept for the CI job that stands for the whole run;
//! - a name given to two `pipeline.gates.run` entries;
//! - an empty `pipeline.gates.run[].command`, empty after trim included;
//! - a `pipeline.gates.run[].paths` that is not a non-empty list of non-empty strings;
//! - a `pipeline.gates.run[].crates` that is neither `workspace` nor a non-empty list of
//!   distinct non-empty crate names;
//! - a `pipeline.gates.run[].cache` that is not `true` or `false`;
//! - a `crates: workspace` command that holds neither `{packages}` nor `{lib_packages}`, or
//!   both;
//! - `{packages}` or `{lib_packages}` in any other command;
//! - a `pipeline.gates.crate_inputs` that is not a mapping from crate names to non-empty lists
//!   of non-empty globs;
//! - a `pipeline.gates.run_all` that is not a list of non-empty strings;
//! - a `pipeline.gates.toolchain` that is not a list of non-empty strings;
//! - `pipeline.gates.run: []`;
//! - a `pipeline.gates.run` in which every entry has `paths` or `crates`, since a change must
//!   always select a gate.
//!
//! Whether the crate names in `crates` and `crate_inputs` name members of the workspace is not
//! the loader's to know: the gate selection rule refuses an unknown name when it reads the
//! merge base's Cargo graph.
//!
//! The `tracker.actions` check is the loader's own as well. When present, the table holds a row
//! for every [`Action`], each with a `people` rule allowed for that row and an `apps` list that
//! is empty in every row but `merge`'s; when absent, no one is trusted with any action.
//!
//! The `tracker.fields` check is the loader's own too. Each `tracker.fields.<role>` entry is
//! checked through the role's [`RoleDescriptor`], found by name in a registry, so the check
//! holds no rule for one role only. A tracker field is named, never given by id: its id is
//! resolved from the name at the tracker edge, so a `field_id` key there is an unknown key.
//!
//! The `metrics` check is the loader's own as well: `metrics` holds only `activity`, which the
//! `activity` module checks with the same schema as the runner's default activity rules,
//! described on [`ActivityRule`].
//!
//! The `contributions` check is the loader's own too: `contributions` holds only `cla`, which the
//! `cla` module checks as described on [`Cla`]; whether its document holds the newest sign-off
//! line is left to `mintswarm-runner tool check config`, which reads the file.
//!
//! The `approval` check is the loader's own as well: each `approval.<knob>`, a knob named by the
//! pipeline name rule, holds exactly `mode`, one of the four approval modes, and `threshold`, an
//! integer from 0 to 100, which a `check_verdict` call site's `$setting.<path>` names, and which
//! [`RepoConfig::approval_knob`] gives typed; the keeper's judged landing reads `approval.landing`.
//! The knob named `memory`, `approval.memory`, takes only `shadow` or `judged` as its mode, and
//! [`RepoConfig::memory_knob`] gives it typed, judged at 25 when absent.
//!
//! Five section checks are public on their own, [`check_ingest`], [`check_plan_approval`],
//! [`check_landing`], [`check_review`] and [`check_report`]. Each takes the whole config value
//! and checks only its own section and, for `pipeline.plan`, `pipeline.landing` and the four
//! review blocks, that block's keys; no other section or `pipeline` key is looked at.
//! `mintswarm-runner tool readiness` calls them, so a malformed section fails only the readiness
//! signals that read it.
//!
//! `tenets` is the import configuration of tenet packs, deserialised into
//! [`mintswarm_domain::tenets::Settings`], whose types define it and from which its schema is
//! generated. What needs the imported packs themselves is checked by `crates/tenets`.

use std::collections::BTreeMap;
use std::time::Duration;

pub use mintswarm_domain::records::{MemoryMode, Mode, ReviewCaps, ReviewClear};

use mintswarm_domain::component_label::{ComponentLabels, Error as ComponentLabelError};
use mintswarm_domain::field::{
    FieldMap, FieldMapError, FieldMapSpec, FieldSource, LabelPattern, OptionSpec, SourceSpec,
};
use mintswarm_domain::pipeline::{Duration as PipelineDuration, DurationUnit, Name};
use mintswarm_domain::project::AppRole;
pub use mintswarm_domain::queue::DEFAULT_AFFINITY_GRACE;
use mintswarm_domain::queue::Retries;
use mintswarm_domain::role::{Role, RoleDescriptor, roles};
use mintswarm_domain::tenets::{Conventions, Profile, Settings, Source};
use mintswarm_domain::tracker::{IssueType, Kinds, Login};
use serde_json::{Map, Value};

use crate::activity::check_activity;
use crate::cla::{Cla, check_contributions};
use crate::decision::check_decision;
use crate::homes::{DocumentKind, HomeError, refuse_homed_blocks};
use crate::state::{check_options, check_state_section};
use crate::{
    Action, ActionTable, ActionTrust, ActivityRule, Error, IntakeTrust, Path, People,
    RoleActionTable, RoleActionTrust, Stage, StateSettings, StatusMode, Trust, TrustPermission,
    parse_yaml, shlex_split,
};

/// `pipeline.gates.summary`: whether an agent summarises gate failures.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GatesSummary {
    /// An agent summarises them.
    Agent,
    /// They are not summarised; the default.
    Off,
}

/// `pipeline.review.dependencies`: whether new and upgraded packages are judged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DependencyReview {
    /// The review stage judges each one.
    Agent,
    /// They are not judged; the default.
    Off,
}

/// `pipeline.clear`'s names, as the dogfood readiness check's `review_config` accepts them.
const REVIEW_CLEAR_NAMES: [(&str, ReviewClear); 4] = [
    ("blocker", ReviewClear::Blocker),
    ("major", ReviewClear::Major),
    ("minor", ReviewClear::Minor),
    ("nit", ReviewClear::Nit),
];

/// `pipeline.plan.approval`.
#[derive(Debug, Clone, PartialEq)]
pub struct PlanApproval {
    /// `mode`.
    pub mode: Mode,
    /// `min_confidence`, 90 when absent.
    pub min_confidence: u64,
}

/// `pipeline.landing`.
#[derive(Debug, Clone, PartialEq)]
pub struct Landing {
    /// `mode`.
    pub mode: Mode,
    /// `footprint.lines_factor`.
    pub lines_factor: f64,
    /// `min_confidence`, 95 when absent.
    pub min_confidence: u64,
    /// `waived_hard_triggers`: the landing judgement's hard triggers a judged landing waives, each
    /// on the judge's safe verdict; empty when absent.
    pub waived_hard_triggers: Vec<String>,
    /// `protected_paths`: globs over the files the judged approval paths run or trust, which a
    /// judged landing approves a change to only on the judge's safe verdict; empty when absent.
    pub protected_paths: Vec<String>,
}

/// One `approval.<knob>`: an approval mode and a confidence threshold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ApprovalKnob {
    /// `mode`.
    pub mode: Mode,
    /// `threshold`, from 0 to 100.
    pub threshold: u64,
}

/// The knob name the memory pipeline's `approval.memory` has, whose mode is a [`MemoryMode`].
pub const MEMORY_KNOB: &str = "memory";

/// `approval.memory`, the memory pipeline's knob, which the runner reads itself: a memory mode
/// and a confidence threshold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MemoryKnob {
    /// `mode`, `shadow` or `judged`.
    pub mode: MemoryMode,
    /// `threshold`, from 0 to 100.
    pub threshold: u64,
}

impl MemoryKnob {
    /// The knob an absent `approval.memory` reads as, design §15's default: judged at 25.
    pub const DEFAULT: MemoryKnob = MemoryKnob {
        mode: MemoryMode::Judged,
        threshold: 25,
    };
}

/// One `pipeline.gates.format` entry: a formatter and the paths it formats.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Formatter {
    /// `name`, unique among the entries.
    pub name: String,
    /// `command`, a non-empty string that splits as a shell command.
    pub command: String,
    /// `paths`, a non-empty list of path globs.
    pub paths: Vec<String>,
    /// `gate`, the name of the `pipeline.gates.run` entry that checks the formatting.
    pub gate: String,
}

/// The placeholder a `crates: workspace` command holds for every selected crate.
pub const PACKAGES: &str = "{packages}";
/// The placeholder a `crates: workspace` command holds for every selected crate with a library
/// target.
pub const LIB_PACKAGES: &str = "{lib_packages}";

/// `pipeline.gates.run[].crates`: the workspace crates whose change selects the gate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Crates {
    /// `workspace`: every member, one unit per affected crate; the command holds exactly one
    /// kind of placeholder, [`PACKAGES`] or [`LIB_PACKAGES`].
    Workspace,
    /// A non-empty list of distinct crate names: the gate runs as one unit when any of them is
    /// affected; the command holds no placeholder.
    List(Vec<String>),
}

/// One `pipeline.gates.run` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunGate {
    /// `name`: a non-empty string, unique within `pipeline.gates.run`, and never `gates-matrix`
    /// or `gates`.
    pub name: String,
    /// `command`: a non-empty string that splits as a shell command line.
    pub command: String,
    /// `timeout`, in seconds: an integer of 1 or more, 1800 when absent.
    pub timeout: u64,
    /// `paths`: globs over the paths whose change selects the gate, a non-empty list of
    /// non-empty strings; `None` when absent.
    pub paths: Option<Vec<String>>,
    /// `crates`: the crates whose change selects the gate; `None` when absent.
    pub crates: Option<Crates>,
    /// `cache`: whether a recorded pass may stand for the gate's units; `true` when absent.
    pub cache: bool,
}

/// A validated repository config.
#[derive(Debug, Clone, PartialEq)]
pub struct RepoConfig {
    value: Value,
    plan_approval: PlanApproval,
    non_production: Vec<String>,
    experimental_folders: Vec<String>,
    landing: Landing,
    dependency_review: DependencyReview,
    review_caps: ReviewCaps,
    review_clear: ReviewClear,
    retries: Retries,
    deadmission_grace: Duration,
    affinity_grace: Duration,
    gates_summary: GatesSummary,
    formatters: Vec<Formatter>,
    gates: Vec<RunGate>,
    run_all: Vec<String>,
    crate_inputs: BTreeMap<String, Vec<String>>,
    toolchain: Vec<String>,
    trust: Trust,
    kinds: Kinds,
    state: Option<StateSettings>,
    short_title: Option<FieldSource>,
    actions: ActionTable,
    activity_rules: Vec<ActivityRule>,
    cla: Option<Cla>,
    tenets: Settings,
    components: BTreeMap<String, Component>,
    approval: BTreeMap<String, ApprovalKnob>,
    memory: MemoryKnob,
}

/// One entry of `components`: the paths it owns and the profile its tenets are selected by.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Component {
    /// Globs over the paths it owns.
    pub paths: Vec<String>,
    /// Its target system and domains (`system`, `domain`); empty when neither is set.
    pub profile: Profile,
}

/// The lowest, and default, `pipeline.plan.approval.min_confidence`, and the lowest landing one.
pub const MIN_CONFIDENCE: u64 = 90;
/// The default `pipeline.landing.min_confidence`.
const LANDING_MIN_CONFIDENCE: u64 = 95;
/// `pipeline.non_production` when absent.
const NON_PRODUCTION: [&str; 9] = [
    "**/tests/**",
    "**/*selftest*",
    "**/test_*.py",
    "**/*_test.*",
    "**/*.test.*",
    "**/*.spec.*",
    "**/fixtures/**",
    "**/Cargo.lock",
    "**/pnpm-lock.yaml",
];
/// The `pipeline.gates.run[].timeout`, in seconds, that an entry without one gets.
const DEFAULT_GATE_TIMEOUT_S: u64 = 1800;
/// The report formats with a built-in converter, besides `ctrf`.
const BUILT_IN_FORMATS: [&str; 1] = ["junit"];
/// The top-level keys of the config.
pub(crate) const TOP_KEYS: [&str; 8] = [
    "tracker",
    "components",
    "shared",
    "pipeline",
    "metrics",
    "contributions",
    "tenets",
    "approval",
];
/// The keys of a `components.<name>` entry.
pub(crate) const COMPONENT_KEYS: [&str; 5] =
    ["description", "paths", "reviewers", "system", "domain"];
/// The keys of `tracker`.
pub(crate) const TRACKER_KEYS: [&str; 11] = [
    "kind",
    "kinds",
    "components",
    "state",
    "plan_verdict",
    "decomp_verdict",
    "short_title",
    "decision",
    "fields",
    "ingest",
    "actions",
];
/// The `pipeline` keys owned by no stage. No [`Stage`] is named after one of them.
pub(crate) const SHARED_KEYS: [&str; 8] = [
    "agent",
    "clear",
    "reviewers",
    "non_production",
    "experimental_folders",
    "retries",
    "deadmission_grace_seconds",
    "affinity_grace",
];
/// `pipeline.deadmission_grace_seconds` when absent: 600 seconds.
pub const DEFAULT_DEADMISSION_GRACE: Duration = Duration::from_secs(600);
/// The keys of an agent choice, `pipeline.agent` and each block's `agent`.
const AGENT_KEYS: [&str; 3] = ["harness", "model", "effort"];

/// The stages that run review rounds, each with a required review cap in its block.
const REVIEW_STAGES: [Stage; 4] = [
    Stage::DesignReview,
    Stage::DecompositionReview,
    Stage::PlanReview,
    Stage::Review,
];

/// The keys `pipeline.<stage>` allows: `agent` and the stage's own keys.
pub(crate) fn block_keys(stage: Stage) -> &'static [&'static str] {
    match stage {
        Stage::Analyse => &["agent"],
        Stage::Design => &["agent", "store"],
        Stage::DesignReview | Stage::DecompositionReview | Stage::PlanReview => {
            &["agent", "max_rounds"]
        }
        Stage::Decompose => &["agent"],
        Stage::Plan => &["agent", "approval"],
        Stage::Assess => &["agent"],
        Stage::Implement => &["agent"],
        Stage::Address => &["agent"],
        Stage::Gates => &[
            "agent",
            "tests",
            "run",
            "run_all",
            "crate_inputs",
            "toolchain",
            "summary",
            "report",
            "format",
        ],
        Stage::MergeTriage => &["agent"],
        Stage::Review => &["agent", "max_rounds", "dependencies"],
        Stage::Landing => &[
            "agent",
            "mode",
            "footprint",
            "min_confidence",
            "waived_hard_triggers",
            "protected_paths",
        ],
    }
}

/// Parse and validate a repository config, with the registered roles.
pub fn load_repo_config(text: &str) -> Result<RepoConfig, Error> {
    load_repo_config_with_roles(text, roles())
}

/// Parse and validate a repository config, checking `tracker.fields` against `roles`.
pub fn load_repo_config_with_roles(
    text: &str,
    roles: &[&dyn RoleDescriptor],
) -> Result<RepoConfig, Error> {
    RepoConfig::from_value_with_roles(parse_yaml(text)?, roles)
}

impl RepoConfig {
    /// Validate a config already converted to JSON, with the registered roles.
    pub fn from_value(value: Value) -> Result<Self, Error> {
        Self::from_value_with_roles(value, roles())
    }

    /// Validate a config already converted to JSON, checking `tracker.fields` against `roles`.
    pub fn from_value_with_roles(
        value: Value,
        roles: &[&dyn RoleDescriptor],
    ) -> Result<Self, Error> {
        let root = Path::root();
        let top = mapping(&value, &root)?;
        refuse_homed_blocks(top)?;
        known(top, &root, &TOP_KEYS)?;
        let Tracker {
            trust,
            kinds,
            state,
            short_title,
            actions,
        } = match top.get("tracker") {
            Some(tracker) => check_tracker(tracker, &root.key("tracker"), roles)?,
            None => Tracker::default(),
        };
        let components = check_components(top.get("components"), &root.key("components"))?;
        optional_string_list(top.get("shared"), &root.key("shared"))?;

        let pipeline_path = root.key("pipeline");
        let pipeline = match top.get("pipeline") {
            Some(pipeline @ Value::Object(_)) => mapping(pipeline, &pipeline_path)?,
            _ => {
                return Err(Error::schema(
                    &pipeline_path.key("plan").key("approval"),
                    "is missing",
                ));
            }
        };
        let empty = Map::new();
        let blocks = check_pipeline_keys(pipeline, &pipeline_path, &empty)?;
        let block = |stage: Stage| blocks.get(&stage).copied();
        let block_path = |stage: Stage| pipeline_path.key(stage.name());
        check_agents(pipeline, &pipeline_path, &blocks)?;
        if let Some(store) = block(Stage::Design).and_then(|design| design.get("store")) {
            string(store, &block_path(Stage::Design).key("store"))?;
        }
        let plan_approval =
            check_plan_approval_at(block(Stage::Plan), &block_path(Stage::Plan).key("approval"))?;
        let non_production = match pipeline.get("non_production") {
            None => NON_PRODUCTION.iter().map(|&glob| glob.to_owned()).collect(),
            Some(value) => string_list(value, &pipeline_path.key("non_production"))?,
        };
        let experimental_folders = check_experimental_folders(
            pipeline.get("experimental_folders"),
            &pipeline_path.key("experimental_folders"),
        )?;
        let landing = check_landing_at(block(Stage::Landing), &block_path(Stage::Landing))?;
        let dependency_review =
            check_dependencies(block(Stage::Review), &block_path(Stage::Review))?;
        let (review_caps, review_clear) = check_review_at(pipeline, &pipeline_path, block)?;
        let retries = check_retries(pipeline.get("retries"), &pipeline_path.key("retries"))?;
        let deadmission_grace = check_deadmission_grace(
            pipeline.get("deadmission_grace_seconds"),
            &pipeline_path.key("deadmission_grace_seconds"),
        )?;
        let affinity_grace = match pipeline.get("affinity_grace") {
            None => DEFAULT_AFFINITY_GRACE,
            Some(value) => check_affinity_grace(value, &pipeline_path.key("affinity_grace"))?,
        };
        let Gates {
            summary: gates_summary,
            formatters,
            run: gates,
            run_all,
            crate_inputs,
            toolchain,
        } = check_gates(block(Stage::Gates), &block_path(Stage::Gates))?;
        let activity_rules = check_metrics(top.get("metrics"), &root.key("metrics"))?;
        let cla = check_contributions(top.get("contributions"), &root.key("contributions"))?;
        let tenets = check_tenets(top.get("tenets"), &root.key("tenets"))?;
        let (approval, memory) = check_approval(top.get("approval"), &root.key("approval"))?;

        Ok(RepoConfig {
            value,
            plan_approval,
            non_production,
            experimental_folders,
            landing,
            dependency_review,
            review_caps,
            review_clear,
            retries,
            deadmission_grace,
            affinity_grace,
            gates_summary,
            formatters,
            gates,
            run_all,
            crate_inputs,
            toolchain,
            trust,
            kinds,
            state,
            short_title,
            actions,
            activity_rules,
            cla,
            tenets,
            components,
            approval,
            memory: memory.unwrap_or(MemoryKnob::DEFAULT),
        })
    }

    /// The validated config, as JSON.
    pub fn value(&self) -> &Value {
        &self.value
    }

    /// A warning for each of `pipeline.plan.approval.mode` and `pipeline.landing.mode` set to
    /// `dangerously-auto`, in that order: loading such a config is never silent.
    pub fn warnings(&self) -> Vec<String> {
        [
            (
                "pipeline.plan.approval.mode",
                "assessment",
                self.plan_approval.mode,
            ),
            ("pipeline.landing.mode", "landing stage", self.landing.mode),
        ]
        .into_iter()
        .filter(|(_, _, mode)| *mode == Mode::DangerouslyAuto)
        .map(|(key, skipped, _)| {
            format!(
                "{key} is dangerously-auto: no {skipped} runs, and a clean floor approves \
                 without a person"
            )
        })
        .collect()
    }

    /// `pipeline.plan.approval`.
    pub fn plan_approval(&self) -> &PlanApproval {
        &self.plan_approval
    }

    /// `pipeline.non_production`, the paths whose lines are not production lines; the floor's
    /// built-in globs when absent.
    pub fn non_production(&self) -> &[String] {
        &self.non_production
    }

    /// `pipeline.experimental_folders`, the folders whose code production never depends on and a
    /// change wholly inside which needs no person's approval; empty when absent or null.
    pub fn experimental_folders(&self) -> &[String] {
        &self.experimental_folders
    }

    /// `pipeline.landing`.
    pub fn landing(&self) -> &Landing {
        &self.landing
    }

    /// The knob `approval.<name>`; `None` when `approval` does not name it.
    pub fn approval_knob(&self, name: &str) -> Option<ApprovalKnob> {
        self.approval.get(name).copied()
    }

    /// `approval.memory`, which the runner reads at a settings commit; an absent knob reads as
    /// [`MemoryKnob::DEFAULT`], `{ mode: judged, threshold: 25 }`.
    pub fn memory_knob(&self) -> MemoryKnob {
        self.memory
    }

    /// `pipeline.review.dependencies`, `off` when absent.
    pub fn dependency_review(&self) -> DependencyReview {
        self.dependency_review
    }

    /// The review cap of each review stage, `pipeline.<stage>.max_rounds`.
    pub fn review_caps(&self) -> ReviewCaps {
        self.review_caps
    }

    /// `pipeline.retries`, resolved: each key it lacks falls back to [`Retries::default`].
    pub fn retries(&self) -> Retries {
        self.retries
    }

    /// `pipeline.deadmission_grace_seconds`, the de-admission grace;
    /// [`DEFAULT_DEADMISSION_GRACE`] when absent.
    pub fn deadmission_grace(&self) -> Duration {
        self.deadmission_grace
    }

    /// `pipeline.affinity_grace`, how long a bound job waits for its run's home runner once the
    /// assigner finds it away; [`DEFAULT_AFFINITY_GRACE`] when absent.
    pub fn affinity_grace(&self) -> Duration {
        self.affinity_grace
    }

    /// `pipeline.clear`, `major` when absent.
    pub fn review_clear(&self) -> ReviewClear {
        self.review_clear
    }

    /// `pipeline.gates.summary`, `off` when absent.
    pub fn gates_summary(&self) -> GatesSummary {
        self.gates_summary
    }

    /// `pipeline.gates.format`, empty when absent, null or empty.
    pub fn formatters(&self) -> &[Formatter] {
        &self.formatters
    }

    /// `pipeline.gates.run`, in config order; empty when absent or null.
    pub fn gates(&self) -> &[RunGate] {
        &self.gates
    }

    /// `pipeline.gates.run_all`; empty when absent, null or empty.
    pub fn run_all(&self) -> &[String] {
        &self.run_all
    }

    /// `pipeline.gates.crate_inputs`, by crate name; empty when absent or null.
    pub fn crate_inputs(&self) -> &BTreeMap<String, Vec<String>> {
        &self.crate_inputs
    }

    /// `pipeline.gates.toolchain`, the toolchain probe commands in config order; empty when
    /// absent, null or empty.
    pub fn toolchain(&self) -> &[String] {
        &self.toolchain
    }

    /// `tracker.ingest`, trusting nothing when absent.
    pub fn trust(&self) -> &Trust {
        &self.trust
    }

    /// `tracker.kinds`, mapping no kind, read from issue types, when absent.
    pub fn kinds(&self) -> &Kinds {
        &self.kinds
    }

    /// `tracker.state`, `None` when it is absent.
    pub fn state(&self) -> Option<&StateSettings> {
        self.state.as_ref()
    }

    /// Where `tracker.short_title` lives on the tracker, `None` when the block is absent.
    pub fn short_title(&self) -> Option<&FieldSource> {
        self.short_title.as_ref()
    }

    /// `tracker.actions`, trusting no one with any action when absent.
    pub fn actions(&self) -> &ActionTable {
        &self.actions
    }

    /// `metrics.activity.rules`, the project's activity rules in file order, empty when absent.
    pub fn activity_rules(&self) -> &[ActivityRule] {
        &self.activity_rules
    }

    /// `contributions.cla`, the contributor licence agreement; `None` when it is absent.
    pub fn cla(&self) -> Option<&Cla> {
        self.cla.as_ref()
    }

    /// The `tenets` section, the import configuration of tenet packs; empty when absent.
    pub fn tenets(&self) -> &Settings {
        &self.tenets
    }

    /// The components, by name.
    pub fn components(&self) -> &BTreeMap<String, Component> {
        &self.components
    }

    /// The component labels `tracker.components` gives, [`ComponentLabels::from_block`] of the
    /// block; the field-mode default when it is absent. The load checks only the block's shape,
    /// so a template without one `{name}`, or a labels-mode block without one, is an error here,
    /// and whether the labels suit the components is [`ComponentLabels::checked`] apart.
    pub fn component_labels(&self) -> Result<ComponentLabels, ComponentLabelError> {
        ComponentLabels::from_block(self.value.pointer("/tracker/components"))
    }

    /// The role's map from `tracker.fields.<role>`, `None` when the entry is absent or `off`.
    ///
    /// The entry was checked at load when the role was registered then; an entry that does not
    /// build reads as `None`.
    pub fn field_map<R: Role>(&self) -> Option<FieldMap<R::Scale>> {
        let entry = self.value.get("tracker")?.get("fields")?.get(R::NAME)?;
        let path = Path::root().key("tracker").key("fields").key(R::NAME);
        let spec = field_spec(entry, &path).ok()??;
        FieldMap::new(spec).ok()
    }
}

/// `tracker` or `pipeline` at the root: `None` when absent or null, an error at its path when it
/// is not a mapping.
fn section<'a>(
    root: &'a Value,
    key: &str,
    path: &Path,
) -> Result<Option<&'a Map<String, Value>>, Error> {
    match root.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(value) => mapping(value, path).map(Some),
    }
}

/// A stage block of `pipeline`: `None` when absent, the empty block when null, and an error at
/// its path when it is not a mapping; its keys are then checked against [`block_keys`].
fn stage_block<'a>(
    pipeline: Option<&'a Map<String, Value>>,
    stage: Stage,
    path: &Path,
    empty: &'a Map<String, Value>,
) -> Result<Option<&'a Map<String, Value>>, Error> {
    let block = match pipeline.and_then(|pipeline| pipeline.get(stage.name())) {
        None => return Ok(None),
        Some(Value::Null) => empty,
        Some(value) => mapping(value, path)?,
    };
    known(block, path, block_keys(stage))?;
    Ok(Some(block))
}

/// `tracker.ingest` of a whole config value, checked on its own: trusting nothing when `tracker`
/// or `tracker.ingest` is absent.
pub fn check_ingest(config: &Value) -> Result<Trust, Error> {
    let tracker_path = Path::root().key("tracker");
    let Some(tracker) = section(config, "tracker", &tracker_path)? else {
        return Ok(Trust::default());
    };
    match tracker.get("ingest") {
        None => Ok(Trust::default()),
        Some(ingest) => Ok(check_ingest_at(ingest, &tracker_path.key("ingest"), false)?.legacy()),
    }
}

/// `pipeline.plan.approval` of a whole config value, checked on its own, with the keys of
/// `pipeline.plan`.
pub fn check_plan_approval(config: &Value) -> Result<PlanApproval, Error> {
    let empty = Map::new();
    let pipeline_path = Path::root().key("pipeline");
    let pipeline = section(config, "pipeline", &pipeline_path)?;
    let plan_path = pipeline_path.key(Stage::Plan.name());
    let plan = stage_block(pipeline, Stage::Plan, &plan_path, &empty)?;
    let approval_path = plan_path.key("approval");
    if plan.is_none() {
        return Err(Error::schema(&approval_path, "is missing"));
    }
    check_plan_approval_at(plan, &approval_path)
}

/// `pipeline.landing` of a whole config value, checked on its own, with its block keys.
pub fn check_landing(config: &Value) -> Result<Landing, Error> {
    let empty = Map::new();
    let pipeline_path = Path::root().key("pipeline");
    let pipeline = section(config, "pipeline", &pipeline_path)?;
    let landing_path = pipeline_path.key(Stage::Landing.name());
    let landing = stage_block(pipeline, Stage::Landing, &landing_path, &empty)?;
    check_landing_at(landing, &landing_path)
}

/// `pipeline.reviewers`, `pipeline.clear` and the review cap of each review stage of a whole
/// config value, checked on their own, with the keys of the four review blocks.
pub fn check_review(config: &Value) -> Result<(ReviewCaps, ReviewClear), Error> {
    let empty = Map::new();
    let pipeline_path = Path::root().key("pipeline");
    let pipeline = section(config, "pipeline", &pipeline_path)?;
    let mut blocks = BTreeMap::new();
    for stage in REVIEW_STAGES {
        let path = pipeline_path.key(stage.name());
        if let Some(block) = stage_block(pipeline, stage, &path, &empty)? {
            blocks.insert(stage, block);
        }
    }
    check_review_at(pipeline.unwrap_or(&empty), &pipeline_path, |stage| {
        blocks.get(&stage).copied()
    })
}

/// `pipeline.gates.report` of a whole config value, checked on its own, with no key check on
/// `pipeline.gates`.
pub fn check_report(config: &Value) -> Result<(), Error> {
    let pipeline_path = Path::root().key("pipeline");
    let Some(pipeline) = section(config, "pipeline", &pipeline_path)? else {
        return Ok(());
    };
    let gates_path = pipeline_path.key(Stage::Gates.name());
    let gates = match pipeline.get(Stage::Gates.name()) {
        None | Some(Value::Null) => return Ok(()),
        Some(value) => mapping(value, &gates_path)?,
    };
    match gates.get("report") {
        None => Ok(()),
        Some(report) => check_report_at(report, &gates_path.key("report")),
    }
}

pub(crate) fn kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "a bool",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "a list",
        Value::Object(_) => "a mapping",
    }
}

pub(crate) fn mapping<'a>(value: &'a Value, path: &Path) -> Result<&'a Map<String, Value>, Error> {
    value
        .as_object()
        .ok_or_else(|| Error::schema(path, format!("must be a mapping, not {}", kind(value))))
}

/// Rejects the first key of `map` that is not in `allowed`, naming it.
pub(crate) fn known(map: &Map<String, Value>, path: &Path, allowed: &[&str]) -> Result<(), Error> {
    match map.keys().find(|key| !allowed.contains(&key.as_str())) {
        Some(key) => Err(Error::schema(&path.key(key), "unknown key")),
        None => Ok(()),
    }
}

/// The de-admission grace `value`, the `pipeline.deadmission_grace_seconds` at `path`: a
/// non-negative integer of seconds, [`DEFAULT_DEADMISSION_GRACE`] when absent.
pub(crate) fn check_deadmission_grace(
    value: Option<&Value>,
    path: &Path,
) -> Result<Duration, Error> {
    match value {
        None => Ok(DEFAULT_DEADMISSION_GRACE),
        Some(value) => Ok(Duration::from_secs(bounded(value, path, 0, None)?)),
    }
}

/// `pipeline.affinity_grace` at `path`: a duration string such as `15m`, as a time span.
fn check_affinity_grace(value: &Value, path: &Path) -> Result<Duration, Error> {
    let text = string(value, path)?;
    let duration =
        PipelineDuration::parse(text).map_err(|error| Error::schema(path, error.to_string()))?;
    let unit: u64 = match duration.unit {
        DurationUnit::Minutes => 60,
        DurationUnit::Hours => 60 * 60,
        DurationUnit::Days => 24 * 60 * 60,
    };
    Ok(Duration::from_secs(
        u64::from(duration.amount).saturating_mul(unit),
    ))
}

pub(crate) fn string<'a>(value: &'a Value, path: &Path) -> Result<&'a str, Error> {
    value
        .as_str()
        .ok_or_else(|| Error::schema(path, format!("must be a string, not {}", kind(value))))
}

pub(crate) fn string_list(value: &Value, path: &Path) -> Result<Vec<String>, Error> {
    let error = || Error::schema(path, "must be a list of strings");
    let items = value.as_array().ok_or_else(error)?;
    items
        .iter()
        .map(|item| item.as_str().map(str::to_owned).ok_or_else(error))
        .collect()
}

/// A string list where absent or null reads as empty, as the floor's `string_list` reads it.
fn optional_string_list(value: Option<&Value>, path: &Path) -> Result<Vec<String>, Error> {
    match value {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(value) => string_list(value, path),
    }
}

/// `pipeline.experimental_folders`: distinct literal folders from the top of the repository, each
/// refused at the key for the reason it is not one.
fn check_experimental_folders(value: Option<&Value>, path: &Path) -> Result<Vec<String>, Error> {
    let folders = optional_string_list(value, path)?;
    for (index, folder) in folders.iter().enumerate() {
        let segments: Vec<&str> = folder.split('/').collect();
        let problem = if folder.trim().is_empty() {
            "holds a blank folder".to_owned()
        } else if folders[..index].contains(folder) {
            format!("lists {folder:?} twice")
        } else if folder.contains(['*', '?', '[', ']', '{', '}', '!', '\\']) {
            format!("holds {folder:?}, which is not a literal folder")
        } else if segments.iter().any(|s| matches!(*s, "" | "." | "..")) {
            format!(
                "holds {folder:?}: a folder is relative, with no trailing \"/\" and no empty, \
                 \".\" or \"..\" segment"
            )
        } else if let Some(c) = folder
            .chars()
            .find(|c| !(c.is_alphanumeric() || matches!(c, '_' | '-' | '.' | '/' | '@')))
        {
            // The characters of a path in `mintswarm_rules::experimental`, which would never
            // find a folder named with another one.
            format!(
                "holds {folder:?}: a folder holds only letters, digits, \"_\", \"-\", \".\", \"@\" and \
                 \"/\", not {c:?}"
            )
        } else if matches!(segments[0], ".mintswarm" | ".git") {
            format!("holds {folder:?}: {} is never experimental", segments[0])
        } else {
            continue;
        };
        return Err(Error::schema(path, problem));
    }
    Ok(folders)
}

/// A mapping with only the keys `scalars` (strings) and `lists` (string lists).
fn strings_only(value: &Value, path: &Path, scalars: &[&str], lists: &[&str]) -> Result<(), Error> {
    let map = mapping(value, path)?;
    let allowed: Vec<&str> = scalars.iter().chain(lists).copied().collect();
    known(map, path, &allowed)?;
    for (key, value) in map {
        if lists.contains(&key.as_str()) {
            string_list(value, &path.key(key))?;
        } else {
            string(value, &path.key(key))?;
        }
    }
    Ok(())
}

/// An integer, not a bool, as the floors' `isinstance(v, int) and not isinstance(v, bool)`.
fn integer(value: &Value) -> Option<i128> {
    match value {
        Value::Number(number) => number
            .as_i64()
            .map(i128::from)
            .or_else(|| number.as_u64().map(i128::from)),
        _ => None,
    }
}

/// An integer of at least `low`, and at most `high` when given.
fn bounded(value: &Value, path: &Path, low: u64, high: Option<u64>) -> Result<u64, Error> {
    let message = match high {
        Some(high) => format!("must be an integer from {low} to {high}"),
        None if low == 0 => "must be a non-negative integer".to_owned(),
        None => format!("must be an integer of {low} or more"),
    };
    integer(value)
        .filter(|&n| n >= i128::from(low) && high.is_none_or(|high| n <= i128::from(high)))
        .and_then(|n| u64::try_from(n).ok())
        .ok_or_else(|| Error::schema(path, format!("{message}, not {value}")))
}

/// `metrics`: only `activity`, checked as the activity rules are; no rules when either is absent.
/// Deserialises `tenets` into its domain type, locating an error at `conventions` or at the
/// source it is in.
fn check_tenets(value: Option<&Value>, path: &Path) -> Result<Settings, Error> {
    let Some(value) = value else {
        return Ok(Settings::default());
    };
    let map = mapping(value, path)?;
    known(map, path, &["conventions", "sources"])?;
    let conventions = match map.get("conventions") {
        None => None,
        Some(value) => {
            // A struct deserialises from a list too, field by field: require the mapping.
            mapping(value, &path.key("conventions"))?;
            Some(
                serde_json::from_value::<Conventions>(value.clone())
                    .map_err(|e| Error::schema(&path.key("conventions"), e.to_string()))?,
            )
        }
    };
    let sources = match map.get("sources") {
        None => Vec::new(),
        Some(Value::Array(list)) => list
            .iter()
            .enumerate()
            .map(|(index, entry)| {
                let at = path.key("sources").index(index);
                mapping(entry, &at)?;
                serde_json::from_value::<Source>(entry.clone())
                    .map_err(|e| Error::schema(&at, e.to_string()))
            })
            .collect::<Result<_, _>>()?,
        Some(other) => {
            return Err(Error::schema(
                &path.key("sources"),
                format!("must be a list, not {}", kind(other)),
            ));
        }
    };
    Ok(Settings {
        conventions,
        sources,
    })
}

fn check_metrics(value: Option<&Value>, path: &Path) -> Result<Vec<ActivityRule>, Error> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    let map = mapping(value, path)?;
    known(map, path, &["activity"])?;
    match map.get("activity") {
        Some(activity) => check_activity(activity, &path.key("activity")),
        None => Ok(Vec::new()),
    }
}

/// What `tracker` gives the typed config; every part is empty when `tracker` is absent.
pub(crate) struct Tracker {
    trust: Trust,
    kinds: Kinds,
    state: Option<StateSettings>,
    short_title: Option<FieldSource>,
    actions: ActionTable,
}

impl Default for Tracker {
    fn default() -> Self {
        Self {
            trust: Trust::default(),
            kinds: Kinds::issue_types([]),
            state: None,
            short_title: None,
            actions: ActionTable::default(),
        }
    }
}

pub(crate) fn check_tracker(
    value: &Value,
    path: &Path,
    roles: &[&dyn RoleDescriptor],
) -> Result<Tracker, Error> {
    let tracker = mapping(value, path)?;
    known(tracker, path, &TRACKER_KEYS)?;
    if let Some(kind) = tracker.get("kind") {
        string(kind, &path.key("kind"))?;
    }
    let kinds = match tracker.get("kinds") {
        Some(kinds) => check_kinds(kinds, &path.key("kinds"))?,
        None => Kinds::issue_types([]),
    };
    if let Some(components) = tracker.get("components") {
        check_components_block(components, &path.key("components"))?;
    }
    let state = match tracker.get("state") {
        Some(state) => check_tracker_value(state, &path.key("state"), true)?.1,
        None => None,
    };
    let mut short_title = None;
    for key in ["plan_verdict", "decomp_verdict", "short_title"] {
        if let Some(block) = tracker.get(key) {
            let (source, _) = check_tracker_value(block, &path.key(key), false)?;
            if key == "short_title" {
                short_title = Some(source);
            }
        }
    }
    if let Some(decision) = tracker.get("decision") {
        check_decision(decision, &path.key("decision"))?;
    }
    if let Some(fields) = tracker.get("fields") {
        check_fields(fields, &path.key("fields"), roles)?;
    }
    let trust = match tracker.get("ingest") {
        Some(ingest) => check_ingest_at(ingest, &path.key("ingest"), false)?.legacy(),
        None => Trust::default(),
    };
    let actions = match tracker.get("actions") {
        Some(actions) => check_actions(actions, &path.key("actions"))?,
        None => ActionTable::default(),
    };
    Ok(Tracker {
        trust,
        kinds,
        state,
        short_title,
        actions,
    })
}

/// `tracker.components`: the strings `source`, `label` and `field`, and `labels`, a mapping of
/// component names to non-empty label strings. Whether the template holds `{name}` once and
/// whether `labels` names declared components is for the users of the labels to check
/// ([`RepoConfig::component_labels`]).
fn check_components_block(value: &Value, path: &Path) -> Result<(), Error> {
    let map = mapping(value, path)?;
    known(map, path, &["source", "label", "field", "labels"])?;
    for (key, value) in map {
        let key_path = path.key(key);
        if key != "labels" {
            string(value, &key_path)?;
            continue;
        }
        for (name, label) in mapping(value, &key_path)? {
            if string(label, &key_path.key(name))?.is_empty() {
                return Err(Error::schema(&key_path.key(name), "must not be empty"));
            }
        }
    }
    Ok(())
}

/// `tracker.kinds`, built into a [`Kinds`]. A missing `source` reads as `issue_types`; a missing
/// kind entry leaves that kind unmapped. It also reads the optional `goal`, `idea` and
/// `decision` entries, held beside the work kinds.
pub(crate) fn check_kinds(value: &Value, path: &Path) -> Result<Kinds, Error> {
    let map = mapping(value, path)?;
    known(
        map,
        path,
        &[
            "source",
            "design",
            "plan",
            "implementation",
            "goal",
            "idea",
            "decision",
        ],
    )?;
    let labels = match map.get("source") {
        None => false,
        Some(source) => {
            let source_path = path.key("source");
            match string(source, &source_path)? {
                "issue_types" => false,
                "labels" => true,
                other => {
                    return Err(Error::schema(
                        &source_path,
                        format!("must be issue_types or labels, not {other}"),
                    ));
                }
            }
        }
    };
    let name_key = if labels { "label" } else { "issue_type" };
    let mut names = Vec::new();
    for (key, kind) in [
        ("design", IssueType::Design),
        ("plan", IssueType::Plan),
        ("implementation", IssueType::Implementation),
    ] {
        if let Some(name) = kind_entry(map, path, key, name_key)? {
            names.push((kind, name));
        }
    }
    let mut kinds = if labels {
        Kinds::labels(names)
    } else {
        Kinds::issue_types(names)
    };
    if let Some(goal) = kind_entry(map, path, "goal", name_key)? {
        kinds = kinds.with_goal(goal);
    }
    if let Some(idea) = kind_entry(map, path, "idea", name_key)? {
        kinds = kinds.with_idea(idea);
    }
    if let Some(decision) = kind_entry(map, path, "decision", name_key)? {
        kinds = kinds.with_decision(decision);
    }
    Ok(kinds)
}

/// The name in `tracker.kinds` entry `key`, `None` when the entry is absent. A present entry must
/// be a mapping holding only `name_key` as a string: another key is refused as unknown, and a
/// missing `name_key` as missing.
fn kind_entry(
    map: &Map<String, Value>,
    path: &Path,
    key: &str,
    name_key: &str,
) -> Result<Option<String>, Error> {
    let Some(entry) = map.get(key) else {
        return Ok(None);
    };
    let entry_path = path.key(key);
    let entry = mapping(entry, &entry_path)?;
    known(entry, &entry_path, &[name_key])?;
    let name_path = entry_path.key(name_key);
    let name = entry
        .get(name_key)
        .ok_or_else(|| Error::schema(&name_path, "is missing"))?;
    Ok(Some(string(name, &name_path)?.to_owned()))
}

/// An ingest block, built into an [`IntakeTrust`]. A `match` key is accepted and not read, so a
/// config that still holds one loads.
/// `trusted.permission` is allowed only when `permission` is true, and then reads as `write`
/// when absent; otherwise it is an unknown key, and the result's permission is `write` too.
fn check_ingest_at(value: &Value, path: &Path, permission: bool) -> Result<IntakeTrust, Error> {
    let map = mapping(value, path)?;
    known(map, path, &["trusted", "match"])?;
    let mut trust = IntakeTrust {
        permission: TrustPermission::Write,
        ..IntakeTrust::default()
    };
    if let Some(trusted) = map.get("trusted") {
        let trusted_path = path.key("trusted");
        let trusted = mapping(trusted, &trusted_path)?;
        let keys: &[&str] = if permission {
            &["labels", "permission", "authors"]
        } else {
            &["labels", "authors"]
        };
        known(trusted, &trusted_path, keys)?;
        trust.labels = optional_string_list(trusted.get("labels"), &trusted_path.key("labels"))?;
        trust.authors = optional_string_list(trusted.get("authors"), &trusted_path.key("authors"))?
            .into_iter()
            .map(Login)
            .collect();
        if let Some(value) = trusted.get("permission") {
            let found = value.as_str().and_then(|name| {
                TrustPermission::NAMES
                    .iter()
                    .find(|(known, _)| *known == name)
            });
            trust.permission = match found {
                Some((_, found)) => *found,
                None => {
                    let names = TrustPermission::NAMES.map(|(name, _)| name).join(", ");
                    return Err(Error::schema(
                        &trusted_path.key("permission"),
                        format!("must be one of {names}, not {value}"),
                    ));
                }
            };
        }
    }
    Ok(trust)
}

impl IntakeTrust {
    /// The legacy [`Trust`] of an ingest block checked without `permission`.
    fn legacy(self) -> Trust {
        Trust {
            labels: self.labels,
            authors: self.authors,
            ..Trust::default()
        }
    }
}

/// `ingest` of `trust.yaml`, at `path`, built into an [`IntakeTrust`]: `trusted.permission` is
/// one of `write`, `maintain`, `admin` and `none`, `write` when absent.
pub(crate) fn check_intake_trust(value: &Value, path: &Path) -> Result<IntakeTrust, Error> {
    check_ingest_at(value, path, true)
}

/// `tracker.actions`, built into an [`ActionTable`]: every action has a row, and no other key is
/// allowed. Each row holds `people` and `apps`, and the `merge` row may also hold
/// `required_checks`, the keeper check names that must succeed for a merge.
pub(crate) fn check_actions(value: &Value, path: &Path) -> Result<ActionTable, Error> {
    let map = mapping(value, path)?;
    let names = Action::NAMES.map(|(name, _)| name);
    known(map, path, &names)?;
    let mut table = ActionTable::default();
    for action in Action::ALL {
        let row_path = path.key(action.as_str());
        let row = map
            .get(action.as_str())
            .ok_or_else(|| Error::schema(&row_path, "is missing"))?;
        *table.get_mut(action) = check_action_row(action, row, &row_path)?;
    }
    Ok(table)
}

/// The parts of one action row at `path`: `people` and `apps`, both required, and
/// `required_checks`, optional; no other key.
struct RowParts<'a> {
    people: &'a Value,
    apps: &'a Value,
    required_checks: Option<&'a Value>,
}

/// The [`RowParts`] of one action row at `path`.
fn row_parts<'a>(value: &'a Value, path: &Path) -> Result<RowParts<'a>, Error> {
    let row = mapping(value, path)?;
    known(row, path, &["people", "apps", "required_checks"])?;
    let required = |key: &str| {
        row.get(key)
            .ok_or_else(|| Error::schema(&path.key(key), "is missing"))
    };
    Ok(RowParts {
        people: required("people")?,
        apps: required("apps")?,
        required_checks: row.get("required_checks"),
    })
}

/// `required_checks` of `action`'s row, at `path`: a list of non-empty check names, each listed
/// once, allowed only in the `merge` row; empty when absent.
fn check_required_checks(
    action: Action,
    value: Option<&Value>,
    path: &Path,
) -> Result<Vec<String>, Error> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    if action != Action::Merge {
        return Err(Error::schema(
            path,
            format!("only {} may require checks", Action::Merge.as_str()),
        ));
    }
    let names = string_list(value, path)?;
    for (index, name) in names.iter().enumerate() {
        if name.is_empty() {
            return Err(Error::schema(path, "a check name must not be empty"));
        }
        if names[..index].contains(name) {
            return Err(Error::schema(path, format!("{name:?} is listed twice")));
        }
    }
    Ok(names)
}

/// `people` of `action`'s row, at `path`: one of [`People::NAMES`], allowed in that row.
fn check_people(action: Action, value: &Value, path: &Path) -> Result<People, Error> {
    let people = value
        .as_str()
        .and_then(|name| People::NAMES.iter().find(|(known, _)| *known == name))
        .map(|(_, people)| *people)
        .ok_or_else(|| {
            let names = People::NAMES.map(|(name, _)| name).join(", ");
            Error::schema(path, format!("must be one of {names}, not {value}"))
        })?;
    if !people.allowed_in(action) {
        return Err(Error::schema(
            path,
            format!("{value} is not allowed for {}", action.as_str()),
        ));
    }
    Ok(people)
}

/// One `tracker.actions.<action>` row: `people` and `apps`, both required, and
/// `required_checks`, optional and only in the `merge` row.
fn check_action_row(action: Action, value: &Value, path: &Path) -> Result<ActionTrust, Error> {
    let parts = row_parts(value, path)?;
    let people = check_people(action, parts.people, &path.key("people"))?;
    let required_checks =
        check_required_checks(action, parts.required_checks, &path.key("required_checks"))?;

    let apps_path = path.key("apps");
    let apps = string_list(parts.apps, &apps_path)?;
    for (index, app) in apps.iter().enumerate() {
        if app.ends_with("[bot]") {
            return Err(Error::schema(
                &apps_path,
                format!("{app:?} must be an App slug, without [bot]"),
            ));
        }
        if !is_app_slug(app) {
            return Err(Error::schema(
                &apps_path,
                format!("{app:?} must be an App slug: lowercase letters, digits and hyphens"),
            ));
        }
        if apps[..index].contains(app) {
            return Err(Error::schema(
                &apps_path,
                format!("{app:?} is listed twice"),
            ));
        }
    }
    if action != Action::Merge && !apps.is_empty() {
        return Err(Error::schema(
            &apps_path,
            format!(
                "must be empty: only {} may trust an App",
                Action::Merge.as_str()
            ),
        ));
    }
    Ok(ActionTrust {
        people,
        apps,
        required_checks,
    })
}

/// One role-named actions block, `actions` of `settings.yaml` or of a repository settings
/// document (`document`), built into a [`RoleActionTable`]. In this order:
///
/// 1. a row whose action belongs in another document ([`Action::home`]) is
///    [`HomeError::Misplaced`], naming that home, the first such row in key order, the order
///    of the action names, whatever order the block is written in; any other key that is not
///    an action is `unknown key`;
/// 2. each row is optional, an absent row trusting no one, and a present row holds `people` and
///    `apps`, both required, and `required_checks`, optional and only in the `merge` row, and
///    no other key;
/// 3. `people` follows the rules of `tracker.actions`;
/// 4. each `apps` entry is an [`AppRole`] name, listed once;
/// 5. only `merge` may name an App, and only `keeper`.
pub(crate) fn check_role_actions(
    value: &Value,
    document: DocumentKind,
) -> Result<RoleActionTable, HomeError> {
    let path = Path::root().key("actions");
    let map = mapping(value, &path).map_err(HomeError::Schema)?;
    for name in map.keys() {
        match Action::from_name(name) {
            Some(action) if action.home() != document => {
                let key = format!("actions.{name}");
                return Err(HomeError::Misplaced {
                    found: document,
                    key: key.clone(),
                    home: action.home(),
                    home_key: key,
                });
            }
            Some(_) => {}
            None => {
                return Err(HomeError::Schema(Error::schema(
                    &path.key(name),
                    "unknown key",
                )));
            }
        }
    }
    let mut table = RoleActionTable::default();
    for (name, row) in map {
        let Some(action) = Action::from_name(name) else {
            continue;
        };
        let row_path = path.key(name);
        *table.get_mut(action) =
            check_role_row(action, row, &row_path).map_err(HomeError::Schema)?;
    }
    Ok(table)
}

/// One role-named `actions.<action>` row.
fn check_role_row(action: Action, value: &Value, path: &Path) -> Result<RoleActionTrust, Error> {
    let parts = row_parts(value, path)?;
    let people = check_people(action, parts.people, &path.key("people"))?;
    let required_checks =
        check_required_checks(action, parts.required_checks, &path.key("required_checks"))?;

    let apps_path = path.key("apps");
    let names = string_list(parts.apps, &apps_path)?;
    let mut apps: Vec<AppRole> = Vec::with_capacity(names.len());
    for name in &names {
        let role = AppRole::ALL
            .iter()
            .find(|role| role.as_str() == name)
            .copied()
            .ok_or_else(|| {
                let roles: Vec<&str> = AppRole::ALL.iter().map(|role| role.as_str()).collect();
                Error::schema(
                    &apps_path,
                    format!("{name:?} is not an App role: one of {}", roles.join(", ")),
                )
            })?;
        if apps.contains(&role) {
            return Err(Error::schema(
                &apps_path,
                format!("{name:?} is listed twice"),
            ));
        }
        apps.push(role);
    }
    let allowed = |role: &AppRole| action == Action::Merge && *role == AppRole::Keeper;
    if !apps.iter().all(allowed) {
        return Err(Error::schema(
            &apps_path,
            format!(
                "only {} may name an App, and only {}",
                Action::Merge.as_str(),
                AppRole::Keeper.as_str()
            ),
        ));
    }
    Ok(RoleActionTrust {
        people,
        apps,
        required_checks,
    })
}

/// Whether `app` is a GitHub App slug: non-empty, lowercase ASCII letters, digits and hyphens.
fn is_app_slug(app: &str) -> bool {
    !app.is_empty()
        && app
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-')
}

/// `tracker.state` (`with_status`), `tracker.plan_verdict`, `tracker.decomp_verdict` or
/// `tracker.short_title`, checked as `msw-state.py` `settings` checks it. Fields are named only:
/// their ids are resolved per account, so a `field_id` key is unknown here.
///
/// Every block gives its [`FieldSource`]. `tracker.state` also takes `options`, and is built into
/// [`StateSettings`]; the other blocks give `None` for it.
fn check_tracker_value(
    value: &Value,
    path: &Path,
    with_status: bool,
) -> Result<(FieldSource, Option<StateSettings>), Error> {
    let block = mapping(value, path)?;
    let keys: &[&str] = if with_status {
        &["source", "field", "label", "status", "options"]
    } else {
        &["source", "field", "label"]
    };
    known(block, path, keys)?;
    let (source, status) = check_location(block, path, with_status)?;
    let Some(status) = status else {
        return Ok((source, None));
    };
    let options = check_options(block.get("options"), &path.key("options"))?;
    Ok((
        source.clone(),
        Some(StateSettings {
            source,
            status,
            options,
        }),
    ))
}

/// The location keys of a tracker value block at `path`: `source`, `field` and `label`, built
/// into its [`FieldSource`], and, `with_status`, `status`. The block's other keys are not read.
pub(crate) fn check_location(
    block: &Map<String, Value>,
    path: &Path,
    with_status: bool,
) -> Result<(FieldSource, Option<StatusMode>), Error> {
    let one_of = |key: &str, allowed: [&str; 2]| match block.get(key) {
        Some(Value::String(value)) if allowed.contains(&value.as_str()) => Ok(value.as_str()),
        other => Err(Error::schema(
            &path.key(key),
            format!(
                "must be {} or {}, not {}",
                allowed[0],
                allowed[1],
                other.unwrap_or(&Value::Null)
            ),
        )),
    };
    let field = if one_of("source", ["field", "labels"])? == "field" {
        match block.get("field") {
            Some(Value::String(field)) if !field.trim().is_empty() => Some(field),
            _ => return Err(Error::schema(&path.key("field"), "must be a field name")),
        }
    } else {
        None
    };
    let label = match block.get("label") {
        Some(Value::String(label)) if LabelPattern::new(label).is_some() => label,
        _ => {
            return Err(Error::schema(
                &path.key("label"),
                format!("must hold {OPTION} exactly once"),
            ));
        }
    };
    let source = match field {
        Some(name) => FieldSource::Field { name: name.clone() },
        None => FieldSource::Labels {
            label: label.clone(),
        },
    };
    if !with_status {
        return Ok((source, None));
    }
    let status = match one_of("status", ["issue_status", "off"])? {
        "issue_status" => StatusMode::IssueStatus,
        _ => StatusMode::Off,
    };
    Ok((source, Some(status)))
}

/// A tracker mapping's sections at `path`, the keys of `mappings/<mapping-name>.yaml` at its
/// root. They are checked as [`check_tracker`] checks a `tracker` block, except that `state` also
/// takes the state-section form of design §6.1: the location keys beside `states` and `extra`
/// ([`check_state_section`]). That form refuses `options` beside it, as a block holding both
/// forms, and any other key as `unknown key`.
pub(crate) fn check_mapping(
    value: &Value,
    path: &Path,
    roles: &[&dyn RoleDescriptor],
) -> Result<(), Error> {
    let map = mapping(value, path)?;
    let section = match map.get("state") {
        Some(Value::Object(state))
            if state.contains_key("states") || state.contains_key("extra") =>
        {
            state
        }
        _ => return check_tracker(value, path, roles).map(|_| ()),
    };
    let mut rest = map.clone();
    rest.remove("state");
    check_tracker(&Value::Object(rest), path, roles)?;
    let state_path = path.key("state");
    if section.contains_key("options") {
        return Err(Error::schema(
            &state_path,
            "holds both forms: options beside states or extra",
        ));
    }
    known(
        section,
        &state_path,
        &["source", "field", "label", "status", "states", "extra"],
    )?;
    check_location(section, &state_path, true)?;
    check_state_section(&map["state"], &state_path)?;
    Ok(())
}

/// `tracker.fields`: each `<role>` entry is checked through the registered descriptor of that
/// name, so the check holds no rule for one role only.
fn check_fields(value: &Value, path: &Path, roles: &[&dyn RoleDescriptor]) -> Result<(), Error> {
    for (name, entry) in mapping(value, path)? {
        let role_path = path.key(name);
        let Some(role) = roles.iter().find(|role| role.name() == name) else {
            let known: Vec<&str> = roles.iter().map(|role| role.name()).collect();
            return Err(Error::schema(
                &role_path,
                format!(
                    "is not a registered role; the roles are {}",
                    known.join(", ")
                ),
            ));
        };
        if let Some(spec) = field_spec(entry, &role_path)? {
            role.check(spec)
                .map_err(|error| field_map_error(&error, &role_path))?;
        }
    }
    Ok(())
}

/// One `tracker.fields.<role>` entry, `None` for `source: off`, whose keys are still checked.
pub(crate) fn field_spec(value: &Value, path: &Path) -> Result<Option<FieldMapSpec>, Error> {
    let entry = mapping(value, path)?;
    known(
        entry,
        path,
        &["source", "field", "label", "default", "options"],
    )?;
    let source_path = path.key("source");
    let source = match entry.get("source") {
        Some(Value::String(source)) if ["field", "labels", "off"].contains(&source.as_str()) => {
            source.as_str()
        }
        other => {
            return Err(Error::schema(
                &source_path,
                format!(
                    "must be field, labels or off, not {}",
                    other.unwrap_or(&Value::Null)
                ),
            ));
        }
    };
    let field_path = path.key("field");
    let field = entry
        .get("field")
        .map(|field| string(field, &field_path))
        .transpose()?;
    let label_path = path.key("label");
    let label = match entry.get("label") {
        None => None,
        Some(label) => match string(label, &label_path)? {
            label if LabelPattern::new(label).is_some() => Some(label),
            _ => {
                return Err(Error::schema(
                    &label_path,
                    format!("must hold {OPTION} exactly once"),
                ));
            }
        },
    };
    let default_path = path.key("default");
    let default = entry
        .get("default")
        .map(|default| string(default, &default_path))
        .transpose()?;
    let options_path = path.key("options");
    let options = entry
        .get("options")
        .map(|options| option_specs(options, &options_path))
        .transpose()?;

    let source = match source {
        "off" => return Ok(None),
        "field" => match field {
            Some(name) if !name.trim().is_empty() => SourceSpec::Field {
                name: name.to_owned(),
            },
            _ => return Err(Error::schema(&field_path, "must be a field name")),
        },
        _ => match label {
            Some(label) => SourceSpec::Labels {
                label: label.to_owned(),
            },
            None => return Err(Error::schema(&label_path, "is missing")),
        },
    };
    let default = default.ok_or_else(|| Error::schema(&default_path, "is missing"))?;
    let options = options.ok_or_else(|| Error::schema(&options_path, "is missing"))?;
    Ok(Some(FieldMapSpec {
        source,
        default: default.to_owned(),
        options,
    }))
}

/// The placeholder a field label holds once.
const OPTION: &str = mintswarm_domain::field::OPTION;

/// `tracker.fields.<role>.options`: option names mapped to `range`, `write` and `reads_as`.
fn option_specs(value: &Value, path: &Path) -> Result<Vec<OptionSpec>, Error> {
    let mut options = Vec::new();
    for (name, option) in mapping(value, path)? {
        let option_path = path.key(name);
        let map = mapping(option, &option_path)?;
        known(map, &option_path, &["range", "write", "reads_as"])?;
        let range_path = option_path.key("range");
        let range = match map.get("range") {
            Some(range) => string(range, &range_path)?.to_owned(),
            None => return Err(Error::schema(&range_path, "is missing")),
        };
        let write = match map.get("write") {
            None => true,
            Some(Value::Bool(write)) => *write,
            Some(other) => {
                return Err(Error::schema(
                    &option_path.key("write"),
                    format!("must be a bool, not {}", kind(other)),
                ));
            }
        };
        let reads_as = map
            .get("reads_as")
            .map(|reads_as| string(reads_as, &option_path.key("reads_as")).map(str::to_owned))
            .transpose()?;
        options.push(OptionSpec {
            name: name.clone(),
            range,
            write,
            reads_as,
        });
    }
    Ok(options)
}

/// A broken invariant as a schema error at the key it concerns under `role`.
fn field_map_error(error: &FieldMapError, role: &Path) -> Error {
    let options = role.key("options");
    let path = match error {
        FieldMapError::UnknownDefault { .. } => role.key("default"),
        FieldMapError::LabelPattern { .. } => role.key("label"),
        FieldMapError::NoOptions | FieldMapError::Uncovered { .. } => options,
        FieldMapError::DuplicateOption { option }
        | FieldMapError::BadRange { option, .. }
        | FieldMapError::UnknownReadsAs { option, .. }
        | FieldMapError::ReadsAsOutsideRange { option, .. } => options.key(option),
        FieldMapError::Overlap { second, .. } => options.key(second),
    };
    Error::schema(&path, error.to_string())
}

/// The components, checked as `validate_config` checks them and parsed.
fn check_components(
    value: Option<&Value>,
    path: &Path,
) -> Result<BTreeMap<String, Component>, Error> {
    let components = match value {
        Some(value) => mapping(value, path)?,
        None => return Err(Error::schema(path, "is missing")),
    };
    let mut parsed = BTreeMap::new();
    for (name, spec) in components {
        let spec_path = path.key(name);
        let map = mapping(spec, &spec_path)?;
        known(map, &spec_path, &COMPONENT_KEYS)?;
        if let Some(description) = map.get("description") {
            string(description, &spec_path.key("description"))?;
        }
        let paths = optional_string_list(map.get("paths"), &spec_path.key("paths"))?;
        if let Some(reviewers) = map.get("reviewers") {
            string_list(reviewers, &spec_path.key("reviewers"))?;
        }
        let profile = check_profile(map, &spec_path)?;
        parsed.insert(name.clone(), Component { paths, profile });
    }
    Ok(parsed)
}

/// A component's `system` and `domain`, decoded as [`Profile`].
fn check_profile(map: &Map<String, Value>, path: &Path) -> Result<Profile, Error> {
    let mut profile = Map::new();
    for key in ["system", "domain"] {
        if let Some(value) = map.get(key) {
            if key == "system" {
                // A struct deserialises from a list too, field by field: require the mapping.
                mapping(value, &path.key(key))?;
            }
            profile.insert(key.to_owned(), value.clone());
        }
    }
    serde_json::from_value(Value::Object(profile)).map_err(|e| Error::schema(path, e.to_string()))
}

/// The `pipeline` keys, each a shared key or a stage: the stage blocks by stage, a null block
/// reading as `empty`, with each block's keys checked against [`block_keys`].
fn check_pipeline_keys<'a>(
    pipeline: &'a Map<String, Value>,
    path: &Path,
    empty: &'a Map<String, Value>,
) -> Result<BTreeMap<Stage, &'a Map<String, Value>>, Error> {
    let mut blocks = BTreeMap::new();
    for (key, value) in pipeline {
        if SHARED_KEYS.contains(&key.as_str()) {
            continue;
        }
        let block_path = path.key(key);
        let Some(stage) = Stage::from_name(key) else {
            return Err(Error::schema(&block_path, "unknown key"));
        };
        let block = match value {
            Value::Null => empty,
            value => mapping(value, &block_path)?,
        };
        known(block, &block_path, block_keys(stage))?;
        blocks.insert(stage, block);
    }
    Ok(blocks)
}

/// `pipeline.agent` and each block's `agent`, the strings of an agent choice.
fn check_agents(
    pipeline: &Map<String, Value>,
    path: &Path,
    blocks: &BTreeMap<Stage, &Map<String, Value>>,
) -> Result<(), Error> {
    if let Some(default) = pipeline.get("agent") {
        strings_only(default, &path.key("agent"), &AGENT_KEYS, &[])?;
    }
    for (stage, block) in blocks {
        if let Some(agent) = block.get("agent") {
            strings_only(
                agent,
                &path.key(stage.name()).key("agent"),
                &AGENT_KEYS,
                &[],
            )?;
        }
    }
    Ok(())
}

fn mode(value: Option<&Value>, path: &Path) -> Result<Mode, Error> {
    let name = value.and_then(Value::as_str);
    if let Some(mode) = name.and_then(|name| Mode::ALL.into_iter().find(|mode| mode.name() == name))
    {
        return Ok(mode);
    }
    let names = Mode::ALL.map(Mode::name).join(", ");
    let found = value.map_or_else(|| "absent".to_owned(), Value::to_string);
    let renamed = name.and_then(|name| Mode::RENAMED.iter().find(|(old, _)| *old == name));
    Err(Error::schema(
        path,
        match renamed {
            Some((old, new)) => format!(
                "must be one of {names}, not {found}; {old} is now {}",
                new.name()
            ),
            None => format!("must be one of {names}, not {found}"),
        },
    ))
}

/// A memory mode, one of [`MemoryMode::ALL`]'s names.
fn memory_mode(value: Option<&Value>, path: &Path) -> Result<MemoryMode, Error> {
    let name = value.and_then(Value::as_str);
    if let Some(mode) =
        name.and_then(|name| MemoryMode::ALL.into_iter().find(|mode| mode.name() == name))
    {
        return Ok(mode);
    }
    let names = MemoryMode::ALL.map(MemoryMode::name).join(", ");
    let found = value.map_or_else(|| "absent".to_owned(), Value::to_string);
    Err(Error::schema(
        path,
        format!("must be one of {names}, not {found}"),
    ))
}

/// `approval`, absent or null reading as empty: each knob, named by the pipeline name rule,
/// holds exactly `mode`, an approval mode, and `threshold`, an integer from 0 to 100; the knob
/// [`MEMORY_KNOB`]'s mode is a memory mode, and it is returned typed as well.
fn check_approval(
    value: Option<&Value>,
    path: &Path,
) -> Result<(BTreeMap<String, ApprovalKnob>, Option<MemoryKnob>), Error> {
    let mut checked = BTreeMap::new();
    let mut memory = None;
    let knobs = match value {
        None | Some(Value::Null) => return Ok((checked, memory)),
        Some(value) => mapping(value, path)?,
    };
    for (knob, entry) in knobs {
        let knob_path = path.key(knob);
        if let Err(error) = Name::parse(knob) {
            return Err(Error::schema(&knob_path, error.reason));
        }
        let entry = mapping(entry, &knob_path)?;
        known(entry, &knob_path, &["mode", "threshold"])?;
        let mode_path = knob_path.key("mode");
        let memory_mode = if knob == MEMORY_KNOB {
            Some(memory_mode(entry.get("mode"), &mode_path)?)
        } else {
            None
        };
        let mode = match memory_mode {
            Some(memory_mode) => Mode::from(memory_mode),
            None => mode(entry.get("mode"), &mode_path)?,
        };
        let threshold_path = knob_path.key("threshold");
        let threshold = entry
            .get("threshold")
            .ok_or_else(|| Error::schema(&threshold_path, "is missing"))?;
        let threshold = bounded(threshold, &threshold_path, 0, Some(100))?;
        checked.insert(knob.clone(), ApprovalKnob { mode, threshold });
        if let Some(mode) = memory_mode {
            memory = Some(MemoryKnob { mode, threshold });
        }
    }
    Ok((checked, memory))
}

/// A list of distinct non-empty strings, absent or null reading as empty.
fn distinct_strings(value: Option<&Value>, path: &Path) -> Result<Vec<String>, Error> {
    let items = optional_string_list(value, path)?;
    for (index, item) in items.iter().enumerate() {
        if item.trim().is_empty() {
            return Err(Error::schema(path, "must not hold an empty string"));
        }
        if items[..index].contains(item) {
            return Err(Error::schema(path, format!("holds '{item}' twice")));
        }
    }
    Ok(items)
}

/// `pipeline.plan.approval`, at `path`, from the `plan` block when there is one.
fn check_plan_approval_at(
    plan: Option<&Map<String, Value>>,
    path: &Path,
) -> Result<PlanApproval, Error> {
    let approval = match plan.and_then(|plan| plan.get("approval")) {
        Some(value) => mapping(value, path)?,
        None => return Err(Error::schema(path, "is missing")),
    };
    known(approval, path, &["mode", "min_confidence"])?;
    let mode = mode(approval.get("mode"), &path.key("mode"))?;
    let min_confidence = match approval.get("min_confidence") {
        None => MIN_CONFIDENCE,
        Some(value) => bounded(
            value,
            &path.key("min_confidence"),
            MIN_CONFIDENCE,
            Some(100),
        )?,
    };
    Ok(PlanApproval {
        mode,
        min_confidence,
    })
}

/// `pipeline.landing`, at `path`, whose keys [`check_pipeline_keys`] has checked.
fn check_landing_at(landing: Option<&Map<String, Value>>, path: &Path) -> Result<Landing, Error> {
    let Some(landing) = landing else {
        return Err(Error::schema(path, "is missing"));
    };
    let mode = mode(landing.get("mode"), &path.key("mode"))?;

    let footprint_path = path.key("footprint");
    let footprint = match landing.get("footprint") {
        Some(Value::Object(footprint)) => footprint,
        _ => {
            return Err(Error::schema(
                &footprint_path,
                "is missing or not a mapping",
            ));
        }
    };
    known(footprint, &footprint_path, &["lines_factor"])?;
    let factor_path = footprint_path.key("lines_factor");
    let lines_factor = match footprint.get("lines_factor") {
        Some(Value::Number(number)) => number.as_f64().filter(|f| f.is_finite() && *f >= 1.0),
        Some(_) => None,
        None => return Err(Error::schema(&factor_path, "is missing")),
    }
    .ok_or_else(|| Error::schema(&factor_path, "must be a number of 1 or more"))?;

    let min_confidence = match landing.get("min_confidence") {
        None => LANDING_MIN_CONFIDENCE,
        Some(value) => bounded(
            value,
            &path.key("min_confidence"),
            MIN_CONFIDENCE,
            Some(100),
        )?,
    };
    let waived_hard_triggers = distinct_strings(
        landing.get("waived_hard_triggers"),
        &path.key("waived_hard_triggers"),
    )?;
    let protected_paths =
        distinct_strings(landing.get("protected_paths"), &path.key("protected_paths"))?;
    Ok(Landing {
        mode,
        lines_factor,
        min_confidence,
        waived_hard_triggers,
        protected_paths,
    })
}

/// `pipeline.review.dependencies`, from the `review` block at `path` when there is one.
fn check_dependencies(
    review: Option<&Map<String, Value>>,
    path: &Path,
) -> Result<DependencyReview, Error> {
    match review.and_then(|review| review.get("dependencies")) {
        None | Some(Value::Null) => Ok(DependencyReview::Off),
        Some(Value::String(value)) if value == "off" => Ok(DependencyReview::Off),
        Some(Value::String(value)) if value == "agent" => Ok(DependencyReview::Agent),
        Some(value) => Err(Error::schema(
            &path.key("dependencies"),
            format!("must be agent or off, not {value}"),
        )),
    }
}

/// `pipeline.reviewers`, `pipeline.clear` and the review caps, each read from the block that
/// `block` gives for its stage.
fn check_review_at<'a>(
    pipeline: &Map<String, Value>,
    pipeline_path: &Path,
    block: impl Fn(Stage) -> Option<&'a Map<String, Value>>,
) -> Result<(ReviewCaps, ReviewClear), Error> {
    if let Some(reviewers) = pipeline.get("reviewers") {
        string_list(reviewers, &pipeline_path.key("reviewers"))?;
    }
    let clear = match pipeline.get("clear") {
        None | Some(Value::Null) => ReviewClear::Major,
        Some(value) => value
            .as_str()
            .and_then(|name| {
                REVIEW_CLEAR_NAMES
                    .iter()
                    .find(|(known, _)| *known == name)
                    .map(|(_, clear)| *clear)
            })
            .ok_or_else(|| {
                Error::schema(
                    &pipeline_path.key("clear"),
                    format!("must be blocker, major, minor or nit, not {value}"),
                )
            })?,
    };
    let cap = |stage: Stage| {
        let path = pipeline_path.key(stage.name()).key("max_rounds");
        let Some(value) = block(stage).and_then(|block| block.get("max_rounds")) else {
            return Err(Error::schema(&path, "is missing"));
        };
        let cap = bounded(value, &path, 1, Some(u64::from(u32::MAX)))?;
        Ok(u32::try_from(cap).unwrap_or(u32::MAX))
    };
    let caps = ReviewCaps {
        plan: cap(Stage::PlanReview)?,
        design: cap(Stage::DesignReview)?,
        decomposition: cap(Stage::DecompositionReview)?,
        code: cap(Stage::Review)?,
    };
    Ok((caps, clear))
}

/// `pipeline.retries` at `path`: a mapping of only `max_attempts`, an integer of 1 or more, and
/// `backoff_seconds`, a non-negative integer. Absent or null, and each key it lacks, fall back to
/// [`Retries::default`].
fn check_retries(value: Option<&Value>, path: &Path) -> Result<Retries, Error> {
    let mut retries = Retries::default();
    let Some(value) = value.filter(|value| !value.is_null()) else {
        return Ok(retries);
    };
    let map = mapping(value, path)?;
    known(map, path, &["max_attempts", "backoff_seconds"])?;
    if let Some(value) = map.get("max_attempts") {
        let max = bounded(
            value,
            &path.key("max_attempts"),
            1,
            Some(u64::from(u32::MAX)),
        )?;
        retries.max_attempts = u32::try_from(max).unwrap_or(u32::MAX);
    }
    if let Some(value) = map.get("backoff_seconds") {
        retries.backoff_seconds = bounded(value, &path.key("backoff_seconds"), 0, None)?;
    }
    Ok(retries)
}

/// What `check_gates` reads from `pipeline.gates`.
struct Gates {
    summary: GatesSummary,
    formatters: Vec<Formatter>,
    run: Vec<RunGate>,
    run_all: Vec<String>,
    crate_inputs: BTreeMap<String, Vec<String>>,
    toolchain: Vec<String>,
}

/// `pipeline.gates`, at `path`, whose keys [`check_pipeline_keys`] has checked; absent reads
/// as empty.
fn check_gates(gates: Option<&Map<String, Value>>, path: &Path) -> Result<Gates, Error> {
    let Some(gates) = gates else {
        return Ok(Gates {
            summary: GatesSummary::Off,
            formatters: Vec::new(),
            run: Vec::new(),
            run_all: Vec::new(),
            crate_inputs: BTreeMap::new(),
            toolchain: Vec::new(),
        });
    };
    match gates.get("tests") {
        None | Some(Value::Null) => {}
        Some(value) => {
            string(value, &path.key("tests"))?;
        }
    }
    let run_path = path.key("run");
    let run = match gates.get("run") {
        None | Some(Value::Null) => &[][..],
        Some(Value::Array(run)) => run.as_slice(),
        Some(value) => {
            return Err(Error::schema(
                &run_path,
                format!("must be a list, not {}", kind(value)),
            ));
        }
    };
    if matches!(gates.get("run"), Some(Value::Array(entries)) if entries.is_empty()) {
        return Err(Error::schema(&run_path, "must hold at least one gate"));
    }
    let mut checked: Vec<RunGate> = Vec::with_capacity(run.len());
    for (index, gate) in run.iter().enumerate() {
        let gate = check_gate(gate, &run_path, index, &checked)?;
        checked.push(gate);
    }
    if !checked.is_empty()
        && checked
            .iter()
            .all(|gate| gate.paths.is_some() || gate.crates.is_some())
    {
        return Err(Error::schema(
            &run_path,
            "needs at least one entry without paths or crates, so that a change always selects a gate",
        ));
    }
    let run_all = match gates.get("run_all") {
        None | Some(Value::Null) => Vec::new(),
        Some(value) => glob_list(value, &path.key("run_all"), true)?,
    };
    let crate_inputs = check_crate_inputs(gates.get("crate_inputs"), &path.key("crate_inputs"))?;
    let toolchain = check_toolchain(gates.get("toolchain"), &path.key("toolchain"))?;
    if let Some(report) = gates.get("report") {
        check_report_at(report, &path.key("report"))?;
    }
    let gate_names: Vec<&str> = checked.iter().map(|gate| gate.name.as_str()).collect();
    let formatters = check_formatters(gates.get("format"), &path.key("format"), Some(&gate_names))?;
    let summary = match gates.get("summary") {
        None | Some(Value::Null) => GatesSummary::Off,
        Some(Value::String(value)) if value == "off" => GatesSummary::Off,
        Some(Value::String(value)) if value == "agent" => GatesSummary::Agent,
        Some(value) => {
            return Err(Error::schema(
                &path.key("summary"),
                format!("must be agent or off, not {value}"),
            ));
        }
    };
    Ok(Gates {
        summary,
        formatters,
        run: checked,
        run_all,
        crate_inputs,
        toolchain,
    })
}

/// `pipeline.gates.toolchain`, absent or null reading as empty: the list of non-empty probe
/// commands whose output enters every gate key.
fn check_toolchain(value: Option<&Value>, path: &Path) -> Result<Vec<String>, Error> {
    let error = || Error::schema(path, "must be a list of non-empty strings");
    match value {
        None | Some(Value::Null) => Ok(Vec::new()),
        Some(Value::Array(commands)) => commands
            .iter()
            .map(|command| match command {
                Value::String(command) if !command.is_empty() => Ok(command.clone()),
                _ => Err(error()),
            })
            .collect(),
        Some(_) => Err(error()),
    }
}

/// `pipeline.gates.crate_inputs`, absent or null reading as empty: a mapping from a crate name
/// to the non-empty list of globs over the build inputs Cargo cannot see.
fn check_crate_inputs(
    value: Option<&Value>,
    path: &Path,
) -> Result<BTreeMap<String, Vec<String>>, Error> {
    let map = match value {
        None | Some(Value::Null) => return Ok(BTreeMap::new()),
        Some(Value::Object(map)) => map,
        Some(_) => {
            return Err(Error::schema(
                path,
                "must be a mapping from crate names to lists of globs",
            ));
        }
    };
    let mut inputs = BTreeMap::new();
    for (name, globs) in map {
        if name.trim().is_empty() {
            return Err(Error::schema(path, "must not have an empty crate name"));
        }
        inputs.insert(name.clone(), glob_list(globs, &path.key(name), false)?);
    }
    Ok(inputs)
}

/// `pipeline.gates.format` of the document `document` alone, checked as the full load checks its
/// entries except that the `gate` of an entry is not matched against `pipeline.gates.run`, which
/// is not read: the root must be a mapping, a `pipeline` or `pipeline.gates` that is present and
/// not null must be a mapping, and an absent or null `pipeline`, `pipeline.gates` or
/// `pipeline.gates.format` reads as no formatters.
pub(crate) fn check_format_section(document: &Value) -> Result<Vec<Formatter>, Error> {
    let root = Path::root();
    let mut parent = mapping(document, &root)?;
    let mut path = root;
    for key in ["pipeline", "gates"] {
        path = path.key(key);
        parent = match parent.get(key) {
            None | Some(Value::Null) => return Ok(Vec::new()),
            Some(value) => mapping(value, &path)?,
        };
    }
    check_formatters(parent.get("format"), &path.key("format"), None)
}

/// `pipeline.gates.format`, absent or null reading as empty, each entry naming one of `gates`,
/// the `pipeline.gates.run` names, when they are given.
fn check_formatters(
    value: Option<&Value>,
    path: &Path,
    gates: Option<&[&str]>,
) -> Result<Vec<Formatter>, Error> {
    let entries = match value {
        None | Some(Value::Null) => return Ok(Vec::new()),
        Some(Value::Array(entries)) => entries,
        Some(value) => {
            return Err(Error::schema(
                path,
                format!("must be a list, not {}", kind(value)),
            ));
        }
    };
    let mut formatters: Vec<Formatter> = Vec::with_capacity(entries.len());
    for (index, entry) in entries.iter().enumerate() {
        let formatter = check_formatter(entry, path, index, &formatters, gates)?;
        formatters.push(formatter);
    }
    Ok(formatters)
}

fn check_formatter(
    entry: &Value,
    list: &Path,
    index: usize,
    earlier: &[Formatter],
    gates: Option<&[&str]>,
) -> Result<Formatter, Error> {
    let path = &list.index(index);
    let map = mapping(entry, path)?;
    known(map, path, &["name", "command", "paths", "gate"])?;
    let required = |key: &str| {
        map.get(key)
            .ok_or_else(|| Error::schema(&path.key(key), "is missing"))
    };

    let name_path = path.key("name");
    let name = match required("name")? {
        Value::String(name) if !name.trim().is_empty() => name.clone(),
        _ => return Err(Error::schema(&name_path, "must be a non-empty string")),
    };
    if let Some(other) = earlier.iter().position(|f| f.name == name) {
        return Err(Error::schema(
            &name_path,
            format!("{name} is already the name of {}", list.index(other)),
        ));
    }

    let command_path = path.key("command");
    let command = match required("command")? {
        Value::String(command) if !command.trim().is_empty() => command.clone(),
        _ => return Err(Error::schema(&command_path, "must be a non-empty string")),
    };
    shlex_split(&command)
        .map(|_| ())
        .map_err(|problem| Error::schema(&command_path, format!("does not split: {problem}")))?;

    let paths = glob_list(
        map.get("paths").unwrap_or(&Value::Null),
        &path.key("paths"),
        false,
    )?;

    let gate_path = path.key("gate");
    let gate = string(required("gate")?, &gate_path)?.to_owned();
    if gates.is_some_and(|gates| !gates.contains(&gate.as_str())) {
        return Err(Error::schema(
            &gate_path,
            format!("formatter {name} names gate {gate}, which is no pipeline.gates.run entry"),
        ));
    }

    Ok(Formatter {
        name,
        command,
        paths,
        gate,
    })
}

/// A list of non-empty glob strings, as `pipeline.gates.format[].paths`,
/// `pipeline.gates.run[].paths` and `pipeline.gates.run_all` hold; an empty list is refused
/// unless `allow_empty` is set.
fn glob_list(value: &Value, path: &Path, allow_empty: bool) -> Result<Vec<String>, Error> {
    let error = || {
        let message = if allow_empty {
            "must be a list of non-empty strings"
        } else {
            "must be a non-empty list of non-empty strings"
        };
        Error::schema(path, message)
    };
    value
        .as_array()
        .filter(|globs| allow_empty || !globs.is_empty())
        .ok_or_else(error)?
        .iter()
        .map(|glob| match glob {
            Value::String(glob) if !glob.is_empty() => Ok(glob.clone()),
            _ => Err(error()),
        })
        .collect()
}

/// One `pipeline.gates.run` entry, `earlier` holding the entries before it.
fn check_gate(
    gate: &Value,
    list: &Path,
    index: usize,
    earlier: &[RunGate],
) -> Result<RunGate, Error> {
    let path = &list.index(index);
    let map = gate
        .as_object()
        .ok_or_else(|| Error::schema(path, "must be a mapping with a command string"))?;
    known(
        map,
        path,
        &["name", "command", "timeout", "paths", "crates", "cache"],
    )?;
    let required = |key: &str| {
        map.get(key)
            .ok_or_else(|| Error::schema(&path.key(key), "is missing"))
    };

    let name_path = path.key("name");
    let name = match required("name")? {
        Value::String(name) if !name.trim().is_empty() => name.clone(),
        _ => return Err(Error::schema(&name_path, "must be a non-empty string")),
    };
    if name == "gates-matrix" {
        return Err(Error::schema(
            &name_path,
            "gates-matrix is reserved for the CI job that reads pipeline.gates.run",
        ));
    }
    if name == "gates" {
        return Err(Error::schema(
            &name_path,
            "gates is reserved for the CI job that stands for the whole run",
        ));
    }
    if let Some(other) = earlier.iter().position(|gate| gate.name == name) {
        return Err(Error::schema(
            &name_path,
            format!("{name} is already the name of {}", list.index(other)),
        ));
    }

    let command_path = path.key("command");
    let command = match required("command")? {
        Value::String(command) if !command.trim().is_empty() => command.clone(),
        _ => return Err(Error::schema(&command_path, "must be a non-empty string")),
    };
    shlex_split(&command)
        .map(|_| ())
        .map_err(|problem| Error::schema(&command_path, format!("does not split: {problem}")))?;

    let timeout = match map.get("timeout") {
        Some(timeout) => bounded(timeout, &path.key("timeout"), 1, None)?,
        None => DEFAULT_GATE_TIMEOUT_S,
    };
    let paths = match map.get("paths") {
        None => None,
        Some(value) => Some(glob_list(value, &path.key("paths"), false)?),
    };
    let crates = match map.get("crates") {
        None => None,
        Some(value) => Some(check_crates(value, &path.key("crates"))?),
    };
    check_placeholders(&command, crates.as_ref(), &command_path)?;
    let cache = match map.get("cache") {
        None => true,
        Some(Value::Bool(cache)) => *cache,
        Some(_) => return Err(Error::schema(&path.key("cache"), "must be true or false")),
    };

    Ok(RunGate {
        name,
        command,
        timeout,
        paths,
        crates,
        cache,
    })
}

/// `pipeline.gates.run[].crates`: `workspace`, or a non-empty list of distinct non-empty names.
fn check_crates(value: &Value, path: &Path) -> Result<Crates, Error> {
    let names = match value {
        Value::String(word) if word == "workspace" => return Ok(Crates::Workspace),
        Value::Array(names) if !names.is_empty() => names,
        _ => {
            return Err(Error::schema(
                path,
                "must be workspace or a non-empty list of crate names",
            ));
        }
    };
    let mut list: Vec<String> = Vec::with_capacity(names.len());
    for (index, name) in names.iter().enumerate() {
        let name = match name {
            Value::String(name) if !name.trim().is_empty() => name.clone(),
            _ => {
                return Err(Error::schema(
                    &path.index(index),
                    "must be a non-empty string",
                ));
            }
        };
        if let Some(other) = list.iter().position(|earlier| *earlier == name) {
            return Err(Error::schema(
                &path.index(index),
                format!("{name} is already listed at {}", path.index(other)),
            ));
        }
        list.push(name);
    }
    Ok(Crates::List(list))
}

/// A `crates: workspace` command holds exactly one kind of placeholder, and any other command
/// holds none.
fn check_placeholders(command: &str, crates: Option<&Crates>, path: &Path) -> Result<(), Error> {
    let packages = command.contains(PACKAGES);
    let lib_packages = command.contains(LIB_PACKAGES);
    match crates {
        Some(Crates::Workspace) if !packages && !lib_packages => Err(Error::schema(
            path,
            "a crates: workspace command must hold {packages} or {lib_packages}",
        )),
        Some(Crates::Workspace) if packages && lib_packages => Err(Error::schema(
            path,
            "a crates: workspace command must hold only one of {packages} and {lib_packages}",
        )),
        Some(Crates::Workspace) => Ok(()),
        _ if packages || lib_packages => Err(Error::schema(
            path,
            "only a crates: workspace command may hold {packages} or {lib_packages}",
        )),
        _ => Ok(()),
    }
}

/// A format name: `[a-z0-9][a-z0-9-]*`.
fn format_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    bytes
        .next()
        .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

fn check_report_at(value: &Value, path: &Path) -> Result<(), Error> {
    let report = match value {
        Value::Null => return Ok(()),
        value => mapping(value, path)?,
    };
    known(report, path, &["formats", "converters"])?;
    let converters_path = path.key("converters");
    let mut declared: Vec<&str> = Vec::new();
    match report.get("converters") {
        None | Some(Value::Null) => {}
        Some(value) => {
            for (name, converter) in mapping(value, &converters_path)? {
                check_converter(name, converter, &converters_path.key(name))?;
                declared.push(name);
            }
        }
    }
    let formats_path = path.key("formats");
    let formats = match report.get("formats") {
        None => vec!["ctrf".to_owned()],
        Some(value) => string_list(value, &formats_path)?,
    };
    let mut seen: Vec<&str> = Vec::new();
    for name in &formats {
        if !format_name(name) {
            return Err(Error::schema(
                &formats_path,
                format!("{name} must match [a-z0-9][a-z0-9-]*"),
            ));
        }
        if seen.contains(&name.as_str()) {
            return Err(Error::schema(
                &formats_path,
                format!("{name} is listed twice"),
            ));
        }
        seen.push(name);
        if name != "ctrf"
            && !BUILT_IN_FORMATS.contains(&name.as_str())
            && !declared.contains(&name.as_str())
        {
            return Err(Error::schema(
                &formats_path,
                format!("no converter for {name}"),
            ));
        }
    }
    Ok(())
}

fn check_converter(name: &str, value: &Value, path: &Path) -> Result<(), Error> {
    if !format_name(name) {
        return Err(Error::schema(
            path,
            "a format name must match [a-z0-9][a-z0-9-]*",
        ));
    }
    if name == "ctrf" {
        return Err(Error::schema(
            path,
            "ctrf is reserved and cannot be a converter",
        ));
    }
    let map = mapping(value, path)?;
    known(map, path, &["command", "extension", "timeout"])?;
    let command_path = path.key("command");
    match map.get("command") {
        Some(command) if !string_list(command, &command_path)?.is_empty() => {}
        _ => {
            return Err(Error::schema(
                &command_path,
                "must be a non-empty list of strings",
            ));
        }
    }
    let extension = map.get("extension").and_then(Value::as_str);
    if !extension.is_some_and(|e| {
        !e.is_empty()
            && e.bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
    }) {
        return Err(Error::schema(
            &path.key("extension"),
            "must match [a-z0-9]+",
        ));
    }
    if let Some(timeout) = map.get("timeout") {
        bounded(timeout, &path.key("timeout"), 1, None)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{SHARED_KEYS, format_name};
    use crate::Stage;

    #[test]
    fn shared_keys_are_no_stage_names() {
        for stage in Stage::ALL {
            assert!(
                !SHARED_KEYS.contains(&stage.name()),
                "the stage {} is named after a shared pipeline key",
                stage.name()
            );
        }
    }

    #[test]
    fn format_names() {
        assert!(format_name("junit") && format_name("0-x"));
        assert!(!format_name("") && !format_name("-x") && !format_name("Junit"));
    }
}
