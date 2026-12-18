//! The data keys of the review loop's frontmatter: a review round's findings, an address round's
//! responses to them, a merge triage's verdict and points, and an external triage's verdict and
//! points. The proto `ReviewData`, `AddressData`, `MergeTriageData` and `ExternalTriageData` are
//! the source of the generated schemas; these types read the same keys, and
//! `crates/proto/tests/frontmatter.rs` keeps the two in agreement.
//!
//! The domain refuses what the schema cannot express, in [`ReviewData::problem`],
//! [`AddressData::problem`], [`MergeTriageData::problem`] and [`ExternalTriageData::problem`],
//! which `read_kind` calls:
//!
//! - on a reply that is not `failed`, an absent or `null` list (`findings` or `responses`); an
//!   empty list is read;
//! - a finding whose `id` is blank, and two findings with one `id`;
//! - a response whose `finding` is blank, and two responses to one finding;
//! - a `disputed` or `left` response whose `detail` is blank;
//! - on a merge triage that is not `failed`, an absent `verdict` or an absent or `null` `points`;
//! - a `clean` merge triage with any point, and an `investigate` one with none;
//! - a point whose `id` is blank, and two points with one `id`;
//! - on an external triage that is not `failed`, an absent `verdict` or an absent or `null`
//!   `points`;
//! - a `clean` external triage with any point, and a `decline` one with none;
//! - an external triage point whose `id` is blank, and two such points with one `id`.
//!
//! `commit` names the commit that fixes a `fixed` response. It stays optional to readers only, so
//! that a document is not refused for leaving it out.

use serde::{Deserialize, Serialize};

use crate::question::repeated;

/// A review round's data keys.
///
/// `findings` reads as `None` when absent or `null`; [`ReviewData::problem`] refuses that on a
/// reply that is not `failed`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReviewData {
    /// The findings still open, in the order the round lists them.
    #[serde(default)]
    pub findings: Option<Vec<Finding>>,
}

impl ReviewData {
    /// Why the data is unusable for a reply that is `failed` when `failed` is true, or that is not
    /// otherwise; `None` when it is usable.
    pub fn problem(&self, failed: bool) -> Option<String> {
        let Some(findings) = &self.findings else {
            return (!failed).then(|| "a review that is not failed needs findings".to_owned());
        };
        finding_ids_problem(findings)
    }
}

/// Why the ids of `findings` are unusable: a blank id, or one given twice; `None` when they are
/// usable. The review kind and the `review_result` kind both refuse what it names.
pub fn finding_ids_problem(findings: &[Finding]) -> Option<String> {
    if findings.iter().any(|finding| finding.id.trim().is_empty()) {
        return Some("a finding has a blank id".to_owned());
    }
    repeated(findings.iter().map(|finding| finding.id.as_str()))
        .first()
        .map(|id| format!("the finding id {id:?} is given twice"))
}

/// One problem a review round raises about a change or an artefact. Every field is on one line, and
/// every field but `route` is required.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Finding {
    /// The finding's id, unique in the round.
    pub id: String,
    /// How much the finding weighs.
    pub severity: Severity,
    /// Where the problem is.
    pub location: String,
    /// What is wrong.
    pub claim: String,
    /// What shows it.
    pub evidence: String,
    /// What would fix it.
    pub suggested_fix: String,
    /// The stage the finding goes back to; only an artefact review sets it, and a code review
    /// leaves it out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub route: Option<FindingRoute>,
}

/// How much a finding weighs. The order is the rank, heaviest first: a blocker is less than a
/// major, and so on down to a nit.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    /// The change cannot land with it.
    Blocker,
    /// A real defect the change should not land with.
    Major,
    /// A small defect.
    Minor,
    /// A matter of polish.
    Nit,
}

impl Severity {
    /// Every severity, heaviest first, in the proto's order.
    pub const ALL: [Self; 4] = [Self::Blocker, Self::Major, Self::Minor, Self::Nit];

    /// The serde name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Blocker => "blocker",
            Self::Major => "major",
            Self::Minor => "minor",
            Self::Nit => "nit",
        }
    }
}

