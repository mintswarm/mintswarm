//! The decision on one tool call: tools, paths, searches, shell commands and the traces.

#![cfg(test)]

use std::collections::BTreeMap;

use mintswarm_domain::permissions::{
    AskReason, Capability, Ceiling, CeilingFile, CommandDigest, CommandReading, Decision,
    DeclaredCapabilities, Effect, GrantFile, Harness, ItemRule, ItemRuleTarget, Matcher, Policy,
    ResolvedPath, SearchUse, ShellCommands, ShellMatcher, ShellUse, Step, ToolCall, ToolInput,
    Trace, Unclassified, build_policy, received_command,
};
use serde_json::json;

const AGENT: &str = "implementer";
const CEILING: &str = ".mintswarm/ceiling.yaml";
const WORKTREE: &str = "/work/wt";
const PATH_TOOLS: [(&str, Capability); 3] = [
    ("Read", Capability::Read),
    ("Grep", Capability::Search),
    ("Edit", Capability::Edit),
];

/// A policy for [`AGENT`], and what a decision needs beside it.
struct World {
    policy: Policy,
    harness: Harness,
    items: Vec<ItemRule>,
}

impl World {
    /// The agent has `capabilities`; `ceiling` and `grants` are denies, and `allows` shell allow
    /// grants.
    fn new(
        capabilities: &[Capability],
        ceiling: &[(Capability, &str)],
        grants: &[(Capability, &str)],
        allows: &[&str],
    ) -> World {
        let declared = DeclaredCapabilities {
            file: "stages/implementer.md".into(),
            capabilities: capabilities.iter().copied().collect(),
        };
        let mut limit = Ceiling::open();
        for &(capability, text) in ceiling {
            let matcher = Matcher::parse(capability, text, false).expect("a matcher");
            limit.deny.entry(capability).or_default().push(matcher);
        }
        let ceiling = CeilingFile {
            path: CEILING.into(),
            blob: "c".repeat(64),
            ceiling: limit,
        };
        let denies = grants.iter().map(|&(c, text)| (Effect::Deny, c, text));
        let allows = allows
            .iter()
            .map(|&text| (Effect::Allow, Capability::Shell, text));
        let grants = denies
            .chain(allows)
            .map(|(effect, capability, text)| {
                let document = json!({"version": 1, "effect": effect, "match": text});
                let grant = GrantFile::from_value("a".repeat(64), document);
                (grant_path(capability, text), grant)
            })
            .collect();
        let capabilities = BTreeMap::from([(AGENT.to_owned(), declared)]);
        let build = build_policy(&capabilities, Some(&ceiling), &grants);
        assert!(build.errors.iter().all(|error| error.is_tolerated()));
        assert!(build.dropped.is_empty(), "{:#?}", build.errors);
        World {
            policy: build.policy,
            harness: Harness {
                tools: [("Glob", Capability::Search), ("Bash", Capability::Shell)]
                    .into_iter()
                    .chain(PATH_TOOLS)
                    .map(|(tool, capability)| (tool.to_owned(), capability))
                    .collect(),
                ..Harness::default()
            },
            items: Vec::new(),
        }
    }

    /// An agent with every capability and no rule.
    fn open() -> World {
        World::new(Capability::ALL, &[], &[], &[])
    }

    fn outputs(mut self, directories: &[&str]) -> World {
        self.harness.output_directories = directories.iter().map(|d| resolved(d)).collect();
        self
    }

    fn credentials(mut self, files: &[&str]) -> World {
        self.harness.credential_files = files.iter().map(|f| resolved(f)).collect();
        self
    }

    fn items(mut self, items: &[ItemRule]) -> World {
        self.items = items.to_vec();
        self
    }

    fn call(&self, tool: &str, input: ToolInput) -> Decision {
        let tool = tool.to_owned();
        let call = ToolCall { tool, input };
        let worktree = resolved(WORKTREE);
        self.policy
            .decide(AGENT, &call, &worktree, &self.harness, &self.items)
    }

    /// Uses `path` with `tool`, as the root of a search for a search tool.
    fn path(&self, tool: &str, path: &str) -> Decision {
        let path = resolved(path);
        let input = if self.harness.tools[tool] == Capability::Search {
            ToolInput::Search(SearchUse {
                root: path,
                glob: None,
            })
        } else {
            ToolInput::Path(path)
        };
        self.call(tool, input)
    }

    /// Decides a raw command, and checks that the plane's entry agrees.
    fn shell(&self, raw: &str) -> Decision {
        let command = ShellUse::read(raw);
        let decision = self.call("Bash", ToolInput::Shell(command.clone()));
        assert_eq!(self.received(&command), decision, "{raw:?}");
        decision
    }

