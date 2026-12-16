//! Tests of stage rendering: one case per rule, fragments as `render-agents-selftest.py` checks
//! them, the agent precedence, reads from the trusted store only, and the agent a settings
//! document names, through the repository's view of the project config.

use std::ffi::OsStr;
use std::path::PathBuf;

use std::future::{Future, ready};

use mintswarm_config::{
    CONFIG_FILE, LocationReader, RepoConfig, RepoView, load_project_config, load_project_setup,
    load_repo_config, parse_yaml,
};
use mintswarm_domain::hosting::RepoReadError;
use mintswarm_domain::ids::{RepoKey, RevId};
use mintswarm_domain::permissions::Capability;
use mintswarm_domain::project::{Location, ProjectRecord};
use mintswarm_domain::vcs::{RefOrId, Remote, RepoPath, Vcs};
use mintswarm_rules::binding::digest;
use serde_json::{Value, json};
use tempfile::TempDir;

use super::render::{
    Agent, CONVENTIONS, Frontmatter, RenderError, Tier, body_line, check_fragments, choose_agent,
    fragment_path, fragment_text, parse, render, splice,
};
use crate::exec::git::tests::{
    SETUP_LOCATION, fixture_command, git_probe, run_fixture, setup_yaml, text,
};
use crate::exec::git::{GitLocationReader, GitStore, store_path};

/// A definition of `plan` with `frontmatter` lines and a body.
fn definition(frontmatter: &str) -> String {
    format!("---\n{frontmatter}---\nbody\n")
}

const VALID: &str = "name: plan\ndescription: d\ncapabilities: [read, shell]\ntier: strong\n";

#[test]
fn a_valid_definition_parses() {
    let (frontmatter, body) = parse("plan", definition(VALID).as_bytes()).unwrap();
    assert_eq!(
        frontmatter,
        Frontmatter {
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
    let (frontmatter, body) = parse("plan", source.as_bytes()).unwrap();
    assert_eq!(frontmatter.tier, Tier::Light);
    assert_eq!(body, "line one\r\nline two\r\n");
}

#[test]
fn values_are_not_trimmed() {
    let source = definition("name: plan\ndescription: d\ncapabilities: [read]\ntier: strong \n");
    assert!(matches!(
        parse("plan", source.as_bytes()),
        Err(RenderError::UnknownTier(_))
    ));
}

#[test]
fn empty_capability_items_are_dropped_and_duplicates_kept() {
    let source = definition("name: plan\ndescription: d\ncapabilities: [read, ]\ntier: strong\n");
    let (frontmatter, _) = parse("plan", source.as_bytes()).unwrap();
    assert_eq!(frontmatter.capabilities, vec![Capability::Read]);
    let source =
        definition("name: plan\ndescription: d\ncapabilities: [read,read]\ntier: strong\n");
    let (frontmatter, _) = parse("plan", source.as_bytes()).unwrap();
    assert_eq!(
        frontmatter.capabilities,
        vec![Capability::Read, Capability::Read]
    );
}

#[test]
fn a_closing_line_at_the_end_gives_an_empty_body() {
    let source = format!("---\n{VALID}---");
    let (_, body) = parse("plan", source.as_bytes()).unwrap();
    assert_eq!(body, "");
}

#[test]
fn comments_blank_lines_and_python_white_space_are_skipped() {
    // U+001C–U+001F are white space to Python's `str.isspace`, not to Rust's.
    let source = definition(&format!(
        "# a comment\n\n   \n\u{1f}\n\u{1c}# indented comment\n{VALID}"
    ));
    let (frontmatter, _) = parse("plan", source.as_bytes()).unwrap();
    assert_eq!(frontmatter.name, "plan");
    // Capability items are stripped of the same white space.
    let source =
        definition("name: plan\ndescription: d\ncapabilities: [\u{1e}read\u{1d}]\ntier: strong\n");
    let (frontmatter, _) = parse("plan", source.as_bytes()).unwrap();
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
        match parse("plan", definition(&lines).as_bytes()) {
            Err(RenderError::MissingKeys(missing)) => assert_eq!(missing, vec![key]),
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
                parse("plan", source.as_bytes()),
                Err(RenderError::CapabilitiesEmpty)
            ),
            "{list}"
        );
    }
}