/// The stage a finding of an artefact review goes back to, because that stage missed a decision the
/// finding needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FindingRoute {
    /// The analysis.
    Analysis,
    /// The plan.
    Plan,
    /// The design.
    Design,
    /// The decomposition.
    Decompose,
}

impl FindingRoute {
    /// Every route, in the proto's order.
    pub const ALL: [Self; 4] = [Self::Analysis, Self::Plan, Self::Design, Self::Decompose];

    /// The serde name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Analysis => "analysis",
            Self::Plan => "plan",
            Self::Design => "design",
            Self::Decompose => "decompose",
        }
    }
}

/// An address round's data keys.
///
/// `responses` reads as `None` when absent or `null`; [`AddressData::problem`] refuses that on a
/// reply that is not `failed`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AddressData {
    /// The responses, one per finding answered.
    #[serde(default)]
    pub responses: Option<Vec<FindingResponse>>,
}

impl AddressData {
    /// Why the data is unusable for a reply that is `failed` when `failed` is true, or that is not
    /// otherwise; `None` when it is usable.
    pub fn problem(&self, failed: bool) -> Option<String> {
        let Some(responses) = &self.responses else {
            return (!failed)
                .then(|| "an address round that is not failed needs responses".to_owned());
        };
        if responses
            .iter()
            .any(|answer| answer.finding.trim().is_empty())
        {
            return Some("a response names a blank finding".to_owned());
        }
        if let Some(finding) =
            repeated(responses.iter().map(|answer| answer.finding.as_str())).first()
        {
            return Some(format!("the finding {finding:?} is answered twice"));
        }
        responses
            .iter()
            .find(|answer| answer.response != Response::Fixed && answer.detail.trim().is_empty())
            .map(|answer| {
                format!(
                    "the {} response to {:?} has a blank detail",
                    answer.response.as_str(),
                    answer.finding
                )
            })
    }
}

/// An address round's answer to one finding.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FindingResponse {
    /// The id of the finding answered.
    pub finding: String,
    /// How it is answered.
    pub response: Response,
    /// The commit that fixes a `fixed` response; optional only so that a document is not refused
    /// for leaving it out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub commit: Option<String>,
    /// What was done, or why the finding is disputed or left.
    pub detail: String,
}

/// How an address round answers a finding.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Response {
    /// The finding is fixed.
    Fixed,
    /// The finding is disputed, with the reasoning.
    Disputed,
    /// The finding is left, with the reason.
    Left,
}

impl Response {
    /// Every response, in the proto's order.
    pub const ALL: [Self; 3] = [Self::Fixed, Self::Disputed, Self::Left];

    /// The serde name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Fixed => "fixed",
            Self::Disputed => "disputed",
            Self::Left => "left",
        }
    }
}

/// A merge triage's data keys.
///
/// `verdict` and `points` read as `None` when absent or `null`; [`MergeTriageData::problem`]
/// refuses either on a reply that is not `failed`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MergeTriageData {
    /// The verdict.
    #[serde(default)]
    pub verdict: Option<MergeTriageVerdict>,
    /// The points worth a closer look, in the order the triage lists them.
    #[serde(default)]
    pub points: Option<Vec<MergeTriagePoint>>,
}

impl MergeTriageData {
    /// Why the data is unusable for a reply that is `failed` when `failed` is true, or that is not
    /// otherwise; `None` when it is usable.
    pub fn problem(&self, failed: bool) -> Option<String> {
        if !failed {
            if self.verdict.is_none() {
                return Some("a merge triage that is not failed needs a verdict".to_owned());
            }
            if self.points.is_none() {
                return Some("a merge triage that is not failed needs points".to_owned());
            }
        }
        if let Some(points) = &self.points
            && let Some(problem) = point_ids_problem(points.iter().map(|point| point.id.as_str()))
        {
            return Some(problem);
        }
        let points = self.points.as_deref().unwrap_or_default();
        match self.verdict {
            Some(MergeTriageVerdict::Clean) if !points.is_empty() => {
                Some("a clean merge triage lists points".to_owned())
            }
            Some(MergeTriageVerdict::Investigate) if points.is_empty() && !failed => {
                Some("a merge triage to investigate lists no point".to_owned())
            }
            _ => None,
        }
    }
}