    fn received(&self, command: &ShellUse) -> Decision {
        self.policy.decide_shell(AGENT, command, &self.items)
    }
}

fn grant_path(capability: Capability, text: &str) -> String {
    let matcher = Matcher::parse(capability, text, false).expect("a matcher");
    format!("permissions/{AGENT}/{capability}/{}", matcher.file_name())
}

fn resolved(path: &str) -> ResolvedPath {
    ResolvedPath::parse(path).expect("a resolved path")
}

fn allowed(step: Step) -> Decision {
    Decision::Allow(Trace::Step(step))
}

fn denied(step: Step) -> Decision {
    Decision::Deny(Trace::Step(step))
}

/// The source path of the rule that denied, or `None` for any other decision.
fn denying_path(decision: &Decision) -> Option<&str> {
    match decision {
        Decision::Deny(trace) => trace.source_path(),
        _ => None,
    }
}

fn item(effect: Effect, text: &str, exact: bool) -> ItemRule {
    let matcher = ShellMatcher::parse(text, exact).expect("a shell matcher");
    ItemRule {
        effect,
        target: ItemRuleTarget::Matcher(matcher),
        message: None,
    }
}

fn raw(effect: Effect, command: &str) -> ItemRule {
    ItemRule {
        effect,
        target: ItemRuleTarget::Raw(CommandDigest::of(command)),
        message: None,
    }
}

// Tools.

#[test]
fn job_tools_and_todo_write_are_always_allowed() {
    let mut world = World::new(&[], &[], &[], &[]);
    world.harness.tools.clear();
    for tool in [
        "mcp__mintswarm-job__save_memory",
        "mcp__mintswarm-job__recall",
    ] {
        assert_eq!(world.call(tool, ToolInput::Other), allowed(Step::JobTool));
    }
    let decision = world.call("TodoWrite", ToolInput::Other);
    assert_eq!(decision, allowed(Step::TodoList));
}

#[test]
fn shell_companions_need_shell() {
    for tool in ["BashOutput", "KillShell"] {
        let with = World::new(&[Capability::Shell], &[], &[], &[]);
        let decision = with.call(tool, ToolInput::Other);
        assert_eq!(decision, allowed(Step::ShellCompanion));
        let without = World::new(&[Capability::Read], &[], &[], &[]);
        let decision = without.call(tool, ToolInput::Other);
        assert_eq!(decision, denied(Step::NoCapability));
    }
}

#[test]
fn fixed_denials_hold_whatever_the_table_says() {
    let mut world = World::open();
    for (tool, step) in [
        (
            "mcp__mintswarm-job__permission_prompt",
            Step::PermissionPrompt,
        ),
        ("Task", Step::ForbiddenTool),
        ("WebFetch", Step::ForbiddenTool),
        ("WebSearch", Step::ForbiddenTool),
        ("NotebookEdit", Step::ForbiddenTool),
        ("mcp__github__create_issue", Step::OtherServer),
    ] {
        world.harness.tools.insert(tool.into(), Capability::Read);
        let input = ToolInput::Path(resolved("/work/wt/a"));
        assert_eq!(world.call(tool, input), denied(step), "{tool}");
    }
}

#[test]
fn another_server_is_not_the_job_mcp() {
    let world = World::open();
    for tool in [
        "mcp__mintswarm-job__x__tool",
        // The tool `x` of a server `mintswarm-job_`.
        "mcp__mintswarm-job___x",
        "mcp__mintswarm-job__",
        "mcp__mintswarm-jobs__recall",
        "mcp__mintswarm-job",
    ] {
        let decision = world.call(tool, ToolInput::Other);
        assert_eq!(decision, denied(Step::OtherServer), "{tool}");
    }
}

#[test]
fn a_tool_missing_from_the_table_is_denied() {
    let world = World::open();
    for tool in ["MultiEdit", "read", "bash", ""] {
        let decision = world.call(tool, ToolInput::Path(resolved("/work/wt/a")));
        assert_eq!(decision, denied(Step::UnknownTool), "{tool:?}");
    }
}

#[test]
fn a_missing_capability_is_denied() {
    for &missing in Capability::ALL {
        let mut others = Capability::ALL.to_vec();
        others.retain(|&capability| capability != missing);
        let world = World::new(&others, &[], &[], &[]);
        let decision = match PATH_TOOLS.iter().find(|(_, c)| *c == missing) {
            Some((tool, _)) => world.path(tool, "/work/wt/a"),
            None => world.shell("ls"),
        };
        let Decision::Deny(trace) = decision else {
            panic!("{missing} is denied");
        };
        assert_eq!(trace.to_string(), "no capability");
    }
}

