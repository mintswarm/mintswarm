//! The conversions between the proto permission messages, the domain's types and the stored
//! forms of item rules and offers.

use mintswarm_domain::permissions::{
    AllowOffer, AskedCommand, AskedText, CommandDigest, Effect, ItemRule, ItemRuleTarget, Offers,
    PersonAnswer, Redirection, RedirectionOperator, ShellCommands, ShellMatcher, received_command,
};
use mintswarm_proto::job::v1::{
    ItemRule as WireRule, ItemRuleEffect, ItemRuleKind, PermissionAnswer, PermissionDecision,
    PermissionRequest, ShellRedirectionOperator, item_rule, permission_request,
};
use serde_json::{Value, json};

/// The request's command as the domain reads it, one to one with the request's `command`; the
/// reason it does not read otherwise.
pub(crate) fn asked_command(request: &PermissionRequest) -> Result<AskedCommand, String> {
    use permission_request::Command;

    let digest = CommandDigest::parse(&request.command_sha256)
        .ok_or_else(|| "the command's sha256 is not 64 lowercase hex digits".to_owned())?;
    let command = match &request.command {
        None => return Err("the request carries no command".to_owned()),
        Some(Command::Commands(commands)) => {
            let mut read = Vec::with_capacity(commands.commands.len());
            for command in &commands.commands {
                let redirections = command
                    .redirections
                    .iter()
                    .map(|redirection| {
                        Ok(Redirection {
                            fd: redirection.fd,
                            operator: redirection_operator(redirection.operator())?,
                            target: redirection.target.clone(),
                        })
                    })
                    .collect::<Result<Vec<_>, String>>()?;
                let command =
                    received_command(command.argv.clone(), redirections, command.unquoted_glob)
                        .ok_or_else(|| "a simple command has no word".to_owned())?;
                read.push(command);
            }
            let commands =
                ShellCommands::new(read).ok_or_else(|| "the request has no command".to_owned())?;
            AskedText::Classified(commands)
        }
        Some(Command::UnclassifiedText(text)) => AskedText::Unclassified(text.clone()),
        Some(Command::RedactedText(text)) => AskedText::Redacted(text.clone()),
    };
    let suggestion = request
        .suggestion
        .as_deref()
        .map(|text| ShellMatcher::parse(text, false))
        .transpose()
        .map_err(|error| format!("the suggestion is not a prefix matcher: {error}"))?;
    Ok(AskedCommand {
        digest,
        command,
        suggestion,
    })
}

fn redirection_operator(operator: ShellRedirectionOperator) -> Result<RedirectionOperator, String> {
    use ShellRedirectionOperator as Wire;
    Ok(match operator {
        Wire::Input => RedirectionOperator::Input,
        Wire::Output => RedirectionOperator::Output,
        Wire::Append => RedirectionOperator::Append,
        Wire::DuplicateInput => RedirectionOperator::DuplicateInput,
        Wire::DuplicateOutput => RedirectionOperator::DuplicateOutput,
        Wire::ReadWrite => RedirectionOperator::ReadWrite,
        Wire::Clobber => RedirectionOperator::Clobber,
        Wire::Unspecified => return Err("a redirection has no operator".to_owned()),
    })
}

/// The stored kind of a rule: `prefix`, `exact` or `raw`.
pub(crate) fn kind_name(rule: &ItemRule) -> &'static str {
    match &rule.target {
        ItemRuleTarget::Matcher(matcher) if matcher.is_exact() => "exact",
        ItemRuleTarget::Matcher(_) => "prefix",
        ItemRuleTarget::Raw(_) => "raw",
    }
}

/// The stored matcher and digest of a rule, exactly one of them set.
pub(crate) fn target_columns(rule: &ItemRule) -> (Option<String>, Option<String>) {
    match &rule.target {
        ItemRuleTarget::Matcher(matcher) => (Some(matcher.to_string()), None),
        ItemRuleTarget::Raw(digest) => (None, Some(digest.as_str().to_owned())),
    }
}

