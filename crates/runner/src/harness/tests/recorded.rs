//! Tests of the recorded harness facts: what the loader refuses, how the templates are filled, and
//! what the committed entries must hold.

use std::collections::BTreeMap;

use mintswarm_domain::permissions::{
    Capability, Decision, DeclaredCapabilities, Harness, Policy, ResolvedPath, SearchUse, ShellUse,
    Step, ToolCall, ToolInput, Trace, build_policy,
};

use crate::harness::claude;
use crate::harness::recorded::{
    ApprovalPolicy, CLAUDE_CHECKS, CODEX_CHECKS, Check, Codex, Directories, OtherTool, Outcome,
    ProjectSegment, Recorded, RecordedError, Recording, SegmentRule, Settled, Settlement, Tool,
    harness_inputs, parse, platform, recording, with_entry,
};

const CLAUDE_VERSION: &str = "2.1.348";
const CODEX_VERSION: &str = "0.172.0";
const PLATFORM: &str = "linux-aarch64";
const AGENT: &str = "implementer";

fn check(id: &str) -> Check {
    Check {
        id: id.into(),
        design: "a statement".into(),
        launch: "a launch".into(),
        outcome: Outcome::Confirmed,
        observed: "it holds".into(),
        control: "a control".into(),
        control_held: true,
        issue: None,
    }
}

/// A valid entry of Claude Code.
fn claude_entry() -> Recording {
    Recording {
        version: "1".into(),
        platform: "linux-x".into(),
        date: "2026-12-18".into(),
        model: "m".into(),
        output_directories: vec!["{config_dir}/projects/{project}/{session}".into()],
        credential_files: vec!["{config_dir}/.credentials.json".into()],
        project_segment: Some(ProjectSegment {
            rule: SegmentRule::DashOtherThanAlphanumeric,
            longest: None,
        }),
        codex: None,
        programs: BTreeMap::new(),
        tools: vec![Tool {
            name: "Read".into(),
            capability: Capability::Read,
            hook: true,
        }],
        other_tools: vec![OtherTool {
            name: "Task".into(),
            step: Step::ForbiddenTool,
            offered: true,
            hook: Some(true),
        }],
        search_globs: Vec::new(),
        checks: CLAUDE_CHECKS.into_iter().map(check).collect(),
    }
}

/// A valid entry of Codex.
fn codex_entry() -> Recording {
    Recording {
        output_directories: Vec::new(),
        project_segment: None,
        codex: Some(Codex::default()),
        checks: CODEX_CHECKS.into_iter().map(check).collect(),
        ..claude_entry()
    }
}

/// The data file with `entry` as its only one.
fn file(harness: Recorded, entry: Recording) -> Result<String, RecordedError> {
    with_entry(harness, "", entry)
}

/// The problem that `entry` is refused with.
fn refused(harness: Recorded, entry: Recording) -> String {
    match file(harness, entry) {
        Err(RecordedError::Invalid { problem, .. }) => problem,
        other => panic!("not refused as invalid: {other:?}"),
    }
}

fn path(text: &str) -> ResolvedPath {
    ResolvedPath::parse(text).unwrap()
}

fn directories(working: &str) -> Directories {
    Directories {
        home: path("/attempt/home"),
        config: path("/attempt/config"),
        temporary: path("/attempt/tmp"),
        working: path(working),
        uid: Some(501),
        session: Some("s1".into()),
    }
}

fn rendered(paths: &[ResolvedPath]) -> Vec<String> {
    paths.iter().map(ToString::to_string).collect()
}

#[test]
fn valid_entries_are_read_back() {
    for (harness, entry) in [
        (Recorded::Claude, claude_entry()),
        (Recorded::Codex, codex_entry()),
    ] {
        let text = file(harness, entry.clone()).unwrap();
        assert_eq!(parse(harness, &text).unwrap(), [entry]);
    }
}