#[test]
fn an_unknown_agent_is_denied() {
    let world = World::open();
    let (worktree, command) = (resolved(WORKTREE), ShellUse::read("ls"));
    for (tool, input) in [
        ("Read", ToolInput::Path(resolved("/work/wt/a"))),
        ("Bash", ToolInput::Shell(command.clone())),
        ("BashOutput", ToolInput::Other),
    ] {
        let tool = tool.to_owned();
        let call = ToolCall { tool, input };
        let decision = world
            .policy
            .decide("reviewer", &call, &worktree, &world.harness, &[]);
        assert_eq!(decision, denied(Step::UnknownAgent));
    }
    let decision = world.policy.decide_shell("reviewer", &command, &[]);
    assert_eq!(decision, denied(Step::UnknownAgent));
}

#[test]
fn an_input_that_does_not_fit_is_denied() {
    let world = World::open();
    let path = || ToolInput::Path(resolved("/work/wt/a"));
    let search = || {
        ToolInput::Search(SearchUse {
            root: resolved(WORKTREE),
            glob: None,
        })
    };
    let shell = || ToolInput::Shell(ShellUse::read("ls"));
    for (tool, inputs) in [
        ("Read", [search(), shell(), ToolInput::Other]),
        ("Edit", [search(), shell(), ToolInput::Other]),
        ("Grep", [path(), shell(), ToolInput::Other]),
        ("Bash", [path(), search(), ToolInput::Other]),
    ] {
        for input in inputs {
            assert_eq!(world.call(tool, input), denied(Step::UnfitInput), "{tool}");
        }
    }
}

// Paths.

#[test]
fn unnormalised_paths_do_not_parse() {
    for path in [
        "/work/wt/src/../.git",
        "/work/wt/./.git",
        "/work/wt/.git/",
        "/work//wt",
        "//work",
        "work/wt",
        "",
    ] {
        assert_eq!(ResolvedPath::parse(path), None, "{path:?}");
    }
    for path in ["/", "/work", "/work/..a"] {
        assert_eq!(resolved(path).to_string(), path);
    }
}

#[test]
fn a_path_is_related_to_a_directory_by_whole_segments() {
    let relative = |path: &str, directory: &str| {
        let path = resolved(path).relative_to(&resolved(directory))?;
        Some(path.as_str().to_owned())
    };
    assert_eq!(relative("/a/b/c", "/a").as_deref(), Some("b/c"));
    assert_eq!(relative("/a", "/a").as_deref(), Some(""));
    assert_eq!(relative("/a", "/").as_deref(), Some("a"));
    assert_eq!(relative("/", "/").as_deref(), Some(""));
    for (path, directory) in [("/ab", "/a"), ("/a", "/a/b"), ("/", "/a"), ("/A", "/a")] {
        assert_eq!(relative(path, directory), None, "{path} in {directory}");
    }
}

#[test]
fn paths_outside_the_worktree_are_denied() {
    let world = World::open().outputs(&["/out"]);
    for (tool, _) in PATH_TOOLS {
        for path in [
            "/work/wt-other/a",
            "/work/wt-other",
            "/work/repo/.git",
            "/work/repo/.git/config",
            "/work",
            "/",
            "/etc/passwd",
            "/out-other/a",
        ] {
            let decision = world.path(tool, path);
            assert_eq!(decision, denied(Step::OutsideWorktree), "{tool} {path}");
        }
    }
}

#[test]
fn output_directories_are_read_only() {
    let world = World::open().outputs(&["/tmp/one", "/tmp/out"]);
    for path in ["/tmp/out", "/tmp/out/a/b"] {
        for tool in ["Read", "Grep"] {
            assert_eq!(world.path(tool, path), allowed(Step::OutputDirectory));
        }
        assert_eq!(world.path("Edit", path), denied(Step::OutputDirectoryEdit));
    }
}

#[test]
fn credential_files_are_denied_everywhere() {
    let files = [
        "/home/a/.credentials.json",
        "/out/auth.json",
        "/work/wt/h/auth.json",
    ];
    let world = World::open().outputs(&["/out"]).credentials(&files);
    for file in files {
        for (tool, _) in PATH_TOOLS {
            assert_eq!(world.path(tool, file), denied(Step::CredentialFile));
        }
    }
    for root in ["/out", "/work/wt", "/work/wt/h", "/home", "/"] {
        for tool in ["Grep", "Glob"] {
            let decision = world.path(tool, root);
            assert_eq!(decision, denied(Step::CredentialFile), "{tool} {root}");
        }
    }
    assert_eq!(
        world.path("Grep", "/work/wt/src"),
        allowed(Step::UndeniedPath)
    );
    assert_eq!(
        world.path("Read", "/work/wt/h/auth.json5"),
        allowed(Step::UndeniedPath)
    );
}

