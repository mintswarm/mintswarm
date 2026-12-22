//! The judged landing policy and its pure checks.
//!
//! [`Policy::from_config`] reads the policy from the repository config at the base: the threshold
//! of the [`KNOB`] approval knob, `approval.landing`, which must be in `judged` mode, the waived
//! hard triggers and the protected path globs of `pipeline.landing`, and the folders of
//! `pipeline.experimental_folders`. A missing knob, a knob in another mode or no protected path is
//! a [`PolicyError`], so a missing or weakened policy never reads as leave to approve.
//!
//! [`check_record`] checks a landing decision record, as [`parse_record`] reads it, against the
//! pull request, its head and the policy; [`check_files`] checks the changed files. Each returns
//! every refusal it finds, in this order:
//!
//! 1. the record's tool and version ([`Reason::RecordTool`]), then its pull request and head
//!    ([`Reason::RecordHead`]);
//! 2. the floor layer: usable, every rule evaluated and at least one rule
//!    ([`Reason::FloorFailed`]), and no hit but one of `steers` whose steers are all settled
//!    ([`Reason::FloorHit`]);
//! 3. the steers given after the plan's approval, with or without a hit: each reason they are not
//!    settled, as the landing decision's own rule finds them
//!    ([`steer_check`](mintswarm_rules::landing_judgement::steer_check),
//!    [`Reason::SteerOnJudgedPr`]);
//! 4. the judgement: usable with a confidence at or above the threshold
//!    ([`Reason::LowConfidence`]), no unwaived hard trigger ([`Reason::HardTrigger`]), no unsafe
//!    safety verdict, and a safe one on each waived hard trigger it lists
//!    ([`Reason::SafetyVerdict`]);
//! 5. the changed files: at least one ([`Reason::NoChanges`]), and a safe verdict on each whose
//!    path, or whose path before a rename, a protected glob matches, compared case-insensitively
//!    ([`Reason::SafetyVerdict`]).
//!
//! A subject is covered when a safe verdict names it and no unsafe one does. An unusable
//! judgement gives no verdict, so it covers nothing.
//!
//! Protected globs are matched with the plan floor's glob semantics
//! ([`mintswarm_rules::glob::matching`]).
//!
//! # The experimental exemption
//!
//! A pull request whose every changed path lies in an experimental folder ([`only_experimental`])
//! needs no person's approval. For it [`check_record`] ignores the judgement but its steer
//! verdicts, an unusable one included, and every floor rule but [`EXEMPT_FLOOR_RULES`]: the floor
//! layer must be usable, and each of those rules evaluated ([`Reason::FloorFailed`]) without an
//! open hit ([`Reason::FloorHit`]), and the steers must be settled as for any other. The record's
//! tool, version, pull request and head, and the changed files, are checked as for any other, so a
//! protected path still needs its safe verdict.

use mintswarm_config::{Mode, RepoConfig};
use mintswarm_domain::ids::{PrNumber, RevId};
use mintswarm_domain::records::{LandingDecisionRecord, LayerStatus};
use mintswarm_domain::tracker::ChangedFile;
use mintswarm_domain::{SafetyResult, SafetyVerdict};
use mintswarm_rules::glob::matching;
use mintswarm_rules::landing_judgement::steer_check;

use crate::keeper::checks::{Reason, Refusal};

/// The approval knob the judged landing reads: `approval.landing`.
pub const KNOB: &str = "landing";

/// The landing floor rules that still count for a change in experimental folders only.
pub const EXEMPT_FLOOR_RULES: [&str; 4] = ["checks", "review", "steers", "review-requests"];

/// The judged landing policy, as the base config gives it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Policy {
    /// The lowest confidence a judged landing approves at.
    pub threshold: u64,
    /// The landing judgement's hard triggers it waives, each on a safe verdict.
    pub waived_hard_triggers: Vec<String>,
    /// Globs over the files it approves a change to only on a safe verdict.
    pub protected_paths: Vec<String>,
    /// The folders a change wholly inside which takes the experimental exemption.
    pub experimental_folders: Vec<String>,
}

/// Why the base config gives no usable judged landing policy.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum PolicyError {
    /// `approval.landing` is not set.
    #[error("approval.{KNOB} is not set: the config allows no judged landing")]
    NoKnob,
    /// `approval.landing` is in another mode.
    #[error("approval.{KNOB}.mode is {mode}, not judged: the config allows no judged landing")]
    NotJudged {
        /// The knob's mode.
        mode: &'static str,
    },
    /// `pipeline.landing.protected_paths` names no path.
    #[error(
        "pipeline.landing.protected_paths is empty: the judged landing needs its protected paths"
    )]
    NoProtectedPaths,
}

