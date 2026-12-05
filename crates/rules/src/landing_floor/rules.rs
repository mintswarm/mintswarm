//! The rules that read the diff against the footprint, the line-limit evidence, and the rules
//! that read the facts: `footprint_rules` and `facts_rules` in
//! `.mintswarm/dogfood/landing/floor.py`.

use std::collections::BTreeSet;

use mintswarm_config::RepoConfig;
use mintswarm_domain::records::RuleResult;
use serde_json::Value;

use super::facts::Facts;
use super::{
    BINARY_PROBE, Bundle, DiffEntry, FILE_MODES, GITLINK, Hunk, comments, probe_blobs, source_name,
};
use crate::glob::matching;
use crate::json::float_repr;
use crate::plan_floor::config::View;
use crate::plan_floor::footprint::Footprint;
use crate::plan_floor::rule;
use crate::py::{lower, repr_str};

/// `pipeline.landing.footprint.lines_factor` as the config writes it: an integer stays an
/// integer, so that it prints as written and multiplies exactly.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Factor {
    /// An integer factor.
    Integer(u64),
    /// A decimal factor.
    Float(f64),
}

impl Factor {
    /// The factor of a loaded `config`, read from its raw value.
    pub fn of(config: &RepoConfig) -> Factor {
        let raw = config
            .value()
            .pointer("/pipeline/landing/footprint/lines_factor");
        match raw.and_then(Value::as_u64) {
            Some(integer) => Factor::Integer(integer),
            None => Factor::Float(config.landing().lines_factor),
        }
    }

    /// The factor as Python's `repr` writes it: an integer as written, a float as
    /// `float.__repr__` writes it.
    pub fn text(self) -> String {
        match self {
            Factor::Integer(integer) => integer.to_string(),
            Factor::Float(float) => float_repr(float),
        }
    }

    /// `floor(lines × factor)` in exact arithmetic, a float factor taken as the decimal its
    /// `repr` writes, as `Fraction(repr(factor))` takes it: 100 × 1.15 is 115. Saturates at
    /// `u64::MAX`.
    pub fn limit(self, lines: u64) -> u64 {
        let exact = match self {
            Factor::Integer(integer) => u128::from(lines).checked_mul(u128::from(integer)),
            Factor::Float(float) => {
                let (mantissa, power) = decimal(&float_repr(float));
                let product = u128::from(lines).checked_mul(mantissa);
                let scale = u32::try_from(power.unsigned_abs())
                    .ok()
                    .and_then(|power| 10u128.checked_pow(power));
                match (product, scale) {
                    (Some(product), Some(scale)) if power < 0 => Some(product / scale),
                    (Some(product), Some(scale)) => product.checked_mul(scale),
                    // A product below `u128::MAX` divided by more than it is zero.
                    (Some(_), None) if power < 0 => Some(0),
                    _ => None,
                }
            }
        };
        exact.map_or(u64::MAX, |value| u64::try_from(value).unwrap_or(u64::MAX))
    }
}

/// The exact decimal `text` writes, `float_repr`'s output for a finite positive float, as an
/// integer mantissa and a power of ten: `1.15` is (115, -2) and `1e+16` is (1, 16).
fn decimal(text: &str) -> (u128, i64) {
    let (number, exponent) = match text.split_once('e') {
        Some((number, exponent)) => (number, exponent.parse::<i64>().unwrap_or(0)),
        None => (text, 0),
    };
    let (whole, fraction) = number.split_once('.').unwrap_or((number, ""));
    let mantissa = format!("{whole}{fraction}").parse::<u128>().unwrap_or(0);
    let fraction_digits = i64::try_from(fraction.len()).unwrap_or(0);
    (mantissa, exponent - fraction_digits)
}

/// The paths whose entries cannot be measured in lines, and the gitlinks among them.
struct Unmeasurable {
    paths: BTreeSet<String>,
    gitlinks: BTreeSet<String>,
}