#[test]
fn the_git_directory_is_not_editable() {
    let world = World::open();
    for path in ["/work/wt/.git", "/work/wt/.git/hooks/pre-commit"] {
        assert_eq!(world.path("Edit", path), denied(Step::GitDirectory));
        assert_eq!(world.path("Read", path), allowed(Step::UndeniedPath));
    }
    for path in ["/work/wt/.gitignore", "/work/wt/.github/a"] {
        assert_eq!(world.path("Edit", path), allowed(Step::UndeniedPath));
    }
}

#[test]
fn a_matching_deny_denies_each_path_use() {
    for (tool, capability) in PATH_TOOLS {
        let rule = [(capability, "**/.env")];
        let by_ceiling = World::new(Capability::ALL, &rule, &[], &[]);
        let by_grant = World::new(Capability::ALL, &[], &rule, &[]);
        let path = grant_path(capability, "**/.env");
        for (world, source) in [(by_ceiling, CEILING), (by_grant, path.as_str())] {
            for file in ["/work/wt/.env", "/work/wt/a/b/.env"] {
                let Decision::Deny(Trace::Policy(rule)) = world.path(tool, file) else {
                    panic!("{tool} {file} is denied by a rule");
                };
                assert_eq!(rule.capability, capability);
                assert_eq!(rule.matcher.to_string(), "**/.env");
                assert_eq!(rule.source.path(), source);
            }
        }
    }
}

#[test]
fn a_deny_of_one_capability_leaves_the_others() {
    let world = World::new(Capability::ALL, &[(Capability::Read, "**/.env")], &[], &[]);
    let decision = world.path("Edit", "/work/wt/.env");
    assert_eq!(decision, allowed(Step::UndeniedPath));
    let world = World::new(Capability::ALL, &[(Capability::Search, "a")], &[], &[]);
    let decision = world.path("Read", "/work/wt/a");
    assert_eq!(decision, allowed(Step::UndeniedPath));
}

#[test]
fn an_output_directory_in_the_worktree_keeps_its_denies() {
    let deny = [(Capability::Read, "**/.env")];
    let world = World::new(Capability::ALL, &deny, &[], &[]).outputs(&["/work/wt/out"]);
    let decision = world.path("Read", "/work/wt/out/.env");
    assert_eq!(denying_path(&decision), Some(CEILING));
    assert_eq!(
        world.path("Read", "/work/wt/out/a"),
        allowed(Step::UndeniedPath)
    );
    for path in ["/work/wt/out", "/work/wt/out/a"] {
        let decision = world.path("Edit", path);
        assert_eq!(decision, denied(Step::OutputDirectoryEdit));
    }
    assert_eq!(
        world.path("Edit", "/work/wt/src/a"),
        allowed(Step::UndeniedPath)
    );
}

#[test]
fn an_output_directory_at_or_above_the_worktree_changes_nothing_in_it() {
    let deny = [(Capability::Read, "**/.env")];
    for output in ["/work/wt", "/work", "/"] {
        let world = World::new(Capability::ALL, &deny, &[], &[]).outputs(&[output]);
        let decision = world.path("Edit", "/work/wt/src/a");
        assert_eq!(decision, allowed(Step::UndeniedPath), "{output}");
        let decision = world.path("Read", "/work/wt/.env");
        assert_eq!(denying_path(&decision), Some(CEILING), "{output}");
        let decision = world.path("Edit", "/work/wt/.git");
        assert_eq!(decision, denied(Step::GitDirectory), "{output}");
    }
}

#[test]
fn a_search_from_above_the_worktree_does_not_go_round_its_rules() {
    let deny = [(Capability::Read, "**")];
    let world = World::new(Capability::ALL, &deny, &[], &[]).outputs(&["/work"]);
    let decision = world.path("Grep", "/work/wt");
    assert_eq!(denying_path(&decision), Some(CEILING));
    let decision = world.path("Grep", "/work");
    assert_eq!(decision, denied(Step::OutsideWorktree));
    let decision = world.path("Grep", "/work/logs");
    assert_eq!(decision, allowed(Step::OutputDirectory));
}

#[test]
fn unmatched_worktree_paths_are_allowed() {
    let deny = PATH_TOOLS.map(|(_, capability)| (capability, "**/.env"));
    let world = World::new(Capability::ALL, &deny, &[], &[]);
    for (tool, _) in PATH_TOOLS {
        for path in ["/work/wt/src/a.rs", "/work/wt/.env.example", "/work/wt/new"] {
            let decision = world.path(tool, path);
            assert_eq!(decision, allowed(Step::UndeniedPath), "{tool} {path}");
        }
    }
    let decision = world.path("Grep", WORKTREE);
    assert_eq!(decision, allowed(Step::UndeniedPath));
}