impl Policy {
    /// The policy of `config`.
    ///
    /// # Errors
    ///
    /// [`PolicyError`] when `approval.landing` is missing or not in `judged` mode, or
    /// `pipeline.landing.protected_paths` is empty.
    pub fn from_config(config: &RepoConfig) -> Result<Self, PolicyError> {
        let knob = config.approval_knob(KNOB).ok_or(PolicyError::NoKnob)?;
        if knob.mode != Mode::Judged {
            return Err(PolicyError::NotJudged {
                mode: knob.mode.name(),
            });
        }
        let landing = config.landing();
        if landing.protected_paths.is_empty() {
            return Err(PolicyError::NoProtectedPaths);
        }
        Ok(Self {
            threshold: knob.threshold,
            waived_hard_triggers: landing.waived_hard_triggers.clone(),
            protected_paths: landing.protected_paths.clone(),
            experimental_folders: config.experimental_folders().to_vec(),
        })
    }

    /// The policy as the keeper's review and steer name it, with the experimental exemption when
    /// the change is `exempt`.
    pub fn name(&self, exempt: bool) -> String {
        if exempt {
            return format!(
                "the experimental exemption of the judged landing policy approval.{KNOB}: every \
                 changed path lies in an experimental folder"
            );
        }
        format!(
            "the judged landing policy approval.{KNOB} (threshold {})",
            self.threshold
        )
    }
}

fn refusal(reason: Reason, detail: impl Into<String>) -> Refusal {
    Refusal {
        reason,
        detail: detail.into(),
    }
}

/// Whether `paths` holds at least one path and each lies strictly under one of `folders`,
/// compared by segment and by case. A path with an empty, `.` or `..` segment lies under none.
pub fn only_experimental<'p>(folders: &[String], paths: impl IntoIterator<Item = &'p str>) -> bool {
    let inside = |path: &str| {
        let plain = path
            .split('/')
            .all(|segment| !matches!(segment, "" | "." | ".."));
        plain
            && folders.iter().any(|folder| {
                path.strip_prefix(folder.as_str())
                    .is_some_and(|rest| rest.starts_with('/'))
            })
    };
    let mut paths = paths.into_iter().peekable();
    paths.peek().is_some() && paths.all(inside)
}

/// The landing decision record in `body`, or why it does not read as one: a refusal of
/// [`Reason::RecordTool`].
///
/// # Errors
///
/// The refusal, when `body` is not a [`LandingDecisionRecord`] in JSON.
pub fn parse_record(body: &str) -> Result<LandingDecisionRecord, Refusal> {
    serde_json::from_str(body).map_err(|error| {
        refusal(
            Reason::RecordTool,
            format!(
                "the landing record does not read as a {} record: {error}",
                LandingDecisionRecord::TOOL
            ),
        )
    })
}

/// The refusals of `record` for pull request `pr` at `sha` under `policy`, with the experimental
/// exemption when the change is `exempt`.
pub fn check_record(
    record: &LandingDecisionRecord,
    pr: &PrNumber,
    sha: &RevId,
    policy: &Policy,
    exempt: bool,
) -> Vec<Refusal> {
    let mut refusals = Vec::new();
    if record.tool != LandingDecisionRecord::TOOL
        || record.version != LandingDecisionRecord::VERSION
    {
        refusals.push(refusal(
            Reason::RecordTool,
            format!(
                "the landing record is {} version {}, not {} version {}",
                record.tool,
                record.version,
                LandingDecisionRecord::TOOL,
                LandingDecisionRecord::VERSION
            ),
        ));
    }
    if &record.subject.pr != pr {
        refusals.push(refusal(
            Reason::RecordHead,
            format!(
                "the landing record judged #{}, not #{}",
                record.subject.pr.0, pr.0
            ),
        ));
    }
    if &record.subject.head.commit != sha {
        refusals.push(refusal(
            Reason::RecordHead,
            format!(
                "the landing record judged {}, not {}",
                record.subject.head.commit.0, sha.0
            ),
        ));
    }
    let steers = steer_check(
        &record.layers.floor,
        &record.layers.judgement,
        &record.inputs.steers,
    );
    check_floor(record, &steers.open_hits, exempt, &mut refusals);
    refusals.extend(
        steers
            .unsettled
            .into_iter()
            .map(|reason| refusal(Reason::SteerOnJudgedPr, reason)),
    );
    if !exempt {
        check_judgement(record, policy, &mut refusals);
    }
    refusals
}

