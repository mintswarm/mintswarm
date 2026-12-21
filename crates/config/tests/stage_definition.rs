//! `parse_stage_definition`, one case per rule with its message and the order the rules are checked
//! in; and `stage_capabilities` over a map of stage files.

#![cfg(test)]

use std::collections::BTreeMap;

use mintswarm_config::{
    STAGE_FILES, StageDefinitionError, StageFrontmatter, Tier, opens_with_frontmatter,
    parse_stage_definition, stage_capabilities,
};
use mintswarm_domain::permissions::Capability;

/// A definition of `plan` with `frontmatter` lines and a body.
fn definition(frontmatter: &str) -> String {
    format!("---\n{frontmatter}---\nbody\n")
}

const VALID: &str = "name: plan\ndescription: d\ncapabilities: [read, shell]\ntier: strong\n";

/// `names` as owned strings.
fn names(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

#[test]
fn a_valid_definition_parses() {
    let (frontmatter, body) = parse_stage_definition("plan", definition(VALID).as_bytes()).unwrap();
    assert_eq!(
        frontmatter,
        StageFrontmatter {
            name: "plan".to_owned(),
            description: "d".to_owned(),
            capabilities: vec![Capability::Read, Capability::Shell],
            tier: Tier::Strong,
            includes: Vec::new(),
        }
    );
    assert_eq!(body, "body\n");
}

#[test]
fn crlf_frontmatter_keeps_the_body_crs() {
    let source = "---\r\nname: plan\r\ndescription: d\r\ncapabilities: [read]\r\n\
                  tier: light\r\n---\r\nline one\r\nline two\r\n";
    let (frontmatter, body) = parse_stage_definition("plan", source.as_bytes()).unwrap();
    assert_eq!(frontmatter.tier, Tier::Light);
    assert_eq!(body, "line one\r\nline two\r\n");
}

#[test]
fn values_are_not_trimmed() {
    let source = definition("name: plan\ndescription: d\ncapabilities: [read]\ntier: strong \n");
    assert!(matches!(
        parse_stage_definition("plan", source.as_bytes()),
        Err(StageDefinitionError::UnknownTier(_))
    ));
}

#[test]
fn empty_capability_items_are_dropped_and_duplicates_kept() {
    let source = definition("name: plan\ndescription: d\ncapabilities: [read, ]\ntier: strong\n");
    let (frontmatter, _) = parse_stage_definition("plan", source.as_bytes()).unwrap();
    assert_eq!(frontmatter.capabilities, vec![Capability::Read]);
    let source =
        definition("name: plan\ndescription: d\ncapabilities: [read,read]\ntier: strong\n");
    let (frontmatter, _) = parse_stage_definition("plan", source.as_bytes()).unwrap();
    assert_eq!(
        frontmatter.capabilities,
        vec![Capability::Read, Capability::Read]
    );
}

#[test]
fn a_closing_line_at_the_end_gives_an_empty_body() {
    let source = format!("---\n{VALID}---");
    let (_, body) = parse_stage_definition("plan", source.as_bytes()).unwrap();
    assert_eq!(body, "");
}

#[test]
fn comments_blank_lines_and_python_white_space_are_skipped() {
    // U+001C–U+001F are white space to Python's `str.isspace`, not to Rust's.
    let source = definition(&format!(
        "# a comment\n\n   \n\u{1f}\n\u{1c}# indented comment\n{VALID}"
    ));
    let (frontmatter, _) = parse_stage_definition("plan", source.as_bytes()).unwrap();
    assert_eq!(frontmatter.name, "plan");
    // Capability items are stripped of the same white space.
    let source =
        definition("name: plan\ndescription: d\ncapabilities: [\u{1e}read\u{1d}]\ntier: strong\n");
    let (frontmatter, _) = parse_stage_definition("plan", source.as_bytes()).unwrap();
    assert_eq!(frontmatter.capabilities, vec![Capability::Read]);
}

#[test]
fn a_missing_key_is_rejected_for_each_key() {
    for key in ["name", "description", "capabilities", "tier"] {
        let lines: String = VALID
            .lines()
            .filter(|line| !line.starts_with(&format!("{key}: ")))
            .map(|line| format!("{line}\n"))
            .collect();
        match parse_stage_definition("plan", definition(&lines).as_bytes()) {
            Err(StageDefinitionError::MissingKeys(missing)) => assert_eq!(missing, vec![key]),
            other => panic!("{key}: {other:?}"),
        }
    }
}

#[test]
fn empty_capabilities_are_rejected() {
    for list in ["[]", "[ , ]"] {
        let source = definition(&format!(
            "name: plan\ndescription: d\ncapabilities: {list}\ntier: strong\n"
        ));
        assert!(
            matches!(
                parse_stage_definition("plan", source.as_bytes()),
                Err(StageDefinitionError::CapabilitiesEmpty)
            ),
            "{list}"
        );
    }
}

#[test]
fn a_name_other_than_the_file_name_is_rejected() {
    assert!(matches!(
        parse_stage_definition("review", definition(VALID).as_bytes()),
        Err(StageDefinitionError::NameMismatch { .. })
    ));
}

/// Whether an error is the one a case expects.
type Expected = fn(&StageDefinitionError) -> bool;

#[test]
fn every_other_rule_is_rejected() {
    let cases: Vec<(Vec<u8>, Expected)> = vec![
        (b"---\n\xff\n---\n".to_vec(), |e| {
            matches!(e, StageDefinitionError::NotUtf8)
        }),
        (format!("--\n{VALID}---\n").into_bytes(), |e| {
            matches!(e, StageDefinitionError::NoOpening)
        }),
        (definition("name:plan\n").into_bytes(), |e| {
            matches!(e, StageDefinitionError::NotKeyValue { line: 2 })
        }),
        (
            definition(&format!("{VALID}model: opus\n")).into_bytes(),
            |e| matches!(e, StageDefinitionError::UnknownKey { line: 6, key } if key == "model"),
        ),
        (
            definition(&format!("{VALID}tier: light\n")).into_bytes(),
            |e| matches!(e, StageDefinitionError::DuplicateKey { line: 6, key } if key == "tier"),
        ),
        (format!("---\n{VALID}").into_bytes(), |e| {
            matches!(e, StageDefinitionError::NoClosing)
        }),
        (
            definition(
                "name: plan\ndescription: a\u{7}b\u{2028}\tc\ncapabilities: [read]\ntier: strong\n",
            )
            .into_bytes(),
            |e| matches!(e, StageDefinitionError::DescriptionCharacters(chars) if chars == &['\u{7}', '\u{2028}']),
        ),
        (
            definition("name: plan\ndescription: d\ncapabilities: read\ntier: strong\n")
                .into_bytes(),
            |e| matches!(e, StageDefinitionError::CapabilitiesNotList),
        ),
        (
            definition("name: plan\ndescription: d\ncapabilities: [read, fly]\ntier: strong\n")
                .into_bytes(),
            |e| matches!(e, StageDefinitionError::UnknownCapabilities(names) if names == &["fly"]),
        ),
        (
            definition("name: plan\ndescription: d\ncapabilities: [read]\ntier: huge\n")
                .into_bytes(),
            |e| matches!(e, StageDefinitionError::UnknownTier(tier) if tier == "huge"),
        ),
    ];
    for (source, expected) in cases {
        let error = parse_stage_definition("plan", &source).unwrap_err();
        assert!(expected(&error), "{error:?}");
    }
}

#[test]
fn rules_are_checked_in_python_order() {
    // A missing key is reported before a name mismatch, which is reported before the rest.
    let source = definition("name: other\ndescription: \u{0}\ncapabilities: x\n");
    assert!(matches!(
        parse_stage_definition("plan", source.as_bytes()),
        Err(StageDefinitionError::MissingKeys(_))
    ));
    let source = definition("name: other\ndescription: \u{0}\ncapabilities: x\ntier: x\n");
    assert!(matches!(
        parse_stage_definition("plan", source.as_bytes()),
        Err(StageDefinitionError::NameMismatch { .. })
    ));
    let source = definition("name: plan\ndescription: \u{0}\ncapabilities: x\ntier: x\n");
    assert!(matches!(
        parse_stage_definition("plan", source.as_bytes()),
        Err(StageDefinitionError::DescriptionCharacters(_))
    ));
    let source = definition("name: plan\ndescription: d\ncapabilities: x\ntier: x\n");
    assert!(matches!(
        parse_stage_definition("plan", source.as_bytes()),
        Err(StageDefinitionError::CapabilitiesNotList)
    ));
    let source =
        definition("name: plan\ndescription: d\ncapabilities: [read]\ntier: x\nincludes: x\n");
    assert!(matches!(
        parse_stage_definition("plan", source.as_bytes()),
        Err(StageDefinitionError::UnknownTier(_))
    ));
}

#[test]
fn includes_parses_like_capabilities() {
    let source = definition(&format!("{VALID}includes: [glossary, , other-1]\n"));
    let (frontmatter, _) = parse_stage_definition("plan", source.as_bytes()).unwrap();
    assert_eq!(frontmatter.includes, names(&["glossary", "other-1"]));
}

#[test]
fn includes_errors_are_rejected() {
    let cases: Vec<(&str, Expected)> = vec![
        ("includes: glossary\n", |e| {
            matches!(e, StageDefinitionError::IncludesNotList)
        }),
        (
            "includes: [../escape]\n",
            |e| matches!(e, StageDefinitionError::InvalidFragmentName(name) if name == "../escape"),
        ),
        (
            "includes: [-x]\n",
            |e| matches!(e, StageDefinitionError::InvalidFragmentName(name) if name == "-x"),
        ),
        (
            "includes: [shared, shared]\n",
            |e| matches!(e, StageDefinitionError::IncludedTwice(name) if name == "shared"),
        ),
    ];
    for (line, expected) in cases {
        let source = definition(&format!("{VALID}{line}"));
        let error = parse_stage_definition("plan", source.as_bytes()).unwrap_err();
        assert!(expected(&error), "{line}: {error:?}");
    }
}

#[test]
fn each_rule_keeps_its_message() {
    let with = |capabilities: &str, tier: &str| {
        definition(&format!(
            "name: plan\ndescription: d\ncapabilities: {capabilities}\ntier: {tier}\n"
        ))
        .into_bytes()
    };
    let valid_and = |line: &str| definition(&format!("{VALID}{line}\n")).into_bytes();
    let cases: [(Vec<u8>, &str); 16] = [
        (
            b"---\n\xff\n---\n".to_vec(),
            "the stage definition is not UTF-8",
        ),
        (
            b"# Plan\n".to_vec(),
            "the stage definition must start with a `---` line",
        ),
        (
            definition("name:plan\n").into_bytes(),
            "line 2: expected `key: value`",
        ),
        (valid_and("model: opus"), "line 6: unknown key \"model\""),
        (valid_and("tier: light"), "line 6: duplicate key \"tier\""),
        (
            format!("---\n{VALID}").into_bytes(),
            "the frontmatter has no closing `---` line",
        ),
        (
            definition("name: plan\ncapabilities: [read]\n").into_bytes(),
            "missing keys: description, tier",
        ),
        (
            definition(&VALID.replace("name: plan", "name: other")).into_bytes(),
            "name \"other\" does not match the file name \"plan\"",
        ),
        (
            definition(&VALID.replace("description: d", "description: a\u{7}b\u{2028}"))
                .into_bytes(),
            "the description contains characters that are not allowed: U+0007, U+2028",
        ),
        (with("read", "strong"), "capabilities must be a [ ] list"),
        (with("[]", "strong"), "capabilities must not be empty"),
        (
            with("[read, fly, swim]", "strong"),
            "unknown capabilities: fly, swim",
        ),
        (with("[read]", "huge"), "unknown tier \"huge\""),
        (
            valid_and("includes: glossary"),
            "includes must be a [ ] list",
        ),
        (
            valid_and("includes: [../escape]"),
            "`../escape` is not a fragment name: ASCII lowercase letters, digits and `-`, \
             starting with a letter or digit",
        ),
        (
            valid_and("includes: [shared, shared]"),
            "fragment `shared` is included twice",
        ),
    ];
    for (source, message) in cases {
        let error = parse_stage_definition("plan", &source).unwrap_err();
        assert_eq!(error.to_string(), message);
    }
}

/// The capabilities `stage_capabilities` gives for `files`, stage file texts by name.
fn declared(files: &BTreeMap<String, String>) -> BTreeMap<String, Vec<Capability>> {
    stage_capabilities(|name| {
        files
            .get_key_value(name)
            .map(|(path, text)| (path.clone(), text.as_bytes()))
    })
    .unwrap()
}

/// A stage file's name and its text, declaring `capabilities`.
fn stage_file(stage: &str, capabilities: &str) -> (String, String) {
    let text = definition(&format!(
        "name: {stage}\ndescription: d\ncapabilities: {capabilities}\ntier: light\n"
    ));
    (format!("pipelines/agents/{stage}.md"), text)
}

#[test]
fn stage_capabilities_gives_every_stage_its_declared_list() {
    use Capability::{Edit, Read, Search, Shell};
    let stages: [(&str, &str, Vec<Capability>); 14] = [
        ("analyse", "[read]", vec![Read]),
        ("assess", "[search]", vec![Search]),
        ("assess-decomposition", "[shell]", vec![Shell]),
        ("decompose", "[edit]", vec![Edit]),
        (
            "decomposition-review",
            "[search, shell]",
            vec![Search, Shell],
        ),
        ("design", "[read, search]", vec![Read, Search]),
        ("design-review", "[shell, read]", vec![Shell, Read]),
        ("gates", "[search, read]", vec![Search, Read]),
        (
            "implement",
            "[read, search, shell, edit]",
            vec![Read, Search, Shell, Edit],
        ),
        ("landing", "[read, read]", vec![Read, Read]),
        ("merge-triage", "[read, shell]", vec![Read, Shell]),
        ("plan", "[read, search, shell]", vec![Read, Search, Shell]),
        ("plan-review", "[search, edit]", vec![Search, Edit]),
        ("review", "[edit, shell]", vec![Edit, Shell]),
    ];
    let files: BTreeMap<String, String> = stages
        .iter()
        .map(|(stage, list, _)| stage_file(stage, list))
        .collect();
    let mut expected_files = STAGE_FILES.to_vec();
    expected_files.sort_unstable();
    assert_eq!(
        files.keys().map(String::as_str).collect::<Vec<_>>(),
        expected_files
    );
    let expected: BTreeMap<String, Vec<Capability>> = stages
        .into_iter()
        .map(|(stage, _, capabilities)| (stage.to_owned(), capabilities))
        .collect();
    assert_eq!(declared(&files), expected);
}

#[test]
fn stage_capabilities_leaves_out_an_absent_stage() {
    let files = BTreeMap::from([stage_file("plan", "[read]")]);
    assert_eq!(
        declared(&files),
        BTreeMap::from([("plan".to_owned(), vec![Capability::Read])])
    );
    assert_eq!(declared(&BTreeMap::new()), BTreeMap::new());
}

#[test]
fn opens_with_frontmatter_tells_a_stage_file_from_other_markdown() {
    assert!(opens_with_frontmatter(definition(VALID).as_bytes()));
    assert!(opens_with_frontmatter(b"---\r\nname: plan\r\n---\r\n"));
    // A README-like text and a frontmatter-less fragment are not stage files.
    assert!(!opens_with_frontmatter(b"# Stage definitions\n\n---\n"));
    assert!(!opens_with_frontmatter(b"Triage instructions.\n"));
    assert!(!opens_with_frontmatter(b"--- \nname: plan\n---\n"));
    assert!(!opens_with_frontmatter(b""));
}