/// An entry is unmeasurable when numstat gives no counts, a gitlink is on either side, or the
/// probe of either side's blob holds a NUL: attributes can make an entry unmeasurable, never a
/// binary entry count as text.
fn unmeasurable(bundle: &Bundle) -> Unmeasurable {
    let binary: BTreeSet<String> = probe_blobs(&bundle.diff)
        .into_iter()
        .filter(|blob| {
            bundle
                .probes
                .get(blob)
                .is_some_and(|probe| probe[..probe.len().min(BINARY_PROBE)].contains(&0))
        })
        .collect();
    let gitlinks: BTreeSet<String> = bundle
        .diff
        .iter()
        .filter(|entry| entry.old_mode == GITLINK || entry.new_mode == GITLINK)
        .map(|entry| entry.path.clone())
        .collect();
    let paths = bundle
        .diff
        .iter()
        .filter(|entry| {
            entry.counts.is_none()
                || gitlinks.contains(&entry.path)
                || binary.contains(&entry.old_blob)
                || binary.contains(&entry.new_blob)
        })
        .map(|entry| entry.path.clone())
        .collect();
    Unmeasurable { paths, gitlinks }
}

/// The added plus deleted lines of `entry`, `None` when it is unmeasurable: the deleted and
/// added lines of its hunks when it carries hunks, and its numstat counts otherwise.
fn lines(entry: &DiffEntry, unmeasurable: &Unmeasurable) -> Option<u64> {
    if unmeasurable.paths.contains(&entry.path) {
        return None;
    }
    if let Some(hunks) = &entry.hunks {
        return Some(hunks.iter().fold(0u64, |sum, hunk| {
            sum.saturating_add(hunk.old_lines)
                .saturating_add(hunk.new_lines)
        }));
    }
    entry
        .counts
        .map(|(added, deleted)| added.saturating_add(deleted))
}

/// The comment-only lines among `entry`'s deleted lines (in its old blob) and added lines (in
/// its new blob), by [`comments::comment_only`]: none when the entry carries no hunks, or a
/// side's mode is not one of [`FILE_MODES`] or its content is missing, not UTF-8 or of no known
/// language.
fn comment_lines(entry: &DiffEntry, bundle: &Bundle) -> u64 {
    let Some(hunks) = &entry.hunks else {
        return 0;
    };
    let side = |mode: &str, blob: &str, range: fn(&Hunk) -> std::ops::Range<u64>| -> u64 {
        if !FILE_MODES.contains(&mode) {
            return 0;
        }
        let flags = bundle
            .contents
            .get(blob)
            .and_then(|bytes| std::str::from_utf8(bytes).ok())
            .and_then(|text| comments::comment_only(&entry.path, text));
        let Some(flags) = flags else {
            return 0;
        };
        let count = hunks
            .iter()
            .flat_map(range)
            .filter(|line| {
                usize::try_from(*line)
                    .ok()
                    .and_then(|line| line.checked_sub(1))
                    .and_then(|index| flags.get(index))
                    .is_some_and(|flag| *flag)
            })
            .count();
        u64::try_from(count).unwrap_or(u64::MAX)
    };
    side(&entry.old_mode, &entry.old_blob, Hunk::deleted).saturating_add(side(
        &entry.new_mode,
        &entry.new_blob,
        Hunk::added,
    ))
}

/// The line-limit overruns, total then production: evidence, never a hit. The total counts
/// every measurable line; the production count leaves out the comment-only lines of entries on
/// production paths ([`comment_lines`]).
fn evidence(
    footprint: &Footprint,
    bundle: &Bundle,
    unmeasurable: &Unmeasurable,
    factor: Factor,
    view: &View,
) -> Vec<String> {
    let mut evidence = Vec::new();
    let mut total: u64 = 0;
    let mut production: u64 = 0;
    for entry in &bundle.diff {
        let Some(count) = lines(entry, unmeasurable) else {
            continue;
        };
        total = total.saturating_add(count);
        if matching(&view.non_production, &entry.path, false).is_empty() {
            production =
                production.saturating_add(count.saturating_sub(comment_lines(entry, bundle)));
        }
    }
    let limit = factor.limit(u64::from(footprint.estimated_lines));
    if total > limit {
        evidence.push(format!(
            "the diff counts {total} lines, over the limit of {limit} \
             (estimated_lines {} × lines_factor {})",
            footprint.estimated_lines,
            factor.text()
        ));
    }
    let limit = factor.limit(u64::from(footprint.production_lines));
    // With production_lines equal to estimated_lines the total check covers it.
    if footprint.production_lines < footprint.estimated_lines && production > limit {
        evidence.push(format!(
            "the diff counts {production} production lines, over the limit of {limit} \
             (production_lines {} × lines_factor {})",
            footprint.production_lines,
            factor.text()
        ));
    }
    evidence
}