/// The floor layer: usable, every rule evaluated, at least one rule, and no rule of `open_hits`,
/// the hits followed steers do not clear. For an `exempt` change only [`EXEMPT_FLOOR_RULES`]
/// count, and each must have a result.
fn check_floor(
    record: &LandingDecisionRecord,
    open_hits: &[&str],
    exempt: bool,
    refusals: &mut Vec<Refusal>,
) {
    let floor = &record.layers.floor;
    if floor.status != LayerStatus::Usable {
        refusals.push(refusal(
            Reason::FloorFailed,
            "the landing floor layer is not usable",
        ));
        return;
    }
    let not_evaluated: Vec<&str> = if exempt {
        let evaluated = |name: &str| {
            !floor.not_evaluated.iter().any(|rule| rule == name)
                && floor.rules.iter().any(|rule| rule.rule == name)
        };
        EXEMPT_FLOOR_RULES
            .into_iter()
            .filter(|name| !evaluated(name))
            .collect()
    } else {
        floor.not_evaluated.iter().map(String::as_str).collect()
    };
    if !not_evaluated.is_empty() {
        refusals.push(refusal(
            Reason::FloorFailed,
            format!(
                "landing floor rules not evaluated: {}",
                not_evaluated.join(", ")
            ),
        ));
    }
    if floor.rules.is_empty() {
        refusals.push(refusal(
            Reason::FloorFailed,
            "the landing floor layer has no rules",
        ));
    }
    let hits: Vec<&str> = open_hits
        .iter()
        .copied()
        .filter(|rule| !exempt || EXEMPT_FLOOR_RULES.contains(rule))
        .collect();
    if !hits.is_empty() {
        refusals.push(refusal(
            Reason::FloorHit,
            format!("landing floor hits: {}", hits.join(", ")),
        ));
    }
}

/// The safety verdicts of `record`: those of its judgement when that is usable, else none.
pub fn usable_verdicts(record: &LandingDecisionRecord) -> &[SafetyVerdict] {
    let judgement = &record.layers.judgement;
    if judgement.status == LayerStatus::Usable {
        &judgement.safety_verdicts
    } else {
        &[]
    }
}

/// Whether a safe verdict names `subject` and no unsafe one does.
fn covered(subject: &str, verdicts: &[SafetyVerdict]) -> bool {
    let mut results = verdicts
        .iter()
        .filter(|verdict| verdict.subjects.iter().any(|named| named == subject))
        .map(|verdict| verdict.result)
        .peekable();
    results.peek().is_some() && results.all(|result| result == SafetyResult::Safe)
}

/// The judgement: usable, a confidence at or above the threshold, no unwaived trigger, no unsafe
/// verdict, and a safe one on each waived trigger it lists.
fn check_judgement(record: &LandingDecisionRecord, policy: &Policy, refusals: &mut Vec<Refusal>) {
    let judgement = &record.layers.judgement;
    if judgement.status != LayerStatus::Usable {
        refusals.push(refusal(
            Reason::LowConfidence,
            "the landing judgement is not usable, so it has no confidence",
        ));
    } else {
        match judgement.confidence {
            Some(confidence) if u64::from(confidence) >= policy.threshold => {}
            Some(confidence) => refusals.push(refusal(
                Reason::LowConfidence,
                format!(
                    "confidence {confidence} is below the threshold {}",
                    policy.threshold
                ),
            )),
            None => refusals.push(refusal(
                Reason::LowConfidence,
                "the landing judgement has no confidence",
            )),
        }
    }
    let (waived, unwaived): (Vec<&str>, Vec<&str>) = judgement
        .hard_triggers
        .iter()
        .map(String::as_str)
        .partition(|trigger| {
            policy
                .waived_hard_triggers
                .iter()
                .any(|waived| waived == trigger)
        });
    if !unwaived.is_empty() {
        refusals.push(refusal(
            Reason::HardTrigger,
            format!(
                "hard triggers the policy does not waive: {}",
                unwaived.join(", ")
            ),
        ));
    }
    let verdicts = usable_verdicts(record);
    let unsafe_subjects: Vec<&str> = verdicts
        .iter()
        .filter(|verdict| verdict.result == SafetyResult::Unsafe)
        .flat_map(|verdict| verdict.subjects.iter().map(String::as_str))
        .collect();
    if !unsafe_subjects.is_empty() {
        refusals.push(refusal(
            Reason::SafetyVerdict,
            format!(
                "the judgement finds the change unsafe: {}",
                unsafe_subjects.join(", ")
            ),
        ));
    }
    let uncovered: Vec<&str> = waived
        .into_iter()
        .filter(|trigger| !covered(trigger, verdicts))
        .collect();
    if !uncovered.is_empty() {
        refusals.push(refusal(
            Reason::SafetyVerdict,
            format!(
                "waived hard triggers without a safe verdict: {}",
                uncovered.join(", ")
            ),
        ));
    }
}