#[test]
fn a_name_other_than_the_file_name_is_rejected() {
    assert!(matches!(
        parse("review", definition(VALID).as_bytes()),
        Err(RenderError::NameMismatch { .. })
    ));
}

/// Whether an error is the one a case expects.
type Expected = fn(&RenderError) -> bool;

#[test]
fn every_other_rule_is_rejected() {
    let cases: Vec<(Vec<u8>, Expected)> = vec![
        (b"---\n\xff\n---\n".to_vec(), |e| {
            matches!(e, RenderError::NotUtf8)
        }),
        (format!("--\n{VALID}---\n").into_bytes(), |e| {
            matches!(e, RenderError::NoOpening)
        }),
        (definition("name:plan\n").into_bytes(), |e| {
            matches!(e, RenderError::NotKeyValue { line: 2 })
        }),
        (
            definition(&format!("{VALID}model: opus\n")).into_bytes(),
            |e| matches!(e, RenderError::UnknownKey { line: 6, key } if key == "model"),
        ),
        (
            definition(&format!("{VALID}tier: light\n")).into_bytes(),
            |e| matches!(e, RenderError::DuplicateKey { line: 6, key } if key == "tier"),
        ),
        (format!("---\n{VALID}").into_bytes(), |e| {
            matches!(e, RenderError::NoClosing)
        }),
        (
            definition(
                "name: plan\ndescription: a\u{7}b\u{2028}\tc\ncapabilities: [read]\ntier: strong\n",
            )
            .into_bytes(),
            |e| matches!(e, RenderError::DescriptionCharacters(chars) if chars == &['\u{7}', '\u{2028}']),
        ),
        (
            definition("name: plan\ndescription: d\ncapabilities: read\ntier: strong\n")
                .into_bytes(),
            |e| matches!(e, RenderError::CapabilitiesNotList),
        ),
        (
            definition("name: plan\ndescription: d\ncapabilities: [read, fly]\ntier: strong\n")
                .into_bytes(),
            |e| matches!(e, RenderError::UnknownCapabilities(names) if names == &["fly"]),
        ),
        (
            definition("name: plan\ndescription: d\ncapabilities: [read]\ntier: huge\n")
                .into_bytes(),
            |e| matches!(e, RenderError::UnknownTier(tier) if tier == "huge"),
        ),
    ];
    for (source, expected) in cases {
        let error = parse("plan", &source).unwrap_err();
        assert!(expected(&error), "{error:?}");
    }
}

#[test]
fn rules_are_checked_in_python_order() {
    // A missing key is reported before a name mismatch, which is reported before the rest.
    let source = definition("name: other\ndescription: \u{0}\ncapabilities: x\n");
    assert!(matches!(
        parse("plan", source.as_bytes()),
        Err(RenderError::MissingKeys(_))
    ));
    let source = definition("name: other\ndescription: \u{0}\ncapabilities: x\ntier: x\n");
    assert!(matches!(
        parse("plan", source.as_bytes()),
        Err(RenderError::NameMismatch { .. })
    ));
    let source = definition("name: plan\ndescription: \u{0}\ncapabilities: x\ntier: x\n");
    assert!(matches!(
        parse("plan", source.as_bytes()),
        Err(RenderError::DescriptionCharacters(_))
    ));
    let source = definition("name: plan\ndescription: d\ncapabilities: x\ntier: x\n");
    assert!(matches!(
        parse("plan", source.as_bytes()),
        Err(RenderError::CapabilitiesNotList)
    ));
    let source =
        definition("name: plan\ndescription: d\ncapabilities: [read]\ntier: x\nincludes: x\n");
    assert!(matches!(
        parse("plan", source.as_bytes()),
        Err(RenderError::UnknownTier(_))
    ));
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
        let error = parse("plan", &source).unwrap_err();
        assert_eq!(error.to_string(), message);
    }
}