/// The rules that read the diff against a usable `footprint`, in order, and the evidence.
pub fn diff(
    footprint: &Footprint,
    bundle: &Bundle,
    factor: &Factor,
    view: &View,
) -> (Vec<RuleResult>, Vec<String>) {
    let declared = footprint.declared();
    let undeclared = bundle
        .diff
        .iter()
        .filter(|entry| !declared.contains(&entry.path.as_str()))
        .map(|entry| {
            format!(
                "{} is changed but is neither in files nor a new dependency's manifest",
                entry.path
            )
        })
        .collect();
    let undeclared_new = bundle
        .added
        .iter()
        .filter(|path| !footprint.new_files.contains(path))
        .map(|path| format!("{path} is added but is not in new_files"))
        .collect();
    let unmeasurable = unmeasurable(bundle);
    let evidence = evidence(footprint, bundle, &unmeasurable, *factor, view);
    let size = bundle
        .diff
        .iter()
        .filter_map(|entry| {
            if unmeasurable.gitlinks.contains(&entry.path) {
                Some(format!(
                    "{} is a submodule (gitlink), whose change is not measured in lines",
                    entry.path
                ))
            } else if unmeasurable.paths.contains(&entry.path) {
                Some(format!(
                    "{} is binary or otherwise unmeasurable",
                    entry.path
                ))
            } else {
                None
            }
        })
        .collect();
    (
        vec![
            rule("undeclared-files", undeclared),
            rule("undeclared-new-files", undeclared_new),
            rule("size", size),
        ],
        evidence,
    )
}

/// Whether the base has a `.github/workflows` entry, names compared case-insensitively.
fn has_workflows(bundle: &Bundle) -> bool {
    super::github_trees(&bundle.base_root)
        .into_iter()
        .filter_map(|name| bundle.base_github.get(name))
        .any(|entries| entries.iter().any(|entry| lower(entry) == "workflows"))
}

/// The rules that read the facts, in order: `checks`, `review`, `steers` and
/// `review-requests`.
pub fn facts(facts: &Facts, bundle: &Bundle) -> Vec<RuleResult> {
    let head = &bundle.head.commit.0;
    let mut checks = Vec::new();
    for check in &facts.checks {
        let label = format!(
            "check {} ({}, app {})",
            check.name,
            source_name(check.source),
            check.app.as_deref().unwrap_or("none")
        );
        match check.conclusion.as_deref() {
            Some("success") => {}
            None => checks.push(format!("{label} is not completed")),
            Some(conclusion) => checks.push(format!(
                "{label} has conclusion {}, not 'success'",
                repr_str(conclusion)
            )),
        }
    }
    if facts.checks.is_empty() && has_workflows(bundle) {
        checks.push("no check is reported on the head, but the base has .github/workflows".into());
    }

    let mut review = Vec::new();
    match facts.review_rounds.last() {
        None => review.push("there is no review round".to_owned()),
        Some(last) => {
            if last.verdict != "pass" {
                review.push(format!(
                    "the last review round, {}, has verdict {}, not 'pass'",
                    last.round,
                    repr_str(&last.verdict)
                ));
            }
            if last.commit != *head {
                review.push(format!(
                    "the last review round, {}, judged commit {}, not the head {head}",
                    last.round, last.commit
                ));
            }
        }
    }

    let steers = facts
        .steers
        .iter()
        .map(|steer| {
            format!(
                "{} by {} at {} is a steer: {}",
                steer.kind, steer.author, steer.time, steer.url
            )
        })
        .collect();
    let requests = facts
        .review_requests
        .iter()
        .map(|login| {
            format!(
                "review re-requested from {login} is pending; their earlier review is not current"
            )
        })
        .collect();
    vec![
        rule("checks", checks),
        rule("review", review),
        rule("steers", steers),
        rule("review-requests", requests),
    ]
}
