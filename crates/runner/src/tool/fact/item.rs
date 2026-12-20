//! The item a fact is about, read from the tracker: [`resolve`] builds the [`Item`] envelope of an
//! issue from one GitHub issue reply and the repository config at a base commit, and [`parent`]
//! reads the number of the issue's parent.
//!
//! - **The key** is `github.com/<owner>/<repo>#N`: the tools that call it reach GitHub only.
//! - **The kind** is [`Kinds::resolve`](mintswarm_domain::tracker::Kinds::resolve) of the issue
//!   type's name and the label names, under `tracker.kinds` of the config; an issue it maps to no
//!   kind is an error naming the issue.
//! - **The components** are, with `tracker.components.source: labels`, the names that the labels
//!   matching `tracker.components.label` (a pattern holding `{name}` once) put in place of
//!   `{name}`, kept when `components` defines them, in label order; with any other source, or
//!   without the block, none.
//! - **The creation time** is the reply's `created_at`, `YYYY-MM-DDTHH:MM:SSZ`, in Unix
//!   nanoseconds.
//!
//! [`base_config`] reads the repository config at a full commit id of the repository at the
//! working directory, never the worktree's, as `tool field` reads its tracker mapping: the
//! project record from the setup file at that commit, read from the git store and never from the
//! work tree, so a job that changes the setup file is read as the commit sets the project up; the
//! checkout's repository the one whose
//! work branch holds the definitions location in tree, and both locations read through the git
//! location reader at that commit. The config is that repository's view of the project config.

use std::path::Path;

use mintswarm_config::{IntakeTrust, ProjectConfig, RepoConfig, load_project_config};
use mintswarm_domain::facts::Item;
use mintswarm_domain::facts::ids::ItemKey;
use mintswarm_domain::field::LabelPattern;
use mintswarm_domain::ids::{IssueNumber, RepoKey};
use mintswarm_domain::time::parse_utc_seconds;
use mintswarm_github::{GitHubReads, Token};
use serde_json::Value;

use crate::exec::git::{GitLocationReader, GitStore};
use crate::tool::msw_vcs::checked_base;
use crate::tool::project_setup::{checkout_repository, pins, record_at};
use crate::tool::tracker::runtime;

/// The tracker host of every item these tools key.
pub const HOST: &str = "github.com";

/// The placeholder `tracker.components.label` holds once.
pub const NAME_PLACEHOLDER: &str = "{name}";

/// An issue as a fact's item, with its creation time.
#[derive(Clone, Debug, PartialEq)]
pub struct Resolved {
    /// The envelope's item.
    pub item: Item,
    /// The issue's `created_at`, in Unix nanoseconds.
    pub created_at: u64,
}

/// The key of issue `number` of `owner/repo` on [`HOST`].
pub fn key(owner: &str, repo: &str, number: u64) -> Result<ItemKey, String> {
    ItemKey::new(HOST, owner, repo, number).map_err(|e| format!("no item key: {e}"))
}

