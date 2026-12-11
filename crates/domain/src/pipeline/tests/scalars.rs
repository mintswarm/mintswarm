//! The scalar forms: each parses into its parts, and a malformed instance is refused.

use serde::de::DeserializeOwned;
use serde_json::{Value, json};

use crate::pipeline::{
    ArtefactRef, CallPath, CallSite, CrossRunRef, Duration, DurationUnit, ExitCode, ExitCodes,
    FileRef, InputBinding, Interpolated, LocalRef, Name, Outcome, PackRef, ParamArg, ParamRef,
    ParamValue, PlaceholderRef, Provider, Segment, SequenceInput, SettingRef,
};

fn read<T: DeserializeOwned>(value: Value) -> T {
    serde_json::from_value(value).unwrap()
}

fn refused<T: DeserializeOwned + std::fmt::Debug>(value: Value) {
    let result = serde_json::from_value::<T>(value.clone());
    assert!(result.is_err(), "{value} was accepted as {result:?}");
}

fn name(text: &str) -> Name {
    Name::parse(text).unwrap()
}

#[test]
fn name_parses_and_refuses() {
    assert_eq!(read::<Name>(json!("write_plan")).as_str(), "write_plan");
    for bad in ["true", "false", "null", "Bad", "1st", "", "a-b", "a:b"] {
        refused::<Name>(json!(bad));
    }
}

#[test]
fn artefact_reference_parses() {
    let reference: ArtefactRef = read(json!("write_plan:plan"));
    assert_eq!(
        reference,
        ArtefactRef {
            call: name("write_plan"),
            output: name("plan"),
        }
    );
    assert_eq!(reference.to_string(), "write_plan:plan");
}

#[test]
fn artefact_reference_malformed_refused() {
    for bad in ["a:b:c", "plan", "a:", ":b", "a/b:c", "true:plan"] {
        refused::<ArtefactRef>(json!(bad));
    }
}

#[test]
fn sequence_input_parses() {
    let input: SequenceInput = read(json!("$in.analysis"));
    assert_eq!(input, SequenceInput(name("analysis")));
}

#[test]
fn sequence_input_malformed_refused() {
    for bad in ["$in.", "$in.Bad", "in.analysis", "$param.analysis"] {
        refused::<SequenceInput>(json!(bad));
    }
}

#[test]
fn provider_parses() {
    let plain: InputBinding = read(json!({ "provided": "issue" }));
    assert_eq!(
        plain,
        InputBinding::Provider(Provider {
            provided: name("issue"),
            reference: None,
        })
    );
    let with_ref: InputBinding =
        read(json!({ "provided": "origin_run", "ref": "implement/write_code:handoff" }));
    let InputBinding::Provider(provider) = with_ref else {
        panic!("not a provider: {with_ref:?}");
    };
    assert_eq!(provider.provided, name("origin_run"));
    assert_eq!(
        provider.reference,
        Some(CrossRunRef {
            path: CallPath(vec![name("implement"), name("write_code")]),
            output: name("handoff"),
        })
    );
    let direct: Provider = read(json!({ "provided": "origin_run", "ref": "plan:plan" }));
    assert_eq!(
        direct.reference.map(|r| r.to_string()).as_deref(),
        Some("plan:plan")
    );
}

#[test]
fn provider_malformed_refused() {
    refused::<InputBinding>(json!({ "provided": "origin_run", "ref": "plan" }));
    refused::<Provider>(json!({ "provided": "origin_run", "ref": "plan" }));
    refused::<InputBinding>(json!({ "provided": "Issue" }));
    refused::<Provider>(json!({ "provided": "issue", "path": "x" }));
}

#[test]
fn call_path_parses() {
    let path: CallPath = read(json!("implement/write_code"));
    assert_eq!(path, CallPath(vec![name("implement"), name("write_code")]));
    let absolute: CrossRunRef = read(json!("implementation/implement/write_code:handoff"));
    assert_eq!(absolute.path.0.len(), 3);
    assert_eq!(absolute.output, name("handoff"));
}