/// This repository's config, as the snapshot the config crate exports.
fn repository_config() -> RepoConfig {
    load_repo_config(mintswarm_config::test_fixtures::REPO_CONFIG).unwrap()
}

/// The repository of the setup files these tests load, on `main`.
const REPO: &str = "acme/widgets";

/// The record of a setup file for [`REPO`] on `main`.
fn record() -> ProjectRecord {
    load_project_setup(&setup_yaml(REPO, "main"))
        .unwrap()
        .into_record()
        .unwrap()
}

/// Runs a load on a runtime of its own.
fn block_on<F: Future>(future: F) -> F::Output {
    tokio::runtime::Builder::new_current_thread()
        .build()
        .unwrap()
        .block_on(future)
}

/// Files by path, the same at every location and commit.
struct MemoryReader(Vec<(String, Vec<u8>)>);

impl LocationReader for MemoryReader {
    fn read(
        &self,
        _: &Location,
        _: &RevId,
        path: &RepoPath,
    ) -> impl Future<Output = Result<Option<Vec<u8>>, RepoReadError>> + Send {
        ready(Ok(self
            .0
            .iter()
            .find(|(name, _)| name.as_bytes() == path.0.as_slice())
            .map(|(_, bytes)| bytes.clone())))
    }
}

/// This repository's config snapshot, as the view of a project whose locations hold it alone.
fn repository_view() -> RepoView {
    let reader = MemoryReader(vec![(
        format!("{SETUP_LOCATION}/{CONFIG_FILE}"),
        mintswarm_config::test_fixtures::REPO_CONFIG
            .as_bytes()
            .to_vec(),
    )]);
    let record = record();
    let commit = RevId("1111111111111111111111111111111111111111".to_owned());
    let pins = mintswarm_config::Pins {
        definitions: commit.clone(),
        settings: commit,
    };
    let config = block_on(load_project_config(&reader, &record, &pins, None)).unwrap();
    config
        .view(&record.repositories()[0].repo_key)
        .unwrap()
        .clone()
}

/// This repository's config snapshot with its agents replaced: `pipeline.agent` by `default` and each
/// block's `agent` by the one `stages` gives it, every other agent removed.
fn config_with_agents(default: Option<Value>, stages: &[(&str, Value)]) -> RepoConfig {
    let mut value = parse_yaml(mintswarm_config::test_fixtures::REPO_CONFIG).unwrap();
    let pipeline = value["pipeline"].as_object_mut().unwrap();
    pipeline.remove("agent");
    for block in pipeline.values_mut().filter_map(Value::as_object_mut) {
        block.remove("agent");
    }
    if let Some(default) = default {
        pipeline.insert("agent".to_owned(), default);
    }
    for (stage, agent) in stages {
        let block = pipeline.entry(*stage).or_insert_with(|| json!({}));
        block["agent"] = agent.clone();
    }
    RepoConfig::from_value(value).unwrap()
}

fn agent(harness: &str, model: &str, effort: Option<&str>) -> Agent {
    Agent {
        harness: harness.to_owned(),
        model: model.to_owned(),
        effort: effort.map(str::to_owned),
    }
}

#[test]
fn this_repository_chooses_per_key() {
    let config = repository_config();
    assert_eq!(
        choose_agent(&config, "assess", Tier::Strong).unwrap(),
        agent("claude", "sonnet", Some("high"))
    );
    assert_eq!(
        choose_agent(&config, "gates", Tier::Light).unwrap(),
        agent("claude", "sonnet", Some("low"))
    );
    assert_eq!(
        choose_agent(&config, "plan", Tier::Light).unwrap(),
        agent("claude", "opus", Some("high"))
    );
}

