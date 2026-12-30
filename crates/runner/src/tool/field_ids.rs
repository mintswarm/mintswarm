//! Field ids by name for the tools that write issue field values, [`super::field`],
//! [`super::issue`] and [`super::decision`]: [`RunnerFieldIds`] resolves a field's id, in this order, from the issue's own
//! entry for the field, the per-account cache `msw-state.py fields resolve` writes (read only
//! here: [`CACHE_VAR`], else `$HOME/.config/mintswarm/issue-fields.json`, keyed by the repository
//! owner in any case and then by field name), then the repository's issue fields and then the
//! organisation's, whose refusals fall through, as the bot usually cannot read the organisation's.
//! It is the runner's [`FieldIds`].

use std::path::{Path, PathBuf};

use mintswarm_domain::ids::IssueNumber;
use mintswarm_github::{FieldIds, FieldPass, GitHubFieldCatalogue, ResolveFuture, Token};
use serde_json::Value;

use super::run_gates::Env;

/// The variable naming the field id cache.
pub const CACHE_VAR: &str = "MSW_FIELD_CACHE";

/// The field id cache under `$HOME` when [`CACHE_VAR`] is unset.
const HOME_CACHE: &str = ".config/mintswarm/issue-fields.json";

/// The runner's field id resolver for one repository and token.
#[derive(Debug)]
pub(crate) struct RunnerFieldIds {
    pub(crate) api_base: String,
    pub(crate) owner: String,
    pub(crate) repo: String,
    pub(crate) token: Token,
    /// The field id cache's path, `None` for none.
    pub(crate) cache: Option<PathBuf>,
}

impl RunnerFieldIds {
    /// The id of the field `name` on `issue`, from the issue's entry, the cache, the repository's
    /// issue fields or the organisation's, in that order, skipping `skip`; `None` when no source
    /// yields one.
    pub(crate) async fn find(
        &self,
        pass: &FieldPass<'_>,
        issue: u64,
        name: &str,
        skip: Option<u64>,
    ) -> Result<Option<u64>, String> {
        let other = |id: &u64| Some(*id) != skip;
        if let Some(id) = pass
            .issue_field_id(IssueNumber(issue), name)
            .await
            .map_err(|e| e.to_string())?
            .filter(other)
        {
            return Ok(Some(id));
        }
        if let Some(path) = &self.cache
            && let Some(id) = cached(path, &self.owner, name)?.filter(other)
        {
            return Ok(Some(id));
        }
        // The repository's issue fields, then the organisation's, which the bot usually cannot
        // read; a refusal of either falls through.
        let catalogue =
            GitHubFieldCatalogue::new(&self.api_base, &self.owner, &self.repo, self.token.clone())
                .map_err(|e| e.to_string())?;
        Ok(catalogue.field_id(name).await.ok().filter(other))
    }
}

impl FieldIds for RunnerFieldIds {
    fn resolve<'a>(
        &'a self,
        pass: &'a FieldPass<'_>,
        issue: IssueNumber,
        name: &'a str,
        skip: Option<u64>,
    ) -> ResolveFuture<'a> {
        Box::pin(self.find(pass, issue.0, name, skip))
    }
}

/// The field id cache's path: [`CACHE_VAR`] when set and non-empty, else [`HOME_CACHE`] under
/// `$HOME`, else none.
pub(crate) fn cache_path(env: Env<'_>) -> Option<PathBuf> {
    let set = |name| env(name).filter(|value| !value.is_empty());
    set(CACHE_VAR)
        .map(PathBuf::from)
        .or_else(|| set("HOME").map(|home| PathBuf::from(home).join(HOME_CACHE)))
}

/// The id the cache at `path` holds for `owner`, matched in any case, and the field `name`;
/// `None` when the file is missing or holds none. A malformed cache is an error naming it.
pub(crate) fn cached(path: &Path, owner: &str, name: &str) -> Result<Option<u64>, String> {
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => {
            return Err(format!(
                "cannot read the field id cache {}: {error}",
                path.display()
            ));
        }
    };
    let malformed = || {
        format!(
            "the field id cache {} is malformed; fix or remove it",
            path.display()
        )
    };
    let cache: Value = serde_json::from_str(&text).map_err(|_| malformed())?;
    let accounts = cache.as_object().ok_or_else(malformed)?;
    for ids in accounts.values() {
        let ids = ids.as_object().ok_or_else(malformed)?;
        if !ids.values().all(|id| id.as_u64().is_some()) {
            return Err(malformed());
        }
    }
    Ok(accounts
        .iter()
        .find(|(account, _)| account.eq_ignore_ascii_case(owner))
        .and_then(|(_, ids)| ids.get(name))
        .and_then(Value::as_u64))
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;

    use super::*;

    #[test]
    fn the_cache_is_keyed_by_owner_in_any_case_then_by_field() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("issue-fields.json");
        assert!(matches!(cached(&path, "acme", "msw-state"), Ok(None)));
        std::fs::write(
            &path,
            r#"{"Acme": {"msw-state": 11, "msw-short-title": 12}}"#,
        )
        .unwrap();
        assert!(matches!(cached(&path, "acme", "msw-state"), Ok(Some(11))));
        assert!(matches!(
            cached(&path, "ACME", "msw-short-title"),
            Ok(Some(12))
        ));
        assert!(matches!(cached(&path, "acme", "Effort"), Ok(None)));
        assert!(matches!(cached(&path, "other", "msw-state"), Ok(None)));
        for bad in [
            "[]",
            "{\"acme\": []}",
            "{\"acme\": {\"x\": \"1\"}}",
            "not json",
        ] {
            std::fs::write(&path, bad).unwrap();
            assert!(cached(&path, "acme", "x").is_err(), "{bad}");
        }
    }

    #[test]
    fn the_cache_path_prefers_its_variable_then_home() {
        let both = |name: &str| match name {
            CACHE_VAR => Some(OsString::from("/c/ids.json")),
            "HOME" => Some(OsString::from("/home/bee")),
            _ => None,
        };
        assert_eq!(cache_path(&both), Some(PathBuf::from("/c/ids.json")));
        let home = |name: &str| match name {
            CACHE_VAR => Some(OsString::new()),
            "HOME" => Some(OsString::from("/home/bee")),
            _ => None,
        };
        assert_eq!(
            cache_path(&home),
            Some(PathBuf::from(
                "/home/bee/.config/mintswarm/issue-fields.json"
            ))
        );
        assert_eq!(cache_path(&|_: &str| None), None);
    }
}