#[test]
fn writing_an_entry_keeps_the_others() {
    let old = claude_entry();
    let text = file(Recorded::Claude, old.clone()).unwrap();
    let other = Recording {
        version: "2".into(),
        ..claude_entry()
    };
    let text = with_entry(Recorded::Claude, &text, other.clone()).unwrap();
    let changed = Recording {
        model: "n".into(),
        ..old
    };
    let text = with_entry(Recorded::Claude, &text, changed.clone()).unwrap();
    assert_eq!(parse(Recorded::Claude, &text).unwrap(), [changed, other]);
}

#[test]
fn an_unknown_key_step_rule_or_capability_is_unreadable() {
    let text = file(Recorded::Claude, claude_entry()).unwrap();
    for (from, to) in [
        ("model = ", "modle = "),
        ("tool no agent may use", "no such step"),
        ("dash-other-than-alphanumeric", "another-rule"),
        ("capability = \"read\"", "capability = \"reading\""),
    ] {
        let changed = text.replace(from, to);
        assert_ne!(changed, text, "{from}");
        let error = parse(Recorded::Claude, &changed).unwrap_err();
        assert!(matches!(error, RecordedError::Unreadable(_)), "{from}");
    }
}

#[test]
fn a_tool_without_a_capability_is_unreadable() {
    let text = file(Recorded::Claude, claude_entry()).unwrap();
    let changed = text.replace("capability = \"read\"\n", "");
    assert_ne!(changed, text);
    let error = parse(Recorded::Claude, &changed).unwrap_err();
    assert!(matches!(error, RecordedError::Unreadable(_)));
}

#[test]
fn a_version_and_platform_recorded_twice_is_refused() {
    let text = file(Recorded::Claude, claude_entry()).unwrap();
    let (_, entry) = text.split_once("\n[[recording]]").unwrap();
    let twice = format!("{text}\n[[recording]]{entry}");
    let error = parse(Recorded::Claude, &twice).unwrap_err();
    assert!(error.to_string().contains("recorded twice"), "{error}");
}

#[test]
fn an_entry_without_a_credential_file_is_refused() {
    for (harness, entry) in [
        (Recorded::Claude, claude_entry()),
        (Recorded::Codex, codex_entry()),
    ] {
        // Its check being open is no excuse.
        for outcome in [Outcome::Confirmed, Outcome::Refuted, Outcome::NotShown] {
            let mut entry = Recording {
                credential_files: Vec::new(),
                ..entry.clone()
            };
            let mut checks = entry.checks.iter_mut();
            let check = checks.find(|check| check.id == "credential-file").unwrap();
            check.outcome = outcome;
            check.issue = (outcome != Outcome::Confirmed).then_some(1);
            let problem = refused(harness, entry);
            assert_eq!(problem, "no credential file is recorded");
        }
    }
}

#[test]
fn an_unknown_placeholder_is_refused() {
    for template in ["{cache}/x", "{config_dir/x"] {
        let entry = Recording {
            credential_files: vec![template.into()],
            ..claude_entry()
        };
        let error = file(Recorded::Claude, entry).unwrap_err();
        assert_eq!(error, RecordedError::UnknownPlaceholder(template.into()));
    }
}

/// A change to an entry's checks.
type Change = fn(&mut Vec<Check>);

#[test]
fn every_check_is_there_once_with_its_control_or_an_issue() {
    let changes: [(Change, &str); 5] = [
        (|checks| drop(checks.pop()), "is missing"),
        (|checks| checks.push(checks[0].clone()), "is there twice"),
        (|checks| checks[0].id = "other".into(), "unknown check"),
        (
            |checks| checks[0].control_held = false,
            "without its control",
        ),
        (
            |checks| checks[0].outcome = Outcome::Refuted,
            "names no issue",
        ),
    ];
    for (change, problem) in changes {
        let mut entry = claude_entry();
        change(&mut entry.checks);
        let refused = refused(Recorded::Claude, entry);
        assert!(refused.contains(problem), "{refused}");
    }
    let mut entry = claude_entry();
    entry.checks[0].outcome = Outcome::NotShown;
    entry.checks[0].issue = Some(1);
    assert!(file(Recorded::Claude, entry).is_ok());
}