/// `assess-decomposition` has no block, so it runs on `pipeline.agent`.
#[test]
fn assess_decomposition_gets_the_default_agent() {
    let config = repository_config();
    assert_eq!(
        choose_agent(&config, "assess-decomposition", Tier::Standard).unwrap(),
        agent("claude", "opus", Some("high"))
    );
    let config = config_with_agents(
        Some(json!({"harness": "codex", "model": "o3", "effort": "low"})),
        &[("assess", json!({"model": "sonnet"}))],
    );
    assert_eq!(
        choose_agent(&config, "assess-decomposition", Tier::Strong).unwrap(),
        agent("codex", "o3", Some("low"))
    );
}

#[test]
fn the_tier_gives_the_model_when_none_is_configured() {
    let config = config_with_agents(
        Some(json!({"harness": "claude"})),
        &[("gates", json!({"model": "custom"}))],
    );
    for (tier, model) in [
        (Tier::Strong, "opus"),
        (Tier::Standard, "sonnet"),
        (Tier::Light, "haiku"),
    ] {
        assert_eq!(
            choose_agent(&config, "plan", tier).unwrap(),
            agent("claude", model, None)
        );
    }
    assert_eq!(
        choose_agent(&config, "gates", Tier::Light).unwrap(),
        agent("claude", "custom", None)
    );
}

#[test]
fn the_stage_harness_wins_over_the_default() {
    let config = config_with_agents(
        Some(json!({"harness": "claude", "model": "opus"})),
        &[("review", json!({"harness": "codex", "effort": "medium"}))],
    );
    assert_eq!(
        choose_agent(&config, "review", Tier::Strong).unwrap(),
        agent("codex", "opus", Some("medium"))
    );
}

#[test]
fn a_missing_harness_or_model_is_rejected() {
    let config = config_with_agents(Some(json!({"model": "opus"})), &[]);
    assert!(matches!(
        choose_agent(&config, "plan", Tier::Strong),
        Err(RenderError::NoHarness { .. })
    ));
    let config = config_with_agents(None, &[("plan", json!({"harness": "codex"}))]);
    assert!(matches!(
        choose_agent(&config, "plan", Tier::Strong),
        Err(RenderError::NoModel { harness }) if harness == "codex"
    ));
}

/// A repository with a work tree, and a store to fetch its commits into.
struct Repo {
    /// Keeps the temporary directory alive.
    _dir: TempDir,
    work: PathBuf,
    store: GitStore,
}

impl Repo {
    fn new() -> Repo {
        let dir = TempDir::new().unwrap();
        let work = dir.path().join("work");
        run_fixture(
            fixture_command(None),
            &[
                OsStr::new("init"),
                OsStr::new("--quiet"),
                OsStr::new("--initial-branch=main"),
                work.as_os_str(),
            ],
            b"",
        );
        let path = store_path(&dir.path().join("state"), &RepoKey::new("repo").unwrap());
        let mut store = GitStore::create(&path, &git_probe(Some("2.45.0"))).unwrap();
        store.allow_file_remote();
        Repo {
            _dir: dir,
            work,
            store,
        }
    }

    /// Git in the work tree.
    fn git(&self, args: &[&str]) -> Vec<u8> {
        let mut all = vec!["-C", self.work.to_str().unwrap()];
        all.extend_from_slice(args);
        run_fixture(fixture_command(None), &all, b"")
    }

    fn write(&self, path: &str, bytes: &[u8]) {
        let path = self.work.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, bytes).unwrap();
    }

    /// Commit `files` and fetch the commit into the store.
    fn commit(&self, files: &[(&str, &[u8])]) -> RevId {
        for (path, bytes) in files {
            self.write(path, bytes);
            self.git(&["add", "--", path]);
        }
        self.git(&["commit", "--quiet", "--allow-empty", "-m", "commit"]);
        let id = RevId(text(&self.git(&["rev-parse", "HEAD"])));
        let remote = Remote {
            name: "origin".to_owned(),
            url: format!("file://{}", self.work.display()),
        };
        self.store
            .fetch(&remote, &[RefOrId::Ref("refs/heads/main".to_owned())], None)
            .unwrap();
        id
    }
}

const STAGE_FILE: &str = ".mintswarm/stages/plan.md";

