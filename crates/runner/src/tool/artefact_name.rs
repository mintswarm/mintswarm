//! `mintswarm-runner tool artefact-name`: prints the name an artefact carries on the tracker, from
//! its kind, its issue and its round, through [`mintswarm_rules::render::artefact::name`], so the
//! naming rule has one implementation. Its contract is in `.mintswarm/dogfood/README.md`.
//!
//! - `artefact-name --kind KIND --issue N --round R` prints the name and a newline, for example
//!   `Decision 850 r2` for `--kind decision --issue 850 --round 2`.
//!
//! KIND is an artefact kind by its serde name. N and R are positive decimal integers. A usage
//! error, an unknown kind, an issue or round that is not a positive decimal integer, a missing
//! flag or a repeated one exits 2 with one `artefact-name: ` line on stderr and nothing on stdout.
//! The tool reads no file, sends nothing and runs no subprocess.

use std::ffi::OsString;
use std::io::Write;

use mintswarm_domain::ArtefactKind;
use mintswarm_domain::ids::IssueNumber;
use mintswarm_rules::exit::{Outcome, Unusable, Verdict};
use mintswarm_rules::py::repr_str;
use mintswarm_rules::render::artefact::name;

use super::plan_args::{self, Spec};

/// The usage line.
pub const USAGE: &str =
    "usage: mintswarm-runner tool artefact-name --kind KIND --issue N --round R";

/// The flags, every one required, and `--issue` a positive decimal integer.
const SPEC: Spec = Spec {
    required: &["--kind", "--issue", "--round"],
    optional: &[],
    usage: USAGE,
    issue: true,
};

/// Runs `tool artefact-name` with the arguments after it.
pub fn run(argv: &[OsString], stdout: &mut impl Write, stderr: &mut impl Write) -> Outcome {
    match rendered(argv) {
        Ok(name) => {
            let _ = writeln!(stdout, "{name}");
            Ok(Verdict::Clean)
        }
        Err(message) => {
            let unusable = Unusable::new(message);
            let _ = writeln!(stderr, "artefact-name: {unusable}");
            Err(unusable)
        }
    }
}

fn rendered(argv: &[OsString]) -> Result<String, String> {
    let args = plan_args::parse(argv, &SPEC).map_err(|unusable| unusable.message().to_owned())?;
    let kind = kind_named(args.required("--kind"))?;
    let issue = positive(args.required("--issue"), "--issue")?;
    let round = positive(args.required("--round"), "--round")?;
    let round = u32::try_from(round).map_err(|_| not_positive("--round", &round.to_string()))?;
    Ok(name(kind, &IssueNumber(issue), round))
}

/// The artefact kind whose serde name is `text`, or a usage error listing the kinds.
pub fn kind_named(text: &str) -> Result<ArtefactKind, String> {
    ArtefactKind::ALL
        .iter()
        .copied()
        .find(|kind| kind.as_str() == text)
        .ok_or_else(|| {
            let known: Vec<&str> = ArtefactKind::ALL.iter().map(|kind| kind.as_str()).collect();
            format!(
                "--kind must be one of {}: {}",
                known.join(", "),
                repr_str(text)
            )
        })
}

/// `text` as a number when it matches `[1-9][0-9]*` and fits a `u64`.
fn positive(text: &str, flag: &str) -> Result<u64, String> {
    let mut bytes = text.bytes();
    let decimal =
        matches!(bytes.next(), Some(b'1'..=b'9')) && bytes.all(|byte| byte.is_ascii_digit());
    decimal
        .then(|| text.parse().ok())
        .flatten()
        .ok_or_else(|| not_positive(flag, text))
}

fn not_positive(flag: &str, text: &str) -> String {
    format!(
        "{flag} must be a positive decimal integer: {}",
        repr_str(text)
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use mintswarm_rules::exit::code;

    fn ran(args: &[&str]) -> (u8, String, String) {
        let argv: Vec<OsString> = args.iter().map(OsString::from).collect();
        let (mut stdout, mut stderr) = (Vec::new(), Vec::new());
        let outcome = run(&argv, &mut stdout, &mut stderr);
        (
            code(&outcome),
            String::from_utf8(stdout).expect("UTF-8 stdout"),
            String::from_utf8(stderr).expect("UTF-8 stderr"),
        )
    }

    #[test]
    fn a_decision_is_named_by_the_renderer() {
        let (code, stdout, stderr) = ran(&["--kind", "decision", "--issue", "850", "--round", "2"]);
        assert_eq!(
            (code, stdout.as_str()),
            (0, "Decision 850 r2\n"),
            "{stderr}"
        );
        assert!(stderr.is_empty());
    }

    #[test]
    fn every_kind_is_accepted_by_its_serde_name() {
        for kind in ArtefactKind::ALL {
            let (code, stdout, _) = ran(&["--kind", kind.as_str(), "--issue", "7", "--round", "1"]);
            assert_eq!(code, 0, "{kind:?}");
            assert_eq!(stdout, format!("{}\n", name(kind, &IssueNumber(7), 1)));
        }
    }

    #[test]
    fn an_unknown_kind_is_a_usage_error() {
        let (code, stdout, stderr) = ran(&["--kind", "nonsense", "--issue", "850", "--round", "2"]);
        assert_eq!(code, 2);
        assert!(stdout.is_empty());
        assert!(
            stderr.starts_with("artefact-name: --kind must be one of"),
            "{stderr}"
        );
        assert_eq!(stderr.lines().count(), 1);
    }

    #[test]
    fn bad_flags_are_usage_errors() {
        let full = ["--kind", "plan", "--issue", "3", "--round", "1"];
        let mut cases: Vec<Vec<&str>> = vec![
            full[2..].to_vec(),
            full.iter().copied().chain(["--round", "2"]).collect(),
            vec!["--kind", "plan", "--issue", "3"],
            vec!["--extra", "x"],
        ];
        for bad in ["0", "034", "-3", "3a", "٣", "99999999999999999999999"] {
            cases.push(vec!["--kind", "plan", "--issue", bad, "--round", "1"]);
            cases.push(vec!["--kind", "plan", "--issue", "3", "--round", bad]);
        }
        cases.push(vec![
            "--kind",
            "plan",
            "--issue",
            "3",
            "--round",
            "4294967296",
        ]);
        for args in cases {
            let (code, stdout, stderr) = ran(&args);
            assert_eq!(code, 2, "{args:?}");
            assert!(stdout.is_empty(), "{args:?}");
            assert!(stderr.starts_with("artefact-name: "), "{args:?}: {stderr}");
        }
    }
}