/// One place a merge triage flags for a closer look; every field is required and on one line.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MergeTriagePoint {
    /// The point's id, unique in the triage.
    pub id: String,
    /// Where to look.
    pub location: String,
    /// What may be wrong there.
    pub concern: String,
}

/// What a merge triage concludes about a conflict-resolving merge.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MergeTriageVerdict {
    /// Nothing is worth a closer look; the re-review passes.
    Clean,
    /// The points are worth a closer look; a review judges them.
    Investigate,
}

impl MergeTriageVerdict {
    /// Every verdict, in the proto's order.
    pub const ALL: [Self; 2] = [Self::Clean, Self::Investigate];

    /// The serde name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Clean => "clean",
            Self::Investigate => "investigate",
        }
    }
}

/// Why `points`, by their ids, are unusable: a blank id or one given twice; `None` when they are
/// usable.
fn point_ids_problem<'a>(ids: impl Iterator<Item = &'a str> + Clone) -> Option<String> {
    if ids.clone().any(|id| id.trim().is_empty()) {
        return Some("a point has a blank id".to_owned());
    }
    repeated(ids)
        .first()
        .map(|id| format!("the point id {id:?} is given twice"))
}

/// An external triage's data keys.
///
/// `verdict` and `points` read as `None` when absent or `null`; [`ExternalTriageData::problem`]
/// refuses either on a reply that is not `failed`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalTriageData {
    /// The verdict.
    #[serde(default)]
    pub verdict: Option<ExternalTriageVerdict>,
    /// The problems found, in the order the triage lists them.
    #[serde(default)]
    pub points: Option<Vec<ExternalTriagePoint>>,
}

impl ExternalTriageData {
    /// Why the data is unusable for a reply that is `failed` when `failed` is true, or that is not
    /// otherwise; `None` when it is usable.
    pub fn problem(&self, failed: bool) -> Option<String> {
        if !failed {
            if self.verdict.is_none() {
                return Some("an external triage that is not failed needs a verdict".to_owned());
            }
            if self.points.is_none() {
                return Some("an external triage that is not failed needs points".to_owned());
            }
        }
        if let Some(points) = &self.points
            && let Some(problem) = point_ids_problem(points.iter().map(|point| point.id.as_str()))
        {
            return Some(problem);
        }
        let points = self.points.as_deref().unwrap_or_default();
        match self.verdict {
            Some(ExternalTriageVerdict::Clean) if !points.is_empty() => {
                Some("a clean external triage lists points".to_owned())
            }
            Some(ExternalTriageVerdict::Decline) if points.is_empty() && !failed => {
                Some("a declining external triage lists no point".to_owned())
            }
            _ => None,
        }
    }
}

/// One problem an external triage finds in a contribution; every field is required and on one
/// line.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExternalTriagePoint {
    /// The point's id, unique in the triage.
    pub id: String,
    /// Where it is.
    pub location: String,
    /// What is wrong there.
    pub concern: String,
    /// What the contributor would change to clear it.
    pub fix: String,
}

/// What an external triage concludes about an external contribution.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ExternalTriageVerdict {
    /// Nothing stands in the way; the contribution's workflow runs may be approved.
    Clean,
    /// The points stand in the way; the contribution is declined.
    Decline,
}

impl ExternalTriageVerdict {
    /// Every verdict, in the proto's order.
    pub const ALL: [Self; 2] = [Self::Clean, Self::Decline];

    /// The serde name.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Clean => "clean",
            Self::Decline => "decline",
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::{
        AddressData, ExternalTriageData, ExternalTriageVerdict, MergeTriageData,
        MergeTriageVerdict, Response, ReviewData, Severity,
    };

    fn finding(id: &str, severity: &str) -> serde_json::Value {
        json!({
            "id": id,
            "severity": severity,
            "location": "crates/domain/src/review.rs",
            "claim": "A claim.",
            "evidence": "Some evidence.",
            "suggested_fix": "A fix."
        })
    }

    fn review(findings: serde_json::Value) -> ReviewData {
        serde_json::from_value(json!({ "findings": findings })).expect("the review data reads")
    }