#[test]
fn a_read_deny_and_a_search_deny_both_guard_a_search_root() {
    for capability in [Capability::Read, Capability::Search] {
        let rule = [(capability, "secrets/**")];
        // A deny grant for the undeclared `read` is kept too.
        for world in [
            World::new(&[Capability::Search], &rule, &[], &[]),
            World::new(&[Capability::Search], &[], &rule, &[]),
        ] {
            for root in ["/work/wt/secrets", "/work/wt/secrets/a"] {
                let decision = world.path("Grep", root);
                assert!(denying_path(&decision).is_some(), "{capability} {root}");
            }
            let decision = world.path("Grep", "/work/wt/src");
            assert_eq!(decision, allowed(Step::UndeniedPath));
        }
    }
    let world = World::new(
        &[Capability::Search],
        &[(Capability::Search, "**")],
        &[],
        &[],
    );
    assert!(denying_path(&world.path("Grep", WORKTREE)).is_some());
}

#[test]
fn escaping_search_globs_are_denied() {
    let world = World::open();
    for (glob, escapes) in [
        ("../*", true),
        ("a/../b", true),
        ("/etc/*", true),
        ("{a,..}/*", true),
        ("{/etc/*,x}", true),
        ("{x,/etc/*}", true),
        ("{{/etc/*,x},y}", true),
        ("{/etc,x}/**/*", true),
        ("{,x}/etc/*", true),
        ("{{,x},y}/etc/*", true),
        ("~/*", true),
        ("{~/*,x}", true),
        (".{.,x}/*", true),
        ("{.,x}./*", true),
        ("{{.,x}.,y}/*", true),
        ("{.,x}{.,y}/*", true),
        (".{,x}./*", true),
        ("src/{x,.}{,y}./*", true),
        ("{,x}{y,}/etc/*", true),
        (r"\/etc/*", true),
        (r".\./*", true),
        (r"{a\},/etc/*}", true),
        ("{[}],/etc/*}", true),
        ("{a[]}],/etc/*}", true),
        ("{a[!]}],/etc/*}", true),
        ("{a[^]}],/etc/*}", true),
        ("[/]etc/*", true),
        ("[.]./*", true),
        (".[.]/*", true),
        ("{[.],x}./*", true),
        ("[~]/*", true),
        ("[._]*", true),
        ("src/[,;]*", true),
        ("[[:punct:]]etc/*", true),
        ("[]a]/*", true),
        ("[]/*", true),
        ("[a", true),
        // A negated class and a range from `-` stand for separators and dots too.
        ("[!a]etc/*", true),
        ("[^a]etc/*", true),
        (".[!a]/*", true),
        ("[--9]etc/*", true),
        ("[a-c--9]etc/*", true),
        ("[_-é]/*", true),
        ("src/{a,/b}", true),
        ("src/**", false),
        ("*.rs", false),
        ("{a,b}/*", false),
        ("src/{a,b}.rs", false),
        ("src/{,a}/b", false),
        ("*.{rs,toml}", false),
        ("[a-z]{.rs,s}/*", false),
        ("app/[id]/page.tsx", false),
        ("[A-Za-z0-9_-]*.rs", false),
        ("{[a-c],x}/[-a]*", false),
        ("a]/*", false),
        ("**/*.{ts,tsx}", false),
        ("{.github,.vscode}/**", false),
        ("**/{package.json,.env}", false),
        ("{./src,./lib}/*", false),
        ("{a.,b}/.c", false),
        ("{.a,.b}/*", false),
        (".{a,b}.rs", false),
        ("{foo,bar}{,-baz}/*.rs", false),
        ("{src,test{,s}}/**/*.rs", false),
        ("a,/b", false),
        ("b~", false),
    ] {
        for tool in ["Glob", "Grep"] {
            let search = SearchUse {
                root: resolved(WORKTREE),
                glob: Some(glob.into()),
            };
            let expected = if escapes {
                denied(Step::EscapingGlob)
            } else {
                allowed(Step::UndeniedPath)
            };
            let decision = world.call(tool, ToolInput::Search(search));
            assert_eq!(decision, expected, "{tool} {glob}");
        }
    }
}

// Shell commands.

