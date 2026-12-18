//! The decision on one tool call. Every deny is judged before any allow, and what no rule
//! settles is asked for shell commands and denied for tools.

use std::fmt;

use super::{
    AgentPolicy, Capability, CommandReading, Effect, Harness, ItemRule, ItemRuleTarget, Matcher,
    Policy, PolicyRule, ResolvedPath, RuleSource, SearchUse, ShellCommands, ShellMatcher, ShellUse,
    SimpleCommand, ToolCall, ToolInput, Unclassified, Word,
};
use crate::names::named_enum;

/// What every tool name of an MCP server starts with.
const MCP: &str = "mcp__";

/// What the job MCP's tool names start with.
const JOB_MCP: &str = "mcp__mintswarm-job__";

/// The job MCP's tool that only the harness calls, to ask for a permission.
const PERMISSION_PROMPT: &str = "permission_prompt";

/// The tools no agent may use.
const DENIED: [&str; 4] = ["Task", "WebFetch", "WebSearch", "NotebookEdit"];

/// The tools that act on a command already started, which need `shell` and nothing more.
const SHELL_COMPANIONS: [&str; 2] = ["BashOutput", "KillShell"];

/// What is to be done with a tool call.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Decision {
    /// It runs.
    Allow(Trace),
    /// It does not run.
    Deny(Trace),
    /// A person, or a rule added meanwhile, answers. Only a shell command is asked.
    Ask(AskReason),
}

/// What settled a call. Its text holds nothing of the call itself: no path, command, search glob
/// or tool name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Trace {
    /// A ceiling deny or a grant.
    Policy(PolicyRule),
    /// An item rule. The text leaves out its matcher and digest: an exact rule's matcher is a
    /// whole command.
    Item(ItemRule),
    /// A fixed step, with no rule behind it.
    Step(Step),
}

impl Trace {
    /// The path of the file that holds the rule, when there is one.
    pub fn source_path(&self) -> Option<&str> {
        match self {
            Trace::Policy(rule) => Some(rule.source.path()),
            Trace::Item(_) | Trace::Step(_) => None,
        }
    }
}

impl fmt::Display for Trace {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Trace::Policy(rule) => {
                let kind = match rule.source {
                    RuleSource::Ceiling { .. } => "ceiling deny",
                    RuleSource::Grant { .. } => "permission grant",
                };
                let exact = if rule.matcher.is_exact() {
                    "exactly "
                } else {
                    ""
                };
                let (capability, matcher) = (rule.capability, &rule.matcher);
                let path = rule.source.path();
                write!(f, "{kind} for {capability}, {exact}`{matcher}`, in {path}")
            }
            Trace::Item(rule) => {
                let kind = match &rule.target {
                    ItemRuleTarget::Matcher(matcher) if matcher.is_exact() => "exact",
                    ItemRuleTarget::Matcher(_) => "prefix",
                    ItemRuleTarget::Raw(_) => "raw",
                };
                write!(f, "{kind} {} item rule", rule.effect)
            }
            Trace::Step(step) => step.fmt(f),
        }
    }
}

/// Why a command is asked: the whole trace of an ask, which so can hold no command text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AskReason {
    /// The command is not read as simple commands.
    Unclassified(Unclassified),
    /// The command was redacted, and no raw rule matches its digest.
    Redacted,
    /// No rule matches the command.
    Unmatched,
    /// A raw allow matches the command, but so may a deny item rule that the command, as it was
    /// received, does not let judge.
    UnjudgedDeny,
}

impl fmt::Display for AskReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AskReason::Unclassified(reason) => write!(f, "unclassified command: {reason}"),
            AskReason::Redacted => f.write_str("redacted command"),
            AskReason::Unmatched => f.write_str("no rule matches the command"),
            AskReason::UnjudgedDeny => {
                f.write_str("a deny item rule cannot be judged on the received command")
            }
        }
    }
}