    fn address(responses: serde_json::Value) -> AddressData {
        serde_json::from_value(json!({ "responses": responses })).expect("the address data reads")
    }

    #[test]
    fn severities_rank_heaviest_first() {
        let mut shuffled = [
            Severity::Nit,
            Severity::Blocker,
            Severity::Minor,
            Severity::Major,
        ];
        shuffled.sort();
        assert_eq!(shuffled, Severity::ALL);
        for severity in Severity::ALL {
            assert_eq!(
                serde_json::to_value(severity).expect("a severity writes"),
                json!(severity.as_str())
            );
        }
    }

    #[test]
    fn responses_write_their_serde_names() {
        for response in Response::ALL {
            assert_eq!(
                serde_json::to_value(response).expect("a response writes"),
                json!(response.as_str())
            );
        }
    }

    #[test]
    fn a_review_with_findings_or_none_is_usable() {
        let data = review(json!([
            finding("F1", "blocker"),
            finding("F2", "major"),
            finding("F3", "minor"),
            finding("F4", "nit")
        ]));
        assert_eq!(data.problem(false), None);
        assert_eq!(review(json!([])).problem(false), None);
    }

    #[test]
    fn an_absent_or_null_findings_list_is_refused_unless_failed() {
        for data in [ReviewData::default(), review(serde_json::Value::Null)] {
            assert!(data.findings.is_none());
            assert!(data.problem(false).is_some());
            assert_eq!(data.problem(true), None);
        }
    }

    #[test]
    fn a_blank_or_repeated_finding_id_is_refused() {
        assert!(
            review(json!([finding(" ", "nit")]))
                .problem(false)
                .is_some()
        );
        assert!(
            review(json!([finding("F1", "nit"), finding("F1", "major")]))
                .problem(true)
                .is_some()
        );
    }

    #[test]
    fn responses_read_with_and_without_a_commit() {
        let data = address(json!([
            { "finding": "F1", "response": "fixed", "commit": "abc1234", "detail": "Fixed." },
            { "finding": "F2", "response": "fixed", "detail": "" },
            { "finding": "F3", "response": "disputed", "detail": "It holds." },
            { "finding": "F4", "response": "left", "detail": "Below the setting." }
        ]));
        assert_eq!(data.problem(false), None);
        let responses = data.responses.expect("responses");
        assert_eq!(responses[0].commit.as_deref(), Some("abc1234"));
        assert_eq!(responses[1].commit, None);
        assert_eq!(address(json!([])).problem(false), None);
    }

    #[test]
    fn an_absent_or_null_responses_list_is_refused_unless_failed() {
        for data in [AddressData::default(), address(serde_json::Value::Null)] {
            assert!(data.problem(false).is_some());
            assert_eq!(data.problem(true), None);
        }
    }

    #[test]
    fn a_malformed_response_list_is_refused() {
        let cases = [
            json!([{ "finding": "", "response": "fixed", "detail": "Fixed." }]),
            json!([
                { "finding": "F1", "response": "fixed", "detail": "Fixed." },
                { "finding": "F1", "response": "left", "detail": "Left." }
            ]),
            json!([{ "finding": "F1", "response": "disputed", "detail": " " }]),
            json!([{ "finding": "F1", "response": "left", "detail": "" }]),
        ];
        for case in cases {
            assert!(address(case.clone()).problem(false).is_some(), "{case}");
        }
    }

    fn point(id: &str) -> serde_json::Value {
        json!({ "id": id, "location": "crates/domain/src/review.rs", "concern": "A concern." })
    }

    fn triage(verdict: &str, points: serde_json::Value) -> MergeTriageData {
        serde_json::from_value(json!({ "verdict": verdict, "points": points }))
            .expect("the merge triage data reads")
    }

    #[test]
    fn verdicts_write_their_serde_names() {
        for verdict in MergeTriageVerdict::ALL {
            assert_eq!(
                serde_json::to_value(verdict).expect("a verdict writes"),
                json!(verdict.as_str())
            );
        }
    }