#[test]
fn a_deny_wins_over_every_allow() {
    for raw_command in [
        "git push",
        "git push origin main",
        "git push 2>&1",
        "git status && git push",
        "git push origin *",
    ] {
        let allows = [
            raw(Effect::Allow, raw_command),
            item(Effect::Allow, raw_command.split(' ').next().unwrap(), false),
            item(Effect::Allow, "git push", true),
        ];
        let deny = [(Capability::Shell, "git push")];
        let by_ceiling = World::new(Capability::ALL, &deny, &[], &["git status"]);
        let by_grant = World::new(Capability::ALL, &[], &deny, &["git status"]);
        let source = grant_path(Capability::Shell, "git push");
        for (world, path) in [(by_ceiling, CEILING), (by_grant, source.as_str())] {
            let decision = world.items(&allows).shell(raw_command);
            assert_eq!(denying_path(&decision), Some(path), "{raw_command}");
        }

        for rule in [
            item(Effect::Deny, "git push", false),
            raw(Effect::Deny, raw_command),
        ] {
            let mut items = allows.to_vec();
            items.push(rule.clone());
            let world = World::new(Capability::ALL, &[], &[], &["git"]).items(&items);
            let expected = Decision::Deny(Trace::Item(rule));
            assert_eq!(world.shell(raw_command), expected, "{raw_command}");
        }
    }

    let exact = item(Effect::Deny, "git push", true);
    let items = [raw(Effect::Allow, "git push"), exact.clone()];
    let world = World::new(Capability::ALL, &[], &[], &["git"]).items(&items);
    assert_eq!(world.shell("git push"), Decision::Deny(Trace::Item(exact)));
    let decision = world.shell("git push origin");
    assert!(matches!(decision, Decision::Allow(Trace::Policy(_))));
}

#[test]
fn a_raw_allow_matches_by_digest() {
    for command in ["echo $HOME", "make && make test", "ls *", "ls > out"] {
        let rule = raw(Effect::Allow, command);
        let world = World::open().items(std::slice::from_ref(&rule));
        let expected = Decision::Allow(Trace::Item(rule));
        assert_eq!(world.shell(command), expected, "{command}");
        let other = world.shell(&format!("{command} "));
        assert!(matches!(other, Decision::Ask(_)), "{command}");
    }
}

#[test]
fn an_unclassified_command_is_asked() {
    let world = World::new(Capability::ALL, &[], &[], &["echo", "sudo"]).items(&[item(
        Effect::Allow,
        "echo",
        false,
    )]);
    for (command, reason) in [
        ("echo $HOME", Unclassified::Expansion),
        ("sudo ls", Unclassified::Wrapper),
        ("echo 'a", Unclassified::Malformed),
    ] {
        let expected = Decision::Ask(AskReason::Unclassified(reason));
        assert_eq!(world.shell(command), expected, "{command}");
    }
}

#[test]
fn grants_and_item_rules_allow_one_simple_command() {
    let prefix = item(Effect::Allow, "make", false);
    let exact = item(Effect::Allow, "npm ci", true);
    let world = World::new(Capability::ALL, &[], &[], &["cargo test"])
        .items(&[prefix.clone(), exact.clone()]);
    let Decision::Allow(trace) = world.shell("cargo test --doc") else {
        panic!("the grant allows");
    };
    let source = grant_path(Capability::Shell, "cargo test");
    assert_eq!(trace.source_path(), Some(source.as_str()));
    assert_eq!(
        world.shell("make all"),
        Decision::Allow(Trace::Item(prefix))
    );
    assert_eq!(world.shell("npm ci"), Decision::Allow(Trace::Item(exact)));
    for command in [
        "cargo test && make",
        "cargo test > out",
        "cargo test *",
        "npm ci --force",
    ] {
        let expected = Decision::Ask(AskReason::Unmatched);
        assert_eq!(world.shell(command), expected, "{command}");
    }
}

#[test]
fn an_unmatched_command_is_asked() {
    let world = World::new(Capability::ALL, &[], &[], &["cargo test"]);
    for command in ["ls", "cargo", "cargo testing"] {
        let expected = Decision::Ask(AskReason::Unmatched);
        assert_eq!(world.shell(command), expected, "{command}");
    }
}

#[test]
fn a_redacted_command_matches_only_by_digest() {
    let command = ShellUse {
        digest: CommandDigest::of("curl secret"),
        reading: CommandReading::Redacted,
    };
    let world = World::new(Capability::ALL, &[], &[], &["curl"]);
    let decision = world.received(&command);
    assert_eq!(decision, Decision::Ask(AskReason::Redacted));
    let rule = raw(Effect::Allow, "curl secret");
    let world = world.items(std::slice::from_ref(&rule));
    let decision = world.received(&command);
    assert_eq!(decision, Decision::Allow(Trace::Item(rule.clone())));
    let deny = raw(Effect::Deny, "curl secret");
    let world = world.items(&[rule, deny.clone()]);
    let decision = world.received(&command);
    assert_eq!(decision, Decision::Deny(Trace::Item(deny)));
}