named_enum! {
    /// A step that settles a call without a rule.
    pub enum Step {
        /// Allowed: a tool of the job MCP.
        JobTool => "job tool",
        /// Allowed: the harness's own to-do list.
        TodoList => "to-do list",
        /// Allowed: output or end of a command already started.
        ShellCompanion => "companion of shell",
        /// Allowed: a path in a harness output directory.
        OutputDirectory => "harness output directory",
        /// Allowed: a path in the worktree that no deny matches.
        UndeniedPath => "worktree path without a deny",
        /// Denied: a direct call of the permission prompt.
        PermissionPrompt => "the permission prompt is not for agents",
        /// Denied: a tool of another MCP server.
        OtherServer => "tool of another MCP server",
        /// Denied: a tool no agent may use.
        ForbiddenTool => "tool no agent may use",
        /// Denied: the policy does not hold the agent.
        UnknownAgent => "unknown agent",
        /// Denied: the harness's table does not hold the tool.
        UnknownTool => "unknown tool",
        /// Denied: the agent lacks the tool's capability.
        NoCapability => "no capability",
        /// Denied: the input cannot be read, or is not one of the tool's capability.
        UnfitInput => "input that does not fit the tool",
        /// Denied: a search glob that may leave the search root.
        EscapingGlob => "search glob that may leave the search root",
        /// Denied: a harness credential file, or a search that would read one.
        CredentialFile => "harness credential file",
        /// Denied: an edit in a harness output directory.
        OutputDirectoryEdit => "edit in a harness output directory",
        /// Denied: a path outside the worktree.
        OutsideWorktree => "path outside the worktree",
        /// Denied: an edit of the worktree's `.git`.
        GitDirectory => "edit of the git directory",
    }
}

fn allow(step: Step) -> Decision {
    Decision::Allow(Trace::Step(step))
}

fn deny(step: Step) -> Decision {
    Decision::Deny(Trace::Step(step))
}

impl Policy {
    /// Decides `call` of `agent` before it runs. `worktree` is the resolved root of the agent's
    /// worktree, and `item_rules` are the work item's rules for this agent.
    pub fn decide(
        &self,
        agent: &str,
        call: &ToolCall,
        worktree: &ResolvedPath,
        harness: &Harness,
        item_rules: &[ItemRule],
    ) -> Decision {
        let tool = call.tool.as_str();
        if let Some(name) = tool.strip_prefix(JOB_MCP) {
            // A further `__`, or a leading `_`, can belong to another server's name, such as
            // `mintswarm-job__x` or `mintswarm-job_`.
            return if name == PERMISSION_PROMPT {
                deny(Step::PermissionPrompt)
            } else if name.is_empty() || name.starts_with('_') || name.contains("__") {
                deny(Step::OtherServer)
            } else {
                allow(Step::JobTool)
            };
        }
        if tool.starts_with(MCP) {
            return deny(Step::OtherServer);
        }
        if DENIED.contains(&tool) {
            return deny(Step::ForbiddenTool);
        }
        if tool == "TodoWrite" {
            return allow(Step::TodoList);
        }
        let Some(policy) = self.agent(agent) else {
            return deny(Step::UnknownAgent);
        };
        if SHELL_COMPANIONS.contains(&tool) {
            return if policy.capabilities.contains(&Capability::Shell) {
                allow(Step::ShellCompanion)
            } else {
                deny(Step::NoCapability)
            };
        }
        let Some(&capability) = harness.tools.get(tool) else {
            return deny(Step::UnknownTool);
        };
        if !policy.capabilities.contains(&capability) {
            return deny(Step::NoCapability);
        }
        match (capability, &call.input) {
            (Capability::Read | Capability::Edit, ToolInput::Path(path)) => {
                policy.decide_path(capability, path, worktree, harness)
            }
            (Capability::Search, ToolInput::Search(SearchUse { root, glob })) => {
                if glob.as_deref().is_some_and(may_leave_root) {
                    return deny(Step::EscapingGlob);
                }
                policy.decide_path(capability, root, worktree, harness)
            }
            (Capability::Shell, ToolInput::Shell(command)) => {
                policy.decide_command(command, item_rules, false)
            }
            _ => deny(Step::UnfitInput),
        }
    }