#[test]
fn a_worktree_change_has_no_effect() {
    let repo = Repo::new();
    let committed = definition(VALID);
    let commit = repo.commit(&[
        (STAGE_FILE, committed.as_bytes()),
        (CONVENTIONS, b"conventions\n"),
    ]);
    let changed =
        definition("name: plan\ndescription: changed\ncapabilities: [edit]\ntier: light\n")
            .replace("body", "injected");
    repo.write(STAGE_FILE, changed.as_bytes());
    assert_eq!(
        std::fs::read(repo.work.join(STAGE_FILE)).unwrap(),
        changed.as_bytes()
    );

    let rendered = render(&repo.store, &commit, "plan", &repository_view()).unwrap();
    assert_eq!(rendered.body, "body\n");
    assert_eq!(rendered.frontmatter.description, "d");
    assert_eq!(rendered.instructions, commit);
    assert_eq!(rendered.stage_file.path, STAGE_FILE);
    assert_eq!(rendered.stage_file.sha256, digest(committed.as_bytes()));
    assert_eq!(rendered.conventions.path, CONVENTIONS);
    assert_eq!(rendered.conventions.sha256, digest(b"conventions\n"));
    assert_eq!(rendered.agent, agent("claude", "opus", Some("high")));
}

#[test]
fn render_rejects_bad_names_and_missing_files() {
    let repo = Repo::new();
    let config = repository_view();
    let only_stage = repo.commit(&[(STAGE_FILE, definition(VALID).as_bytes())]);
    assert!(matches!(
        render(&repo.store, &only_stage, "plan", &config),
        Err(RenderError::MissingConventions { .. })
    ));
    assert!(matches!(
        render(&repo.store, &only_stage, "review", &config),
        Err(RenderError::MissingStage { .. })
    ));
    for name in [
        "", "README", "../plan", "plan/x", "1plan", "-plan", "plan.md",
    ] {
        assert!(
            matches!(
                render(&repo.store, &only_stage, name, &config),
                Err(RenderError::InvalidName(_))
            ),
            "{name:?}"
        );
    }
    let absent = RevId("0123456789abcdef0123456789abcdef01234567".to_owned());
    assert!(matches!(
        render(&repo.store, &absent, "plan", &config),
        Err(RenderError::Store { .. })
    ));
}

#[test]
fn render_gives_a_definition_error_its_own_text() {
    let repo = Repo::new();
    let stage = definition(&VALID.replace("[read, shell]", "[fly]"));
    let commit = repo.commit(&[
        (STAGE_FILE, stage.as_bytes()),
        (CONVENTIONS, b"conventions\n"),
    ]);
    let error = render(&repo.store, &commit, "plan", &repository_view()).unwrap_err();
    assert_eq!(error.to_string(), "unknown capabilities: fly");
}

/// `names` as owned strings.
fn names(names: &[&str]) -> Vec<String> {
    names.iter().map(|name| (*name).to_owned()).collect()
}

#[test]
fn a_fragment_replaces_its_marker() {
    let body = splice(
        "# Probe\n\n<!-- fragment: shared -->\n\n## Output\n",
        8,
        &names(&["shared"]),
        &names(&["## Shared\n\nShared text."]),
    )
    .unwrap();
    assert_eq!(body, "# Probe\n\n## Shared\n\nShared text.\n\n## Output\n");
}

#[test]
fn fragments_without_a_marker_follow_the_body_in_includes_order() {
    let body = splice(
        "# Probe\n\nBody.\n\n\n",
        8,
        &names(&["second", "first"]),
        &names(&["Second.", "First."]),
    )
    .unwrap();
    assert_eq!(body, "# Probe\n\nBody.\n\nSecond.\n\nFirst.\n");
}

#[test]
fn a_marker_and_an_appended_fragment_mix() {
    let body = splice(
        "# Probe\n<!-- fragment: late -->\nEnd.\n",
        8,
        &names(&["early", "late"]),
        &names(&["Early.", "Late."]),
    )
    .unwrap();
    assert_eq!(body, "# Probe\nLate.\nEnd.\n\nEarly.\n");
}

