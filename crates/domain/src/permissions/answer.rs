//! The answer table of a permission request: what a person is offered, and the item rule each
//! answer becomes.

use std::fmt;

use super::{
    AgentPolicy, CommandDigest, CommandReading, Effect, ItemRule, ItemRuleTarget, NarrowRefusal,
    PolicyRule, ShellCommands, ShellMatcher, ShellUse, Unclassified, lex, narrow,
    raw_allow_refusal,
};

/// A permission request's command, as the plane receives it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AskedCommand {
    /// The digest of the raw, unredacted command.
    pub digest: CommandDigest,
    /// The command, as the request carries it.
    pub command: AskedText,
    /// The harness's suggestion, a prefix matcher.
    pub suggestion: Option<ShellMatcher>,
}

/// The command of a request, one to one with the request's `command`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AskedText {
    /// The received simple commands of a command the lexer classified, with no raw text.
    Classified(ShellCommands),
    /// The raw text of an unclassified command.
    Unclassified(String),
    /// The redacted text, which is never read as a command.
    Redacted(String),
}

impl AskedCommand {
    /// The command as [`Policy::decide_shell`](super::Policy::decide_shell) takes it, with the
    /// received digest. An unclassified text takes the lexer's reason; one the lexer classifies
    /// after all, which a well-behaved runner never sends, is [`Unclassified::Malformed`].
    pub fn shell_use(&self) -> ShellUse {
        let reading = match &self.command {
            AskedText::Classified(commands) => CommandReading::Commands(commands.clone()),
            AskedText::Unclassified(text) => {
                CommandReading::Unclassified(lex(text).err().unwrap_or(Unclassified::Malformed))
            }
            AskedText::Redacted(_) => CommandReading::Redacted,
        };
        ShellUse {
            digest: self.digest.clone(),
            reading,
        }
    }

    /// The exact matcher of the argv, when all four conditions hold: one simple command, no
    /// redirection, no word with an unquoted glob, and nothing redacted.
    pub fn exact_command(&self) -> Option<ShellMatcher> {
        let AskedText::Classified(commands) = &self.command else {
            return None;
        };
        let [command] = commands.as_slice() else {
            return None;
        };
        if !command.redirections().is_empty() || command.has_unquoted_glob() {
            return None;
        }
        let tokens = command.words().iter().map(|word| word.text().to_owned());
        ShellMatcher::from_tokens(tokens.collect(), true).ok()
    }
}

/// A person's answer to a permission request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PersonAnswer {
    /// Allows the command.
    Allow,
    /// Rejects the command, with an optional message for the agent.
    Reject {
        /// The message.
        message: Option<String>,
    },
    /// Allows the command and similar ones, by the narrowed prefix.
    AllowSimilar {
        /// The prefix, the suggestion or a narrowing of it.
        prefix: ShellMatcher,
    },
}

/// What an allow becomes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AllowOffer {
    /// An exact allow of the argv.
    Exact(ShellMatcher),
    /// A raw allow of the digest.
    Raw(CommandDigest),
    /// No allow: the raw-allow test refuses it under this ceiling deny.
    Refused(PolicyRule),
}

/// What a person is offered for a request. Reject is always offered.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Offers {
    /// What an allow becomes.
    pub allow: AllowOffer,
    /// The suggestion, offered for allow similar only under the four conditions.
    pub allow_similar: Option<ShellMatcher>,
}

/// The offers for `asked`, under `agent`'s policy.
pub fn offers(asked: &AskedCommand, agent: &AgentPolicy) -> Offers {
    let exact = asked.exact_command();
    let allow_similar = exact.as_ref().and(asked.suggestion.clone());
    let allow = match exact {
        Some(matcher) => AllowOffer::Exact(matcher),
        None => match raw_allow_refusal(asked, agent) {
            Some(rule) => AllowOffer::Refused(rule.clone()),
            None => AllowOffer::Raw(asked.digest.clone()),
        },
    };
    Offers {
        allow,
        allow_similar,
    }
}

/// Why an answer becomes no item rule.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AnswerRefusal {
    /// The raw-allow test refuses the allow under this ceiling deny.
    RawAllowRefused(PolicyRule),
    /// Allow similar is not offered for the request.
    SimilarNotOffered,
    /// The narrowed prefix is refused.
    Narrowing(NarrowRefusal),
}

impl fmt::Display for AnswerRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AnswerRefusal::RawAllowRefused(rule) => {
                write!(
                    f,
                    "a raw allow is refused under the ceiling deny `{}`",
                    rule.matcher
                )
            }
            AnswerRefusal::SimilarNotOffered => f.write_str("allow similar is not offered"),
            AnswerRefusal::Narrowing(refusal) => refusal.fmt(f),
        }
    }
}

impl std::error::Error for AnswerRefusal {}

/// The item rule `answer` becomes for `asked`. Allow gives an exact allow of the argv under the
/// four conditions, and a raw allow of the digest otherwise; reject gives the matching deny with
/// its message; allow similar gives a prefix allow of the narrowed matcher.
///
/// # Errors
///
/// A raw allow the raw-allow test refuses, an allow similar that is not offered, and a refused
/// narrowing.
pub fn answer_rule(
    asked: &AskedCommand,
    answer: &PersonAnswer,
    agent: &AgentPolicy,
    item_rules: &[ItemRule],
) -> Result<ItemRule, AnswerRefusal> {
    let offered = offers(asked, agent);
    let rule = |effect, target, message| ItemRule {
        effect,
        target,
        message,
    };
    match answer {
        PersonAnswer::Allow => match offered.allow {
            AllowOffer::Exact(matcher) => {
                Ok(rule(Effect::Allow, ItemRuleTarget::Matcher(matcher), None))
            }
            AllowOffer::Raw(digest) => Ok(rule(Effect::Allow, ItemRuleTarget::Raw(digest), None)),
            AllowOffer::Refused(deny) => Err(AnswerRefusal::RawAllowRefused(deny)),
        },
        PersonAnswer::Reject { message } => {
            let target = match asked.exact_command() {
                Some(matcher) => ItemRuleTarget::Matcher(matcher),
                None => ItemRuleTarget::Raw(asked.digest.clone()),
            };
            let message = message.clone().filter(|message| !message.is_empty());
            Ok(rule(Effect::Deny, target, message))
        }
        PersonAnswer::AllowSimilar { prefix } => {
            let (Some(suggestion), super::AskedText::Classified(commands)) =
                (offered.allow_similar, &asked.command)
            else {
                return Err(AnswerRefusal::SimilarNotOffered);
            };
            let narrowed = narrow(&suggestion, prefix, commands, agent, item_rules)
                .map_err(AnswerRefusal::Narrowing)?;
            Ok(rule(Effect::Allow, ItemRuleTarget::Matcher(narrowed), None))
        }
    }
}