/// A command as a permission request carries it, with the digest of `raw`.
fn received(raw: &str, argv: &[&str], unquoted_glob: bool) -> ShellUse {
    let argv = argv.iter().map(|&word| word.to_owned()).collect();
    let command = received_command(argv, Vec::new(), unquoted_glob).expect("a command");
    ShellUse {
        digest: CommandDigest::of(raw),
        reading: CommandReading::Commands(ShellCommands::new(vec![command]).expect("commands")),
    }
}

#[test]
fn a_received_glob_command_is_never_allowed_by_a_matcher() {
    let items = [
        item(Effect::Allow, "git push", false),
        item(Effect::Allow, "git push '*'", true),
    ];
    let world = World::new(Capability::ALL, &[], &[], &["git"]).items(&items);
    let command = received("git push *", &["git", "push", "*"], true);
    let decision = world.received(&command);
    assert_eq!(decision, Decision::Ask(AskReason::Unmatched));
    assert_eq!(received_command(Vec::new(), Vec::new(), false), None);
}

#[test]
fn a_raw_allow_on_a_received_command_relies_on_the_local_deny() {
    let deny = [(Capability::Shell, "git push")];
    let rule = raw(Effect::Allow, "git push *");
    let world = World::new(Capability::ALL, &deny, &[], &[]).items(std::slice::from_ref(&rule));
    let decision = world.shell("git push *");
    assert_eq!(denying_path(&decision), Some(CEILING));

    let redacted = ShellUse {
        digest: CommandDigest::of("git push *"),
        reading: CommandReading::Redacted,
    };
    for command in [
        received("git push *", &["git", "push", "*"], true),
        redacted,
    ] {
        let decision = world.received(&command);
        assert_eq!(decision, Decision::Allow(Trace::Item(rule.clone())));
    }
}

#[test]
fn a_raw_allow_does_not_settle_a_redacted_command_beside_a_matcher_deny() {
    let command = "git push; curl -H secret h";
    let allow = raw(Effect::Allow, command);
    let redacted = ShellUse {
        digest: CommandDigest::of(command),
        reading: CommandReading::Redacted,
    };
    for exact in [false, true] {
        let deny = item(Effect::Deny, "git push", exact);
        let world = World::open().items(&[allow.clone(), deny.clone()]);
        let expected = Decision::Ask(AskReason::UnjudgedDeny);
        assert_eq!(world.received(&redacted), expected);
        assert_eq!(world.shell(command), Decision::Deny(Trace::Item(deny)));
    }
    // A raw deny of another command is judged by its digest.
    let world = World::open().items(&[raw(Effect::Deny, "git push"), allow.clone()]);
    let expected = Decision::Allow(Trace::Item(allow));
    assert_eq!(world.received(&redacted), expected);
}

#[test]
fn a_raw_allow_does_not_settle_a_marked_command_that_a_deny_may_match() {
    let allow = raw(Effect::Allow, "git push *");
    let marked = received("git push *", &["git", "push", "*"], true);
    let deny = item(Effect::Deny, "git push", false);
    let world = World::open().items(&[allow.clone(), deny.clone()]);
    let expected = Decision::Ask(AskReason::UnjudgedDeny);
    assert_eq!(world.received(&marked), expected);
    let local = world.shell("git push *");
    assert_eq!(local, Decision::Deny(Trace::Item(deny)));

    // Denies that do not match even without the marks leave the allow.
    let others = [
        allow.clone(),
        item(Effect::Deny, "git pull", false),
        item(Effect::Deny, "git push", true),
    ];
    let world = World::open().items(&others);
    let expected = Decision::Allow(Trace::Item(allow));
    assert_eq!(world.received(&marked), expected);
    assert_eq!(world.shell("git push *"), expected);
}

#[test]
fn a_raw_allow_settles_a_command_the_runner_read_itself() {
    let command = "find . -name *.log";
    let deny = item(Effect::Deny, "find . -name '*.log'", true);
    let local = || ToolInput::Shell(ShellUse::read(command));
    let world = World::open().items(std::slice::from_ref(&deny));
    let decision = world.call("Bash", local());
    assert_eq!(decision, Decision::Ask(AskReason::Unmatched));

    let allow = raw(Effect::Allow, command);
    let world = world.items(&[deny, allow.clone()]);
    let decision = world.call("Bash", local());
    assert_eq!(decision, Decision::Allow(Trace::Item(allow)));
    let marked = received(command, &["find", ".", "-name", "*.log"], true);
    let expected = Decision::Ask(AskReason::UnjudgedDeny);
    assert_eq!(world.received(&marked), expected);
}