#[test]
fn a_marker_keeps_its_line_cr() {
    let body = splice(
        "a\r\n<!-- fragment: shared -->\r\nb\r\n",
        8,
        &names(&["shared"]),
        &names(&["Shared."]),
    )
    .unwrap();
    assert_eq!(body, "a\r\nShared.\r\nb\r\n");
}

#[test]
fn a_stage_without_fragments_keeps_its_body() {
    let body = "# Probe\n\nBody without fragments.\n\n";
    assert_eq!(splice(body, 8, &[], &[]).unwrap(), body);
    let source = definition(&format!("{VALID}includes: []\n"));
    let (frontmatter, parsed) = parse("plan", source.as_bytes()).unwrap();
    assert!(frontmatter.includes.is_empty());
    assert_eq!(parsed, "body\n");
}

#[test]
fn includes_parses_like_capabilities() {
    let source = definition(&format!("{VALID}includes: [glossary, , other-1]\n"));
    let (frontmatter, _) = parse("plan", source.as_bytes()).unwrap();
    assert_eq!(frontmatter.includes, names(&["glossary", "other-1"]));
}

#[test]
fn includes_errors_are_rejected() {
    let cases: Vec<(&str, Expected)> = vec![
        ("includes: glossary\n", |e| {
            matches!(e, RenderError::IncludesNotList)
        }),
        (
            "includes: [../escape]\n",
            |e| matches!(e, RenderError::InvalidFragmentName(name) if name == "../escape"),
        ),
        (
            "includes: [-x]\n",
            |e| matches!(e, RenderError::InvalidFragmentName(name) if name == "-x"),
        ),
        (
            "includes: [shared, shared]\n",
            |e| matches!(e, RenderError::IncludedTwice(name) if name == "shared"),
        ),
    ];
    for (line, expected) in cases {
        let source = definition(&format!("{VALID}{line}"));
        let error = parse("plan", source.as_bytes()).unwrap_err();
        assert!(expected(&error), "{line}: {error:?}");
    }
}

#[test]
fn a_marker_for_a_fragment_not_included_is_rejected_at_its_line() {
    let source = definition(&format!("{VALID}includes: [shared]\n"))
        .replace("body\n", "# Probe\n<!-- fragment: stray -->\n");
    let (frontmatter, body) = parse("plan", source.as_bytes()).unwrap();
    let error = splice(
        &body,
        body_line(&source, &body),
        &frontmatter.includes,
        &names(&["Shared."]),
    )
    .unwrap_err();
    assert!(
        matches!(&error, RenderError::MarkerNotIncluded { line: 9, name } if name == "stray"),
        "{error:?}"
    );
    assert_eq!(
        error.to_string(),
        "line 9: marker for fragment `stray`, which is not in includes"
    );
}

#[test]
fn a_second_marker_is_rejected() {
    let error = splice(
        "<!-- fragment: shared -->\n<!-- fragment: shared -->\n",
        8,
        &names(&["shared"]),
        &names(&["Shared."]),
    )
    .unwrap_err();
    assert!(
        matches!(&error, RenderError::SecondMarker { line: 9, name } if name == "shared"),
        "{error:?}"
    );
}

#[test]
fn a_fragment_text_drops_its_trailing_line_ends_and_has_no_frontmatter() {
    let path = fragment_path("shared");
    assert_eq!(fragment_text(&path, b"Shared.\r\n\n").unwrap(), "Shared.");
    assert!(matches!(
        fragment_text(&path, b"---\nname: shared\n---\nShared.\n"),
        Err(RenderError::FragmentFrontmatter { .. })
    ));
    assert!(matches!(
        fragment_text(&path, b"\xff\n"),
        Err(RenderError::FragmentNotUtf8 { .. })
    ));
}