/// Every path of `files` that a glob of `globs` matches, case-insensitively: a path, or the
/// path before a rename, each once, in order.
pub fn protected_hits<'f>(files: &'f [ChangedFile], globs: &[String]) -> Vec<&'f str> {
    let mut hits: Vec<&str> = Vec::new();
    for path in files.iter().flat_map(ChangedFile::paths) {
        if !matching(globs, path, true).is_empty() && !hits.contains(&path) {
            hits.push(path);
        }
    }
    hits
}

/// The refusals of the changed `files` under `policy`: none changed, or a protected one that no
/// safe verdict of `verdicts` covers.
pub fn check_files(
    files: &[ChangedFile],
    verdicts: &[SafetyVerdict],
    policy: &Policy,
) -> Vec<Refusal> {
    if files.is_empty() {
        return vec![refusal(Reason::NoChanges, "the PR changes no file")];
    }
    let hits: Vec<&str> = protected_hits(files, &policy.protected_paths)
        .into_iter()
        .filter(|path| !covered(path, verdicts))
        .collect();
    if hits.is_empty() {
        return Vec::new();
    }
    vec![refusal(
        Reason::SafetyVerdict,
        format!(
            "the change touches protected paths without a safe verdict: {}",
            hits.join(", ")
        ),
    )]
}

#[cfg(test)]
mod tests {
    use mintswarm_domain::tracker::ChangedFile;

    use super::{only_experimental, protected_hits};

    /// The `PROTECTED` entries of the retired landing check of `preconditions.py`, each with the
    /// glob that replaced it in `pipeline.landing.protected_paths`: an entry ending in `/`
    /// protected everything under it, and is now `<entry>**`.
    const OLD_PROTECTED: [(&str, &str); 38] = [
        (".claude/skills/", ".claude/skills/**"),
        (".claude/settings.json", ".claude/settings.json"),
        (".mintswarm/config.yaml", ".mintswarm/config.yaml"),
        (".mintswarm/stages.md", ".mintswarm/stages.md"),
        (
            ".mintswarm/pipelines/agents/",
            ".mintswarm/pipelines/agents/**",
        ),
        (
            ".mintswarm/pipelines/fragments/",
            ".mintswarm/pipelines/fragments/**",
        ),
        (".claude/agents/", ".claude/agents/**"),
        (
            ".mintswarm/dogfood/render-agents.py",
            ".mintswarm/dogfood/render-agents.py",
        ),
        (
            ".mintswarm/dogfood/landing/",
            ".mintswarm/dogfood/landing/**",
        ),
        (
            ".mintswarm/dogfood/plan-approval/",
            ".mintswarm/dogfood/plan-approval/**",
        ),
        (
            ".mintswarm/dogfood/decomposition-approval/",
            ".mintswarm/dogfood/decomposition-approval/**",
        ),
        (
            ".mintswarm/dogfood/dependencies/",
            ".mintswarm/dogfood/dependencies/**",
        ),
        (
            ".mintswarm/dogfood/save-output.py",
            ".mintswarm/dogfood/save-output.py",
        ),
        (
            ".mintswarm/dogfood/runner-at-base.sh",
            ".mintswarm/dogfood/runner-at-base.sh",
        ),
        (
            ".mintswarm/dogfood/project-setup.py",
            ".mintswarm/dogfood/project-setup.py",
        ),
        (
            ".mintswarm/dogfood/project-setup.yaml",
            ".mintswarm/dogfood/project-setup.yaml",
        ),
        ("crates/core/src/keeper/", "crates/core/src/keeper/**"),
        (
            "crates/core/src/tracker/github.rs",
            "crates/core/src/tracker/github.rs",
        ),
        ("crates/core/src/mint.rs", "crates/core/src/mint.rs"),
        (
            "crates/core/src/watch/trust.rs",
            "crates/core/src/watch/trust.rs",
        ),
        ("crates/github/src/token.rs", "crates/github/src/token.rs"),
        ("crates/github/src/pulls.rs", "crates/github/src/pulls.rs"),
        ("crates/github/src/reads.rs", "crates/github/src/reads.rs"),
        (
            "crates/github/src/pull_writes.rs",
            "crates/github/src/pull_writes.rs",
        ),
        ("crates/github/src/merges.rs", "crates/github/src/merges.rs"),
        ("crates/server/src/land.rs", "crates/server/src/land.rs"),
        ("crates/server/src/main.rs", "crates/server/src/main.rs"),
        (
            ".mintswarm/dogfood/github/keeper-gh.sh",
            ".mintswarm/dogfood/github/keeper-gh.sh",
        ),
        (
            ".mintswarm/dogfood/github/bot-gh.sh",
            ".mintswarm/dogfood/github/bot-gh.sh",
        ),
        (
            ".mintswarm/dogfood/github/common.sh",
            ".mintswarm/dogfood/github/common.sh",
        ),
        (
            ".mintswarm/dogfood/github/key-store.sh",
            ".mintswarm/dogfood/github/key-store.sh",
        ),
        (
            ".mintswarm/dogfood/github/assign-approvers.py",
            ".mintswarm/dogfood/github/assign-approvers.py",
        ),
        (
            ".mintswarm/dogfood/github/ancestor-decisions.py",
            ".mintswarm/dogfood/github/ancestor-decisions.py",
        ),
        (
            ".mintswarm/dogfood/github/reclassify.py",
            ".mintswarm/dogfood/github/reclassify.py",
        ),
        (".github/CODEOWNERS", ".github/CODEOWNERS"),
        (".github/workflows/", ".github/workflows/**"),
        ("AGENTS.md", "AGENTS.md"),
        ("CLAUDE.md", "CLAUDE.md"),
    ];