    /// Decides a shell command received in a permission request, by the rules of
    /// [`decide`](Policy::decide): for the plane, which has no worktree and no harness values.
    ///
    /// # Precondition
    ///
    /// The runner has already judged the command with [`decide`](Policy::decide) against the same
    /// policy, and asked. A received reading
    /// can miss a deny of the policy: no matcher matches a redacted command, nor one whose words
    /// [`received_command`](super::received_command) marks. Such a command is then asked, but a
    /// raw allow of its digest allows it.
    ///
    /// The precondition does not cover `item_rules`, which may be newer than those the runner
    /// had. So a raw allow does not settle a command that a deny item rule may match: a redacted
    /// one when any prefix or exact deny item rule is given, and one with marked words when such
    /// a rule matches it without the marks. The command is asked. In [`decide`](Policy::decide)
    /// the raw allow settles it, because the runner's own reading leaves no deny in doubt.
    pub fn decide_shell(
        &self,
        agent: &str,
        command: &ShellUse,
        item_rules: &[ItemRule],
    ) -> Decision {
        match self.agent(agent) {
            None => deny(Step::UnknownAgent),
            Some(policy) if !policy.capabilities.contains(&Capability::Shell) => {
                deny(Step::NoCapability)
            }
            Some(policy) => policy.decide_command(command, item_rules, true),
        }
    }
}

impl AgentPolicy {
    /// Decides a use of `path` by `read`, `search` or `edit`, which the agent has.
    fn decide_path(
        &self,
        capability: Capability,
        path: &ResolvedPath,
        worktree: &ResolvedPath,
        harness: &Harness,
    ) -> Decision {
        let searches = capability == Capability::Search;
        let edits = capability == Capability::Edit;
        let reaches =
            |file: &ResolvedPath| path.is_within(file) || (searches && file.is_within(path));
        if harness.credential_files.iter().any(reaches) {
            return deny(Step::CredentialFile);
        }

        let mut outputs = harness.output_directories.iter();
        let Some(relative) = path.relative_to(worktree) else {
            // A search from above the worktree would go round the worktree's own rules.
            let above = searches && worktree.is_within(path);
            return match outputs.any(|directory| path.is_within(directory)) {
                true if edits => deny(Step::OutputDirectoryEdit),
                true if !above => allow(Step::OutputDirectory),
                _ => deny(Step::OutsideWorktree),
            };
        };
        // Only an output directory below the worktree's root counts for the worktree's paths.
        if edits
            && outputs.any(|directory| path.is_within(directory) && !worktree.is_within(directory))
        {
            return deny(Step::OutputDirectoryEdit);
        }
        let git = relative.as_str() == ".git" || relative.as_str().starts_with(".git/");
        if edits && git {
            return deny(Step::GitDirectory);
        }
        let matching = self.deny.iter().find(|rule| {
            let applies =
                rule.capability == capability || (searches && rule.capability == Capability::Read);
            applies && matches!(&rule.matcher, Matcher::Path(glob) if glob.matches(&relative))
        });
        match matching {
            Some(rule) => Decision::Deny(Trace::Policy(rule.clone())),
            None => allow(Step::UndeniedPath),
        }
    }

    /// Decides a command of an agent that has `shell`. `received` says that the command's marks
    /// come from [`received_command`](super::received_command), so that they can hide a deny.
    fn decide_command(
        &self,
        command: &ShellUse,
        item_rules: &[ItemRule],
        received: bool,
    ) -> Decision {
        let (commands, unread) = match &command.reading {
            CommandReading::Commands(commands) => (Some(commands), AskReason::Unmatched),
            CommandReading::Unclassified(reason) => (None, AskReason::Unclassified(*reason)),
            CommandReading::Redacted => (None, AskReason::Redacted),
        };
        let items = |effect: Effect| item_rules.iter().filter(move |rule| rule.effect == effect);
        let is_raw = |rule: &ItemRule| match &rule.target {
            ItemRuleTarget::Raw(digest) => *digest == command.digest,
            ItemRuleTarget::Matcher(_) => false,
        };

        let denies =
            |matcher: &ShellMatcher| commands.is_some_and(|commands| matcher.denies(commands));
        if let Some(rule) = find_shell(&self.deny, denies) {
            return Decision::Deny(Trace::Policy(rule.clone()));
        }
        let by_item = items(Effect::Deny).find(|rule| match &rule.target {
            ItemRuleTarget::Matcher(matcher) => denies(matcher),
            ItemRuleTarget::Raw(_) => is_raw(rule),
        });
        if let Some(rule) = by_item {
            return Decision::Deny(Trace::Item(rule.clone()));
        }

        if let Some(rule) = items(Effect::Allow).find(|rule| is_raw(rule)) {
            let unmarked = commands.and_then(without_marks);
            let may_deny = |matcher: &ShellMatcher| match &command.reading {
                CommandReading::Commands(_) => {
                    received && unmarked.as_ref().is_some_and(|read| matcher.denies(read))
                }
                CommandReading::Unclassified(_) => false,
                CommandReading::Redacted => true,
            };
            let unjudged = items(Effect::Deny).any(|rule| match &rule.target {
                ItemRuleTarget::Matcher(matcher) => may_deny(matcher),
                ItemRuleTarget::Raw(_) => false,
            });
            if unjudged {
                return Decision::Ask(AskReason::UnjudgedDeny);
            }
            return Decision::Allow(Trace::Item(rule.clone()));
        }
        let Some(commands) = commands else {
            return Decision::Ask(unread);
        };
        if let Some(rule) = find_shell(&self.allow, |matcher| matcher.allows(commands)) {
            return Decision::Allow(Trace::Policy(rule.clone()));
        }
        let by_item = items(Effect::Allow).find(|rule| match &rule.target {
            ItemRuleTarget::Matcher(matcher) => matcher.allows(commands),
            ItemRuleTarget::Raw(_) => false,
        });
        match by_item {
            Some(rule) => Decision::Allow(Trace::Item(rule.clone())),
            None => Decision::Ask(AskReason::Unmatched),
        }
    }
}