/// The item of issue `number` of `owner/repo`, from its GitHub `reply` and `config`.
pub fn resolve(
    reply: &Value,
    config: &RepoConfig,
    owner: &str,
    repo: &str,
    number: u64,
) -> Result<Resolved, String> {
    let type_name = reply
        .get("type")
        .and_then(|kind| kind.get("name"))
        .and_then(Value::as_str);
    let labels: Vec<String> = reply
        .get("labels")
        .and_then(Value::as_array)
        .map(|labels| {
            labels
                .iter()
                .filter_map(|label| label.get("name").and_then(Value::as_str))
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let kind = config
        .kinds()
        .resolve(type_name, &labels)
        .ok_or_else(|| format!("tracker.kinds maps #{number} to no kind"))?;
    let created_at = reply
        .get("created_at")
        .and_then(Value::as_str)
        .and_then(parse_utc_seconds)
        .ok_or_else(|| format!("#{number} has no created_at GitHub's way"))?;
    Ok(Resolved {
        item: Item::new(key(owner, repo, number)?, kind, components(config, &labels)),
        created_at: created_at.saturating_mul(1_000_000_000),
    })
}

/// The components `labels` name under `config`'s `tracker.components`.
pub fn components(config: &RepoConfig, labels: &[String]) -> Vec<String> {
    let block = config.value().pointer("/tracker/components");
    let source = block
        .and_then(|block| block.get("source"))
        .and_then(Value::as_str);
    let pattern = block
        .and_then(|block| block.get("label"))
        .and_then(Value::as_str)
        .and_then(|label| LabelPattern::with_placeholder(label, NAME_PLACEHOLDER));
    let (Some("labels"), Some(pattern)) = (source, pattern) else {
        return Vec::new();
    };
    let defined = config.components();
    let mut names: Vec<String> = Vec::new();
    for label in labels {
        if let Some(name) = pattern.option_of(label)
            && defined.contains_key(name)
            && !names.iter().any(|known| known == name)
        {
            names.push(name.to_owned());
        }
    }
    names
}

/// The number of issue `number`'s parent, or `None` for a top-level issue.
pub async fn parent(
    reads: &GitHubReads,
    token: &Token,
    number: u64,
) -> Result<Option<u64>, String> {
    let reply = reads
        .read_parent_reply(token, IssueNumber(number))
        .await
        .map_err(|e| format!("cannot read #{number}'s parent: {e}"))?;
    match reply {
        None => Ok(None),
        Some(parent) => parent
            .get("number")
            .and_then(Value::as_u64)
            .map(Some)
            .ok_or_else(|| format!("#{number}'s parent reply names no number")),
    }
}

/// The item of issue `number`, read with one GET of the issue.
pub async fn read(
    reads: &GitHubReads,
    token: &Token,
    config: &RepoConfig,
    owner: &str,
    repo: &str,
    number: u64,
) -> Result<Resolved, String> {
    let reply = reads
        .read_issue_reply(token, IssueNumber(number))
        .await
        .map_err(|e| format!("cannot read #{number}: {e}"))?;
    resolve(&reply, config, owner, repo, number)
}

/// The repository config at `base`, a full commit id of the repository of the job's worktree
/// `cwd`, the checkout `--worktree` names, read through
/// the setup file's definitions location; blocks on a runtime of its own, so never call it
/// where a runtime is running.
pub fn base_config(cwd: &Path, base: &str) -> Result<RepoConfig, String> {
    runtime()?.block_on(base_config_async(cwd, base))
}

/// [`base_config`], for a caller already on a runtime.
pub async fn base_config_async(cwd: &Path, base: &str) -> Result<RepoConfig, String> {
    let (config, repo_key) = base_project(cwd, base).await?;
    config
        .view(&repo_key)
        .map(|view| view.config().clone())
        .ok_or_else(|| format!("the project config at {base} has no view of {repo_key}"))
}

/// The intake trust of the project config at `base`, read as [`base_config`] reads it. A
/// repository's view does not hold it, since it is the project's.
pub async fn base_intake_trust(cwd: &Path, base: &str) -> Result<IntakeTrust, String> {
    let (config, _) = base_project(cwd, base).await?;
    Ok(config.intake_trust().clone())
}

/// The project config at `base`, with the key of the checkout's repository.
async fn base_project(cwd: &Path, base: &str) -> Result<(ProjectConfig, RepoKey), String> {
    let checkout = GitStore::open_checkout(cwd).map_err(|_| "not in a repository".to_owned())?;
    let id = checked_base(&checkout.store, base)
        .map_err(|_| format!("{base:?} is not a full commit id"))?;
    let record = record_at(&checkout.store, &id, base).map_err(|error| error.at(base))?;
    let repository = checkout_repository(&record)?;
    let reader = GitLocationReader::new(&checkout.store, repository);
    let config = load_project_config(&reader, &record, &pins(&id), None)
        .await
        .map_err(|error| format!("the project config at {base}: {error}"))?;
    Ok((config, repository.repo_key.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use mintswarm_config::load_repo_config;
    use mintswarm_domain::tracker::IssueType;
    use serde_json::json;

    const PIPELINE: &str = "pipeline:
  plan:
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

    fn config(tracker: &str) -> RepoConfig {
        let text = format!(
            "{tracker}components:\n  runner:\n    paths: [\"crates/runner/**\"]\n  \
             docs:\n    paths: [\"docs/**\"]\n{PIPELINE}"
        );
        load_repo_config(&text).unwrap()
    }

    fn reply(type_name: Option<&str>, labels: &[&str]) -> Value {
        json!({
            "number": 7,
            "type": type_name.map(|name| json!({ "name": name })),
            "labels": labels.iter().map(|name| json!({ "name": name })).collect::<Vec<_>>(),
            "created_at": "2026-11-26T12:00:00Z",
        })
    }

    #[test]
    fn kind_from_issue_types_and_components_from_labels() {
        let config = config(
            "tracker:\n  kinds:\n    source: issue_types\n    \
             implementation: { issue_type: Task }\n    plan: { issue_type: Plan }\n  \
             components:\n    source: labels\n    label: \"component:{name}\"\n",
        );
        let resolved = resolve(
            &reply(
                Some("task"),
                &[
                    "mintswarm",
                    "Component:docs",
                    "component:runner",
                    "component:ui",
                    "component:docs",
                ],
            ),
            &config,
            "Acme",
            "Widgets",
            7,
        )
        .unwrap();
        assert_eq!(resolved.item.kind(), IssueType::Implementation);
        assert_eq!(resolved.item.components(), ["docs", "runner"]);
        assert_eq!(resolved.item.key().to_string(), "github.com/acme/widgets#7");
        assert_eq!(resolved.created_at, 1_795_694_400_000_000_000);
    }

    #[test]
    fn kind_from_labels_and_no_components_from_a_field() {
        let config = config(
            "tracker:\n  kinds:\n    source: labels\n    design: { label: \"kind:design\" }\n  \
             components:\n    source: field\n    field: Component\n",
        );
        let resolved = resolve(
            &reply(None, &["kind:design", "component:runner"]),
            &config,
            "acme",
            "widgets",
            7,
        )
        .unwrap();
        assert_eq!(resolved.item.kind(), IssueType::Design);
        assert!(resolved.item.components().is_empty());
    }

    #[test]
    fn an_unmapped_kind_or_a_missing_time_is_an_error() {
        let config = config("tracker:\n  kinds:\n    implementation: { issue_type: Task }\n");
        assert!(resolve(&reply(Some("Bug"), &[]), &config, "acme", "widgets", 7).is_err());
        let mut timeless = reply(Some("Task"), &[]);
        timeless["created_at"] = json!(null);
        assert!(resolve(&timeless, &config, "acme", "widgets", 7).is_err());
        assert!(resolve(&reply(Some("Task"), &[]), &config, "acme", "widgets", 7).is_ok());
    }
}