/// A rule from its stored columns.
pub(crate) fn rule_from_columns(
    kind: &str,
    matcher: Option<&str>,
    digest: Option<&str>,
    effect: &str,
    message: Option<String>,
) -> Result<ItemRule, String> {
    let target = match (kind, matcher, digest) {
        ("prefix" | "exact", Some(matcher), None) => ShellMatcher::parse(matcher, kind == "exact")
            .map(ItemRuleTarget::Matcher)
            .map_err(|error| format!("stored matcher {matcher:?}: {error}"))?,
        ("raw", None, Some(digest)) => CommandDigest::parse(digest)
            .map(ItemRuleTarget::Raw)
            .ok_or_else(|| format!("stored digest {digest:?}"))?,
        _ => return Err(format!("a stored {kind} rule with the wrong target")),
    };
    let effect = match effect {
        "allow" => Effect::Allow,
        "deny" => Effect::Deny,
        other => return Err(format!("stored effect {other:?}")),
    };
    Ok(ItemRule {
        effect,
        target,
        message,
    })
}

/// A rule as the wire carries it.
pub(crate) fn wire_rule(rule: &ItemRule) -> WireRule {
    let kind = match kind_name(rule) {
        "exact" => ItemRuleKind::Exact,
        "prefix" => ItemRuleKind::Prefix,
        _ => ItemRuleKind::Raw,
    };
    let target = match &rule.target {
        ItemRuleTarget::Matcher(matcher) => item_rule::Target::Matcher(matcher.to_string()),
        ItemRuleTarget::Raw(digest) => item_rule::Target::Digest(digest.as_str().to_owned()),
    };
    let effect = match rule.effect {
        Effect::Allow => ItemRuleEffect::Allow,
        Effect::Deny => ItemRuleEffect::Deny,
    };
    WireRule {
        kind: kind.into(),
        target: Some(target),
        effect: effect.into(),
        message: rule.message.clone(),
    }
}

/// The decision a rule answers with: allow similar for a prefix allow, allow for an exact or raw
/// allow, and reject for a deny.
pub(crate) fn decision_of(rule: &ItemRule) -> PermissionDecision {
    match (rule.effect, &rule.target) {
        (Effect::Deny, _) => PermissionDecision::Reject,
        (Effect::Allow, ItemRuleTarget::Matcher(matcher)) if !matcher.is_exact() => {
            PermissionDecision::AllowSimilar
        }
        (Effect::Allow, _) => PermissionDecision::Allow,
    }
}

/// The answer a rule gives a request: its decision, a deny's message and the rule.
pub(crate) fn wire_answer(rule: &ItemRule) -> PermissionAnswer {
    PermissionAnswer {
        decision: decision_of(rule).into(),
        message: rule.message.clone(),
        rule: Some(wire_rule(rule)),
    }
}

/// The outcome name of a person's answer.
pub(crate) fn answer_outcome(answer: &PersonAnswer) -> &'static str {
    match answer {
        PersonAnswer::Allow => "allow",
        PersonAnswer::Reject { .. } => "reject",
        PersonAnswer::AllowSimilar { .. } => "allow_similar",
    }
}

/// The stored rule as JSON, for an outcome's answer.
fn rule_json(rule: &ItemRule) -> Value {
    let (matcher, digest) = target_columns(rule);
    json!({
        "kind": kind_name(rule),
        "matcher": matcher,
        "digest": digest,
        "effect": rule.effect.as_str(),
        "message": rule.message,
    })
}

/// The answer an outcome records: the decision, a deny's message and the rule.
pub(crate) fn answer_json(decision: &str, rule: &ItemRule) -> Value {
    json!({
        "decision": decision,
        "message": rule.message,
        "rule": rule_json(rule),
    })
}

/// The offers as the interaction's subject shows them, with the runner's trace.
pub(crate) fn subject_json(offers: &Offers, trace: &str) -> Value {
    let allow = match &offers.allow {
        AllowOffer::Exact(matcher) => json!({"kind": "exact", "matcher": matcher.to_string()}),
        AllowOffer::Raw(digest) => json!({"kind": "raw", "digest": digest.as_str()}),
        AllowOffer::Refused(rule) => json!({
            "kind": "refused",
            "ceiling": rule.matcher.to_string(),
            "source": rule.source.path(),
        }),
    };
    let similar = offers
        .allow_similar
        .as_ref()
        .map(|matcher| matcher.to_string());
    json!({
        "offers": {"allow": allow, "reject": true, "allow_similar": similar},
        "trace": trace,
    })
}