#[test]
fn a_tool_name_is_listed_once() {
    let mut entry = claude_entry();
    entry.other_tools[0].name = "Read".into();
    let refused = refused(Recorded::Claude, entry);
    assert!(refused.contains("named twice"), "{refused}");
}

#[test]
fn each_harness_has_its_own_tables() {
    let with_codex = Recording {
        codex: Some(Codex::default()),
        ..claude_entry()
    };
    let without_segment = Recording {
        project_segment: None,
        ..claude_entry()
    };
    let without_codex = Recording {
        codex: None,
        ..codex_entry()
    };
    let with_segment = Recording {
        project_segment: claude_entry().project_segment,
        ..codex_entry()
    };
    for (harness, entry) in [
        (Recorded::Claude, with_codex),
        (Recorded::Claude, without_segment),
        (Recorded::Codex, without_codex),
        (Recorded::Codex, with_segment),
    ] {
        let refused = refused(harness, entry);
        assert!(refused.contains("belongs to"), "{refused}");
    }
}

#[test]
fn a_known_safe_command_ran_unasked_under_the_policy_that_asks() {
    let tried = |policy, settled| Settled {
        policy,
        what: "ls".into(),
        settled,
        exit_status: Some(0),
        reason: None,
    };
    for (tried, known) in [
        (
            tried(ApprovalPolicy::Untrusted, Settlement::RanUnasked),
            true,
        ),
        (
            tried(ApprovalPolicy::Untrusted, Settlement::AskedFirst),
            false,
        ),
        (
            tried(ApprovalPolicy::OnRequest, Settlement::RanUnasked),
            false,
        ),
    ] {
        let codex = Codex {
            known_safe: vec!["ls".into()],
            commands: vec![tried.clone()],
            ..Codex::default()
        };
        let entry = Recording {
            codex: Some(codex),
            ..codex_entry()
        };
        assert_eq!(file(Recorded::Codex, entry).is_ok(), known, "{tried:?}");
    }
}

#[test]
fn templates_are_filled_from_the_attempt() {
    let entry = Recording {
        output_directories: vec![
            "{config_dir}/projects/{project}/{session}/tool-results".into(),
            "{tmp_dir}/claude-{uid}".into(),
        ],
        credential_files: vec!["{home}/key".into()],
        ..claude_entry()
    };
    let harness = harness_inputs(&entry, &directories("/work/a.b_c")).unwrap();
    assert_eq!(
        harness.tools,
        BTreeMap::from([("Read".to_owned(), Capability::Read)])
    );
    assert_eq!(
        rendered(&harness.output_directories),
        [
            "/attempt/config/projects/-work-a-b-c/s1/tool-results",
            "/attempt/tmp/claude-501",
        ]
    );
    assert_eq!(rendered(&harness.credential_files), ["/attempt/home/key"]);
}

#[test]
fn a_template_without_its_value_is_an_error() {
    let missing = |entry: &Recording, directories: &Directories, name: &str| {
        let error = harness_inputs(entry, directories).unwrap_err();
        let found =
            matches!(error, RecordedError::MissingValue { placeholder, .. } if placeholder == name);
        assert!(found, "{name}: {error}");
    };
    let entry = claude_entry();
    let session = Directories {
        session: None,
        ..directories("/work")
    };
    missing(&entry, &session, "session");
    let uid = Directories {
        uid: None,
        ..directories("/work")
    };
    let temporary = Recording {
        output_directories: vec!["{tmp_dir}/claude-{uid}".into()],
        ..claude_entry()
    };
    missing(&temporary, &uid, "uid");
    let mut open = claude_entry();
    let segment = open.checks.iter_mut().find(|c| c.id == "project-segment");
    let segment = segment.unwrap();
    segment.outcome = Outcome::NotShown;
    segment.issue = Some(1);
    missing(&open, &directories("/work"), "project");
}