#[test]
fn call_path_malformed_refused() {
    for bad in ["a//b", "/a", "a/", "", "a/B"] {
        refused::<CallPath>(json!(bad));
    }
    for bad in ["a/b", "a/b:", "a//b:c", ":c"] {
        refused::<CrossRunRef>(json!(bad));
    }
}

#[test]
fn pack_reference_parses() {
    let reference: FileRef = read(json!("@mintswarm/pipeline/agents/analyse.md"));
    assert_eq!(
        reference,
        FileRef::Pack(PackRef {
            owner: "mintswarm".to_owned(),
            pack: "pipeline".to_owned(),
            path: "agents/analyse.md".to_owned(),
        })
    );
    let local: FileRef = read(json!("pipelines/templates/plan.md"));
    assert_eq!(
        local,
        FileRef::Local(LocalRef::parse("pipelines/templates/plan.md").unwrap())
    );
}

#[test]
fn pack_reference_malformed_refused() {
    for bad in [
        "@mintswarm/pipeline",
        "@mintswarm/pipeline/",
        "@Mintswarm/pipeline/a.md",
        "@mintswarm/pipeline/../a.md",
        "@mintswarm/pipeline/a//b.md",
        "@mintswarm/pipeline/a\\b.md",
    ] {
        refused::<PackRef>(json!(bad));
        refused::<FileRef>(json!(bad));
    }
    for bad in ["/abs/path.md", "a/./b.md", "../a.md", "", "a\\b"] {
        refused::<LocalRef>(json!(bad));
        refused::<FileRef>(json!(bad));
    }
}

#[test]
fn param_reference_parses() {
    let param: ParamRef = read(json!("$param.action"));
    assert_eq!(param, ParamRef(name("action")));
    let site: CallSite = read(json!({
        "call": "check_verdict",
        "params": { "assessment": "$param.assessment" },
    }));
    assert_eq!(
        site.params.get(&name("assessment")),
        Some(&ParamArg::Text(ParamValue::Param(ParamRef(name(
            "assessment"
        )))))
    );
    let value: ParamValue = read(json!("approve_plan"));
    assert_eq!(value, ParamValue::Value("approve_plan".to_owned()));
}

#[test]
fn param_reference_malformed_refused() {
    for bad in ["$param.Bad", "$param.", "param.x", "$in.x"] {
        refused::<ParamRef>(json!(bad));
    }
    for bad in ["$param.Bad", "$in.x", "$x"] {
        refused::<ParamValue>(json!(bad));
    }
    refused::<ParamValue>(json!(3));
}

#[test]
fn setting_reference_parses() {
    let setting: SettingRef = read(json!("$setting.pipeline.merge-triage.agent"));
    assert_eq!(setting.0, ["pipeline", "merge-triage", "agent"]);
    assert_eq!(setting.to_string(), "$setting.pipeline.merge-triage.agent");
    let site: CallSite = read(json!({
        "call": "check_verdict",
        "params": { "mode": "$setting.approval.plan.mode", "threshold": 80 },
    }));
    let mode = SettingRef::parse("$setting.approval.plan.mode").unwrap();
    assert_eq!(
        site.params.get(&name("mode")),
        Some(&ParamArg::Setting(mode.clone()))
    );
    assert_eq!(
        site.params.get(&name("threshold")),
        Some(&ParamArg::Other(json!(80)))
    );
    assert_eq!(
        serde_json::to_value(ParamArg::Setting(mode)).unwrap(),
        json!("$setting.approval.plan.mode")
    );
}

#[test]
fn setting_reference_malformed_refused() {
    for bad in [
        "$setting.",
        "$setting.a..b",
        "$setting.a b",
        "$setting",
        "setting.a",
    ] {
        refused::<SettingRef>(json!(bad));
    }
    for bad in ["$setting.", "$setting.a..b", "$setting.a b", "$settings.a"] {
        refused::<ParamArg>(json!(bad));
    }
    refused::<ParamValue>(json!("$setting.x"));
}