/// Whether a search glob may reach a path outside the search root: one of its brace expansions
/// may hold `..` or start with `/` or `~`. A backslash counts too, because it can hide a
/// separator, as in `\/etc/*`, or a brace; and so does a `[` that opens no [`plain_class`]. An
/// alternative that starts with `/` or `~` counts anywhere, although a glob such as
/// `src/{a,/b}` stays inside.
fn may_leave_root(glob: &str) -> bool {
    /// What may hold of the text before a character, in some expansion.
    #[derive(Clone, Copy)]
    struct Before {
        empty: bool,
        ends_in_dot: bool,
    }
    impl Before {
        fn or(self, other: Before) -> Before {
            Before {
                empty: self.empty || other.empty,
                ends_in_dot: self.ends_in_dot || other.ends_in_dot,
            }
        }
    }

    let mut before = Before {
        empty: true,
        ends_in_dot: false,
    };
    // For each open group, what holds before it, and what holds after the alternatives so far.
    let mut groups: Vec<(Before, Option<Before>)> = Vec::new();
    let mut opens_alternative = false;
    let mut chars = glob.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => return true,
            '/' | '~' if before.empty || opens_alternative => return true,
            '.' if before.ends_in_dot => return true,
            '[' => match plain_class(chars.as_str()) {
                Some(rest) => chars = rest.chars(),
                None => return true,
            },
            _ => {}
        }
        opens_alternative = c == '{' || (c == ',' && !groups.is_empty());
        if c == '{' {
            groups.push((before, None));
            continue;
        }
        if let (',' | '}', Some((entry, after))) = (c, groups.last_mut()) {
            let joined = after.map_or(before, |after| after.or(before));
            if c == ',' {
                *after = Some(joined);
                before = *entry;
            } else {
                before = joined;
                groups.pop();
            }
            continue;
        }
        before = Before {
            empty: false,
            ends_in_dot: c == '.',
        };
    }
    false
}

/// What follows the character class whose text after `[` is `text`, when the class can stand only
/// for characters that are no separator, dot, `~`, brace or comma: it is closed, and holds ASCII
/// letters, digits, `_` and `-` only. Not plain are a negated class, which can stand for all
/// others, and one with `--`, where a range may start, as in `[--9]`, which holds `.` and `/`.
fn plain_class(text: &str) -> Option<&str> {
    let (members, rest) = text.split_once(']')?;
    let known = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-');
    let plain = !members.is_empty() && members.chars().all(known) && !members.contains("--");
    plain.then_some(rest)
}

/// The commands with no word marked as holding an unquoted glob character.
fn without_marks(commands: &ShellCommands) -> Option<ShellCommands> {
    let commands = commands.as_slice().iter().filter_map(|command| {
        let words = command.words().iter();
        let words = words.map(|word| Word::new(word.text(), false)).collect();
        SimpleCommand::new(words, command.redirections().to_vec())
    });
    ShellCommands::new(commands.collect())
}

/// The first rule whose shell matcher `takes` the command.
fn find_shell(rules: &[PolicyRule], takes: impl Fn(&ShellMatcher) -> bool) -> Option<&PolicyRule> {
    rules.iter().find(|rule| match &rule.matcher {
        Matcher::Shell(matcher) => takes(matcher),
        Matcher::Path(_) => false,
    })
}