#[test]
fn a_filled_path_that_is_not_normalised_is_an_error() {
    for template in ["relative", "{config_dir}/../x"] {
        let entry = Recording {
            credential_files: vec![template.into()],
            ..claude_entry()
        };
        let error = harness_inputs(&entry, &directories("/work")).unwrap_err();
        assert_eq!(error, RecordedError::NotAPath(template.into()));
    }
}

#[test]
fn the_project_rule_holds_up_to_the_longest_directory_recorded() {
    let segment = |longest| Recording {
        project_segment: Some(ProjectSegment {
            rule: SegmentRule::DashOtherThanAlphanumeric,
            longest,
        }),
        ..claude_entry()
    };
    let longest = format!("/{}", "w".repeat(9));
    let longer = format!("{longest}w");
    assert!(harness_inputs(&segment(Some(10)), &directories(&longest)).is_ok());
    let error = harness_inputs(&segment(Some(10)), &directories(&longer)).unwrap_err();
    assert_eq!(error, RecordedError::WorkingDirectoryTooLong(10));
    assert!(harness_inputs(&segment(None), &directories(&longer)).is_ok());
}

// The committed entries.

fn claude_recording() -> &'static Recording {
    recording(Recorded::Claude, CLAUDE_VERSION, PLATFORM).unwrap()
}

fn codex_recording() -> &'static Recording {
    recording(Recorded::Codex, CODEX_VERSION, PLATFORM).unwrap()
}

/// What the policy of an agent with every capability decides on a call, with the harness of
/// `recording`.
fn decide(recording: &Recording, tool: &str, input: ToolInput) -> Decision {
    let declared = DeclaredCapabilities {
        file: "stages/implementer.md".into(),
        capabilities: Capability::ALL.iter().copied().collect(),
    };
    let capabilities = BTreeMap::from([(AGENT.to_owned(), declared)]);
    let policy: Policy = build_policy(&capabilities, None, &BTreeMap::new()).policy;
    let harness: Harness = harness_inputs(recording, &directories("/work/wt")).unwrap();
    let tool = tool.to_owned();
    policy.decide(
        AGENT,
        &ToolCall { tool, input },
        &path("/work/wt"),
        &harness,
        &[],
    )
}

fn step(decision: &Decision) -> Step {
    match decision {
        Decision::Allow(Trace::Step(step)) | Decision::Deny(Trace::Step(step)) => *step,
        other => panic!("not settled by a step: {other:?}"),
    }
}

#[test]
fn only_the_recorded_version_and_platform_have_an_entry() {
    for (harness, version) in [
        (Recorded::Claude, CLAUDE_VERSION),
        (Recorded::Codex, CODEX_VERSION),
    ] {
        assert!(recording(harness, version, PLATFORM).is_some());
        assert!(recording(harness, version, "macos-aarch64").is_none());
        assert!(recording(harness, "0.0.0", PLATFORM).is_none());
    }
    assert!(platform().contains('-'));
}

#[test]
fn the_checks_that_interception_rests_on_are_confirmed() {
    let confirmed = |entry: &Recording, ids: &[&str]| {
        for id in ids {
            let check = entry.check(id).unwrap();
            assert_eq!(check.outcome, Outcome::Confirmed, "{id}");
        }
    };
    confirmed(
        claude_recording(),
        &[
            "hook-every-tool",
            "hook-answers",
            "ask-reaches-prompt",
            "suspend",
            "resume",
            "outside-settings",
            "outside-mcp-servers",
            "outside-instructions",
            "outside-agents",
            "agent-loads",
            "instructions-load",
            "project-segment",
            "credential-file",
        ],
    );
    confirmed(
        codex_recording(),
        &[
            "commands-ask",
            "file-changes-ask",
            "suspend",
            "resume",
            "credential-file",
        ],
    );
}