#[test]
fn duration_parses() {
    for (text, amount, unit) in [
        ("30m", 30, DurationUnit::Minutes),
        ("4h", 4, DurationUnit::Hours),
        ("2d", 2, DurationUnit::Days),
    ] {
        let duration: Duration = read(json!(text));
        assert_eq!(duration, Duration { amount, unit });
        assert_eq!(duration.to_string(), text);
    }
}

#[test]
fn duration_malformed_refused() {
    for bad in ["0m", "05h", "4", "h", "4s", "-4h", "4 h", "99999999999d"] {
        refused::<Duration>(json!(bad));
    }
}

#[test]
fn exit_code_parses() {
    assert_eq!(read::<ExitCode>(json!("0")), ExitCode(0));
    assert_eq!(read::<ExitCode>(json!("255")), ExitCode(255));
    let codes: ExitCodes = read(json!({ "0": "pass", "1": "fail" }));
    assert_eq!(
        codes.0.get(&ExitCode(1)),
        Some(&Outcome::parse("fail").unwrap())
    );
}

#[test]
fn exit_code_malformed_refused() {
    for bad in ["256", "01", "-1", "+1", "", "1.0"] {
        refused::<ExitCode>(json!(bad));
    }
    refused::<ExitCodes>(json!({ "01": "pass" }));
    refused::<ExitCodes>(json!({ "0": "default" }));
}

#[test]
fn prose_parses() {
    let text: Interpolated = read(json!("Ready: {$in.package} {{x}}"));
    assert_eq!(
        text.0,
        vec![
            Segment::Text("Ready: ".to_owned()),
            Segment::Placeholder(PlaceholderRef::Input(SequenceInput(name("package")))),
            Segment::Text(" {x}".to_owned()),
        ]
    );
    assert_eq!(text.to_string(), "Ready: {$in.package} {{x}}");
    let mixed: Interpolated = read(json!("{write_plan:plan}{$param.action}"));
    assert_eq!(
        mixed.0,
        vec![
            Segment::Placeholder(PlaceholderRef::Artefact(ArtefactRef {
                call: name("write_plan"),
                output: name("plan"),
            })),
            Segment::Placeholder(PlaceholderRef::Param(ParamRef(name("action")))),
        ]
    );
}

#[test]
fn prose_malformed_refused() {
    for bad in ["{oops", "{a:b:c}", "a } b", "{}", "{plan}", "{a:{b}"] {
        refused::<Interpolated>(json!(bad));
    }
}

#[test]
fn patterns_read_as_written() {
    let n = "[a-z][a-z0-9_]*";
    assert_eq!(Name::pattern(), format!("^{n}$"));
    assert_eq!(ArtefactRef::pattern(), format!("^{n}:{n}$"));
    assert_eq!(SequenceInput::pattern(), format!("^\\$in\\.{n}$"));
    assert_eq!(ParamRef::pattern(), format!("^\\$param\\.{n}$"));
    assert_eq!(
        SettingRef::pattern(),
        "^\\$setting\\.[A-Za-z0-9_-]+(\\.[A-Za-z0-9_-]+)*$"
    );
    assert_eq!(CallPath::pattern(), format!("^{n}(/{n})*$"));
    assert_eq!(CrossRunRef::pattern(), format!("^{n}(/{n})*:{n}$"));
    assert_eq!(Duration::pattern(), "^[1-9][0-9]*[mhd]$");
    assert_eq!(
        ExitCode::pattern(),
        "^(0|[1-9][0-9]?|1[0-9]{2}|2[0-4][0-9]|25[0-5])$"
    );
    let segment = r"([^/\\.][^/\\]*|\.[^/\\.][^/\\]*|\.\.[^/\\]+)";
    assert_eq!(
        PackRef::pattern(),
        format!("^@[a-z0-9][a-z0-9._-]*/[a-z0-9][a-z0-9._-]*/{segment}(/{segment})*$")
    );
    assert_eq!(
        LocalRef::pattern(),
        format!(r"^([^/\\.@][^/\\]*|\.[^/\\.][^/\\]*|\.\.[^/\\]+)(/{segment})*$")
    );
}