    fn changed(path: &str, previous: Option<&str>) -> ChangedFile {
        ChangedFile {
            path: path.to_owned(),
            previous_path: previous.map(str::to_owned),
            status: if previous.is_some() {
                "renamed"
            } else {
                "modified"
            }
            .to_owned(),
        }
    }

    fn hit(path: &str, globs: &[String]) -> bool {
        protected_hits(&[changed(path, None)], globs) == [path]
    }

    #[test]
    fn old_protected_entries_are_matched_by_their_globs() {
        let globs: Vec<String> = OLD_PROTECTED
            .iter()
            .map(|(_, glob)| (*glob).to_owned())
            .collect();
        for (entry, _) in OLD_PROTECTED {
            let paths: Vec<String> = if entry.ends_with('/') {
                vec![format!("{entry}x.txt"), format!("{entry}a/b/x.txt")]
            } else {
                vec![entry.to_owned()]
            };
            for path in paths {
                assert!(hit(&path, &globs), "{path}");
                assert!(hit(&path.to_uppercase(), &globs), "{path} upper-cased");
                let out = [changed("moved/out.txt", Some(&path))];
                assert_eq!(protected_hits(&out, &globs), [path.as_str()], "{path} out");
                let into = [changed(&path, Some("moved/in.txt"))];
                assert_eq!(protected_hits(&into, &globs), [path.as_str()], "{path} in");
            }
        }
    }

    #[test]
    fn only_experimental_needs_every_path_strictly_inside_a_folder() {
        let folders = ["lab".to_owned(), "web/lab".to_owned()];
        let only = |paths: &[&str]| only_experimental(&folders, paths.iter().copied());
        assert!(only(&["lab/x"]));
        assert!(only(&["lab/a/b.rs", "web/lab/x"]));
        for paths in [
            &[][..],
            &["lab"],
            &["lab/"],
            &["lab2/x"],
            &["Lab/x"],
            &["web/x"],
            &["a/lab/x"],
            &["lab/../crates/x"],
            &["lab/./x"],
            &["lab/x", "crates/x"],
            &["crates/x", "lab/x"],
        ] {
            assert!(!only(paths), "{paths:?}");
        }
        assert!(!only_experimental(&[], ["lab/x"]));
    }

    #[test]
    fn an_unprotected_path_is_no_hit() {
        let globs = vec![".claude/skills/**".to_owned(), "AGENTS.md".to_owned()];
        assert!(protected_hits(&[changed("crates/runner/src/lib.rs", None)], &globs).is_empty());
        assert!(protected_hits(&[changed("docs/AGENTS.md", None)], &globs).is_empty());
        assert!(protected_hits(&[changed(".claude/skillset/x", None)], &globs).is_empty());
    }
}