#[test]
fn a_received_command_without_globs_is_judged_as_read_locally() {
    let deny = [(Capability::Shell, "git push")];
    let world = World::new(Capability::ALL, &deny, &[], &["git status"]);
    for (raw, argv) in [
        ("git push origin", ["git", "push", "origin"]),
        ("git status -s", ["git", "status", "-s"]),
        ("git log '*'", ["git", "log", "*"]),
    ] {
        let command = received(raw, &argv, false);
        assert_eq!(command, ShellUse::read(raw));
        assert_eq!(world.received(&command), world.shell(raw));
    }
}

#[test]
fn a_digest_reads_back_from_its_hex_only() {
    let digest = CommandDigest::of("abc");
    let hex = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    assert_eq!(digest.as_str(), hex);
    assert_eq!(CommandDigest::parse(hex), Some(digest));
    for text in ["", "abc", &hex.to_uppercase(), &format!("{hex}0")] {
        assert_eq!(CommandDigest::parse(text), None, "{text:?}");
    }
}

// Traces.

#[test]
fn traces_name_the_rule_and_its_source() {
    let world = World::new(
        Capability::ALL,
        &[(Capability::Read, "**/.env")],
        &[],
        &["cargo test"],
    )
    .items(&[
        item(Effect::Allow, "make", false),
        raw(Effect::Deny, "make clean"),
    ]);
    let source = grant_path(Capability::Shell, "cargo test");
    for (decision, text, path) in [
        (
            world.path("Read", "/work/wt/.env"),
            format!("ceiling deny for read, `**/.env`, in {CEILING}"),
            Some(CEILING),
        ),
        (
            world.shell("cargo test"),
            format!("permission grant for shell, `cargo test`, in {source}"),
            Some(source.as_str()),
        ),
        (world.shell("make"), "prefix allow item rule".into(), None),
        (world.shell("make clean"), "raw deny item rule".into(), None),
        (
            world.path("Read", "/work/wt/a"),
            "worktree path without a deny".into(),
            None,
        ),
    ] {
        let (Decision::Allow(trace) | Decision::Deny(trace)) = decision else {
            panic!("{text} is no ask");
        };
        assert_eq!(trace.to_string(), text);
        assert_eq!(trace.source_path(), path);
    }
    let asks = [
        AskReason::Unclassified(Unclassified::Expansion),
        AskReason::Redacted,
        AskReason::Unmatched,
        AskReason::UnjudgedDeny,
    ];
    assert_eq!(
        asks.map(|reason| reason.to_string()),
        [
            "unclassified command: expansion",
            "redacted command",
            "no rule matches the command",
            "a deny item rule cannot be judged on the received command",
        ]
    );
}

#[test]
fn traces_hold_nothing_of_the_call() {
    const SECRET: &str = "hunter2";
    let deny = [(Capability::Read, "private/**")];
    let grants = [(Capability::Shell, "git push")];
    let world = World::new(Capability::ALL, &deny, &grants, &["cargo test"])
        .outputs(&["/out"])
        .credentials(&["/home/hunter2"]);
    let command = format!("login {SECRET}");
    let search = SearchUse {
        root: resolved(WORKTREE),
        glob: Some(format!("../{SECRET}")),
    };
    let mut decisions = vec![
        world.shell(&command),
        world.shell(&format!("login ${SECRET}")),
        world.shell(&format!("git push {SECRET}")),
        world.shell(&format!("cargo test {SECRET}")),
        world.call("Grep", ToolInput::Search(search)),
        world.call(SECRET, ToolInput::Other),
        world.call(&format!("mcp__{SECRET}__x"), ToolInput::Other),
    ];
    for (tool, _) in PATH_TOOLS {
        for directory in ["/home", "/out", "/etc", "/work/wt", "/work/wt/private"] {
            decisions.push(world.path(tool, &format!("{directory}/{SECRET}")));
        }
    }
    let mut world = world;
    for effect in [Effect::Allow, Effect::Deny] {
        for rule in [item(effect, &command, true), raw(effect, &command)] {
            world = world.items(std::slice::from_ref(&rule));
            let decision = world.shell(&command);
            assert!(!matches!(decision, Decision::Ask(_)));
            decisions.push(decision);
        }
    }
    for decision in decisions {
        let text = match &decision {
            Decision::Allow(trace) | Decision::Deny(trace) => trace.to_string(),
            Decision::Ask(reason) => reason.to_string(),
        };
        assert!(!text.is_empty() && !text.contains(SECRET), "{text}");
    }
}