    #[test]
    fn a_clean_triage_without_points_and_an_investigate_one_with_points_are_usable() {
        assert_eq!(triage("clean", json!([])).problem(false), None);
        assert_eq!(
            triage("investigate", json!([point("P1"), point("P2")])).problem(false),
            None
        );
    }

    #[test]
    fn an_absent_verdict_or_points_list_is_refused_unless_failed() {
        let cases = [
            MergeTriageData::default(),
            serde_json::from_value(json!({ "points": [] })).expect("reads"),
            serde_json::from_value(json!({ "verdict": "clean" })).expect("reads"),
            serde_json::from_value(json!({ "verdict": "clean", "points": null })).expect("reads"),
        ];
        for data in cases {
            assert!(data.problem(false).is_some(), "{data:?}");
            assert_eq!(data.problem(true), None, "{data:?}");
        }
    }

    #[test]
    fn a_clean_triage_with_a_point_is_refused() {
        assert!(
            triage("clean", json!([point("P1")]))
                .problem(false)
                .is_some()
        );
    }

    #[test]
    fn an_investigate_triage_without_a_point_is_refused() {
        assert!(triage("investigate", json!([])).problem(false).is_some());
    }

    #[test]
    fn a_blank_or_repeated_point_id_is_refused() {
        assert!(
            triage("investigate", json!([point(" ")]))
                .problem(false)
                .is_some()
        );
        assert!(
            triage("investigate", json!([point("P1"), point("P1")]))
                .problem(true)
                .is_some()
        );
    }

    fn external_point(id: &str) -> serde_json::Value {
        json!({
            "id": id,
            "location": "src/lib.rs:3",
            "concern": "A concern.",
            "fix": "A fix.",
        })
    }

    fn external(verdict: &str, points: serde_json::Value) -> ExternalTriageData {
        serde_json::from_value(json!({ "verdict": verdict, "points": points }))
            .expect("the external triage data reads")
    }

    #[test]
    fn external_verdicts_write_their_serde_names() {
        for verdict in ExternalTriageVerdict::ALL {
            assert_eq!(
                serde_json::to_value(verdict).expect("a verdict writes"),
                json!(verdict.as_str())
            );
        }
    }

    #[test]
    fn a_clean_external_triage_without_points_and_a_declining_one_with_points_are_usable() {
        assert_eq!(external("clean", json!([])).problem(false), None);
        assert_eq!(
            external(
                "decline",
                json!([external_point("P1"), external_point("P2")])
            )
            .problem(false),
            None
        );
    }

    #[test]
    fn an_absent_external_verdict_or_points_list_is_refused_unless_failed() {
        let cases = [
            ExternalTriageData::default(),
            serde_json::from_value(json!({ "points": [] })).expect("reads"),
            serde_json::from_value(json!({ "verdict": "clean" })).expect("reads"),
            serde_json::from_value(json!({ "verdict": "clean", "points": null })).expect("reads"),
        ];
        for data in cases {
            assert!(data.problem(false).is_some(), "{data:?}");
            assert_eq!(data.problem(true), None, "{data:?}");
        }
    }

    #[test]
    fn a_clean_external_triage_with_a_point_is_refused() {
        assert!(
            external("clean", json!([external_point("P1")]))
                .problem(false)
                .is_some()
        );
    }

    #[test]
    fn a_declining_external_triage_without_a_point_is_refused_unless_failed() {
        assert!(external("decline", json!([])).problem(false).is_some());
        assert_eq!(external("decline", json!([])).problem(true), None);
    }

    #[test]
    fn a_blank_or_repeated_external_point_id_is_refused() {
        assert!(
            external("decline", json!([external_point(" ")]))
                .problem(false)
                .is_some()
        );
        assert!(
            external(
                "decline",
                json!([external_point("P1"), external_point("P1")])
            )
            .problem(true)
            .is_some()
        );
    }

    #[test]
    fn an_external_point_without_a_fix_does_not_read() {
        let point = json!({ "id": "P1", "location": "a.rs", "concern": "A concern." });
        assert!(
            serde_json::from_value::<ExternalTriageData>(
                json!({ "verdict": "decline", "points": [point] })
            )
            .is_err()
        );
    }
}