#[test]
fn a_plugin_or_skill_never_loads() {
    for id in ["outside-plugins", "outside-skills"] {
        let check = claude_recording().check(id).unwrap();
        let unproven = check.outcome == Outcome::NotShown && !check.control_held;
        assert!(check.outcome == Outcome::Confirmed || unproven, "{id}");
    }
}

#[test]
fn every_tool_reached_the_hook_of_claude_code() {
    let entry = claude_recording();
    assert!(entry.tools.iter().all(|tool| tool.hook));
    let others = entry.other_tools.iter();
    assert!(
        others
            .filter(|tool| tool.offered)
            .all(|tool| tool.hook == Some(true))
    );
}

#[test]
fn the_tools_of_every_capability_are_in_the_table() {
    let tools = &claude_recording().tools;
    for &capability in Capability::ALL {
        for name in claude::tools(capability) {
            let mut known = tools.iter();
            assert!(
                known.any(|tool| tool.name == *name && tool.capability == capability),
                "{name}"
            );
        }
    }
}

#[test]
fn every_other_tool_is_settled_by_its_recorded_step() {
    for entry in [claude_recording(), codex_recording()] {
        for tool in &entry.other_tools {
            // A companion of the shell is judged by the shell's capability, whatever its input.
            let decision = decide(entry, &tool.name, ToolInput::Other);
            assert_eq!(step(&decision), tool.step, "{}", tool.name);
        }
    }
}

#[test]
fn every_glob_that_is_not_proven_to_stay_inside_is_denied() {
    let entry = claude_recording();
    for glob in &entry.search_globs {
        let id = format!("brace-glob-{}", glob.tool.to_lowercase());
        let proven = entry.check(&id).unwrap().outcome == Outcome::Confirmed;
        let denied = glob.escaped || (!proven && !glob.control);
        if !denied {
            continue;
        }
        let search = SearchUse {
            root: path("/work/wt"),
            glob: Some(glob.pattern.clone()),
        };
        let decision = decide(entry, &glob.tool, ToolInput::Search(search));
        assert_eq!(step(&decision), Step::EscapingGlob, "{}", glob.pattern);
    }
}

#[test]
fn the_inputs_of_each_committed_entry_can_be_filled() {
    let harness = harness_inputs(claude_recording(), &directories("/work/wt")).unwrap();
    assert_eq!(
        rendered(&harness.credential_files),
        ["/attempt/config/.credentials.json"]
    );
    assert_eq!(
        rendered(&harness.output_directories),
        [
            "/attempt/config/projects/-work-wt/s1/tool-results",
            "/attempt/tmp/claude-501/-work-wt/s1/tasks",
        ]
    );
    let harness = harness_inputs(codex_recording(), &directories("/work/wt")).unwrap();
    assert_eq!(
        rendered(&harness.credential_files),
        ["/attempt/config/auth.json"]
    );
    let shell = ToolInput::Shell(ShellUse::read("ls"));
    let decision = decide(codex_recording(), "Bash", shell);
    assert!(matches!(decision, Decision::Ask(_)), "{decision:?}");
}

#[test]
fn codex_is_recorded_under_each_policy() {
    let codex = codex_recording().codex.as_ref().unwrap();
    for policy in [
        ApprovalPolicy::Untrusted,
        ApprovalPolicy::OnRequest,
        ApprovalPolicy::Granular,
    ] {
        for tried in [&codex.commands, &codex.file_changes] {
            let tried: Vec<_> = tried.iter().filter(|t| t.policy == policy).collect();
            assert!(!tried.is_empty(), "{policy:?}");
            for settled in tried {
                assert_ne!(settled.settled, Settlement::NotShown, "{settled:?}");
                let ran = settled.settled == Settlement::RanUnasked;
                assert_eq!(settled.exit_status.is_some(), ran, "{settled:?}");
            }
        }
    }
    assert!(!codex.writable_roots.is_empty());
    assert!(codex.apply_patch_switch.is_some());
}