#[test]
fn render_splices_the_fragments_and_binds_them() {
    let repo = Repo::new();
    let stage = definition(&format!("{VALID}includes: [shared]\n"))
        .replace("body\n", "# Probe\n<!-- fragment: shared -->\n");
    let shared_path = fragment_path("shared");
    let commit = repo.commit(&[
        (STAGE_FILE, stage.as_bytes()),
        (CONVENTIONS, b"conventions\n"),
        (&shared_path, b"Shared.\n"),
    ]);
    let rendered = render(&repo.store, &commit, "plan", &repository_view()).unwrap();
    assert_eq!(rendered.body, "# Probe\nShared.\n");
    assert_eq!(rendered.fragments.len(), 1);
    assert_eq!(rendered.fragments[0].path, shared_path);
    assert_eq!(rendered.fragments[0].sha256, digest(b"Shared.\n"));
    check_fragments(&repo.store, &commit).unwrap();
}

#[test]
fn render_rejects_a_missing_fragment() {
    let repo = Repo::new();
    let stage = definition(&format!("{VALID}includes: [absent]\n"));
    let commit = repo.commit(&[
        (STAGE_FILE, stage.as_bytes()),
        (CONVENTIONS, b"conventions\n"),
    ]);
    let error = render(&repo.store, &commit, "plan", &repository_view()).unwrap_err();
    assert_eq!(
        error.to_string(),
        "includes fragment `absent`, but .mintswarm/stages/fragments/absent.md does not exist"
    );
}

#[test]
fn check_fragments_rejects_an_orphan_and_a_bad_file_name() {
    let repo = Repo::new();
    let commit = repo.commit(&[
        (STAGE_FILE, definition(VALID).as_bytes()),
        (".mintswarm/stages/fragments/unused.md", b"Unused.\n"),
    ]);
    let error = check_fragments(&repo.store, &commit).unwrap_err();
    assert_eq!(
        error.to_string(),
        ".mintswarm/stages/fragments/unused.md: fragment `unused` is included by no stage"
    );
    let repo = Repo::new();
    let commit = repo.commit(&[
        (STAGE_FILE, definition(VALID).as_bytes()),
        (".mintswarm/stages/fragments/Bad.md", b"Bad.\n"),
    ]);
    assert!(matches!(
        check_fragments(&repo.store, &commit),
        Err(RenderError::InvalidFragmentName(name)) if name == "Bad"
    ));
}

#[test]
fn render_takes_the_agent_a_settings_document_names() {
    let repo = Repo::new();
    let at = |name: &str| format!("{SETUP_LOCATION}/{name}");
    let settings = "pipeline:
  agent: { harness: claude, model: opus }
  plan:
    agent: { harness: codex, model: gpt-5, effort: high }
    approval:
      mode: human
      limits: { files: 10, lines: 500, new_files: 3 }
  plan-review: { max_rounds: 3 }
  design-review: { max_rounds: 3 }
  decomposition-review: { max_rounds: 3 }
  review: { max_rounds: 5 }
  landing:
    mode: human
    footprint: { lines_factor: 1.5 }
";
    let record = record();
    let repository = &record.repositories()[0];
    let commit = repo.commit(&[
        (STAGE_FILE, definition(VALID).as_bytes()),
        (CONVENTIONS, b"conventions\n"),
        (&at("definitions.yaml"), b"{}\n"),
        (
            &at(&format!("repositories/{}.yaml", repository.repo_key)),
            b"components:\n  runner:\n    paths: [\"src/**\"]\n",
        ),
        (&at("settings.yaml"), settings.as_bytes()),
        (&at("mappings/default.yaml"), b"{}\n"),
    ]);
    let reader = GitLocationReader::new(&repo.store, repository);
    let pins = mintswarm_config::Pins {
        definitions: commit.clone(),
        settings: commit.clone(),
    };
    let config = block_on(load_project_config(&reader, &record, &pins, None)).unwrap();
    let view = config.view(&repository.repo_key).unwrap();
    let rendered = render(&repo.store, &commit, "plan", view).unwrap();
    assert_eq!(rendered.agent, agent("codex", "gpt-5", Some("high")));
    assert_eq!(
        rendered.agent,
        choose_agent(view.config(), "plan", Tier::Strong).unwrap()
    );
}
