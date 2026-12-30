//! A Decision issue's state, read and written where `tracker.decision` keeps it: the field, or
//! one label per state. A write reads the state first and writes only when it differs; in labels
//! mode the write replaces the other state labels.
//!
//! A field-mode id comes from [`RunnerFieldIds::find`]: the issue's own value, then the cache,
//! then the repository's issue fields and then the organisation's. An error that calls for
//! resolving again ([`FieldError::should_resolve_again`]) resolves once more in a fresh pass,
//! skipping the id that failed, and retries once, as `tool field` does. No id at all names `msw-state.py fields
//! resolve`, as `tool field` words it.

use mintswarm_config::DecisionSettings;
use mintswarm_domain::corpus::document::DecisionState;
use mintswarm_domain::decision::state_named;
use mintswarm_domain::field::{FieldError, FieldFinding, FieldRead, FieldRef, FieldSource};
use mintswarm_domain::ids::IssueNumber;
use mintswarm_github::{FieldClient, FieldPass, Token};

use crate::tool::field_ids::RunnerFieldIds;

/// What a state write did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Written {
    /// The issue already held the state.
    Unchanged,
    /// The state was written over another, or over none.
    Written,
}

/// The fields of one decision tracker, with the token and the field ids its writes use.
pub(super) struct States<'a> {
    pub(super) fields: &'a FieldClient,
    pub(super) token: &'a Token,
    pub(super) ids: &'a RunnerFieldIds,
    pub(super) settings: &'a DecisionSettings,
}

impl States<'_> {
    /// The state `issue` holds, `None` for none or a value that is no state.
    pub(super) async fn read(&self, issue: u64) -> Result<Option<DecisionState>, String> {
        let field = self.settings.field_ref();
        let pass = self.fields.pass(self.token);
        let id = match &self.settings.source {
            FieldSource::Field { name } => Some(self.id(&pass, issue, name, None).await?),
            FieldSource::Labels { .. } => None,
        };
        match pass.read_field(IssueNumber(issue), &field, id).await {
            Ok(FieldRead::Value(value)) => Ok(state_named(&value.name)),
            Ok(FieldRead::Unset) | Err(FieldError::Field(FieldFinding::OptionUnmapped)) => Ok(None),
            Ok(FieldRead::Conflict(_)) => Err(format!(
                "#{issue} holds several decision states; leave one and run again"
            )),
            Err(error) => Err(format!("#{issue}: {error}")),
        }
    }

    /// Sets `issue`'s state to `to` when it holds another.
    pub(super) async fn set(&self, issue: u64, to: DecisionState) -> Result<Written, String> {
        let FieldSource::Field { name } = &self.settings.source else {
            let pass = self.fields.pass(self.token);
            return self
                .attempt(&pass, issue, None, to)
                .await
                .map_err(|e| format!("#{issue}: {e}"));
        };
        let pass = self.fields.pass(self.token);
        let id = self.id(&pass, issue, name, None).await?;
        let error = match self.attempt(&pass, issue, Some(id), to).await {
            Ok(written) => return Ok(written),
            Err(error) if error.should_resolve_again() => error,
            Err(error) => return Err(format!("#{issue}: {error}")),
        };
        // The pass's copy of the issue still holds what was read before the failed write.
        let pass = self.fields.pass(self.token);
        let Some(again) = self
            .ids
            .find(&pass, issue, name, Some(id))
            .await
            .map_err(|e| format!("#{issue}: {e}"))?
        else {
            return Err(rejected(issue, name, &error));
        };
        match self.attempt(&pass, issue, Some(again), to).await {
            Ok(written) => Ok(written),
            Err(error) if error.should_resolve_again() => Err(rejected(issue, name, &error)),
            Err(error) => Err(format!("#{issue}: {error}")),
        }
    }

    /// The field id of `name` for `issue`, skipping `skip`; no id is an error naming
    /// `msw-state.py fields resolve`.
    async fn id(
        &self,
        pass: &FieldPass<'_>,
        issue: u64,
        name: &str,
        skip: Option<u64>,
    ) -> Result<u64, String> {
        self.ids
            .find(pass, issue, name, skip)
            .await
            .map_err(|e| format!("#{issue}: {e}"))?
            .ok_or_else(|| {
                format!(
                    "no field id found for {name:?} on #{issue}: set the field on one issue in \
                     GitHub, then run `msw-state.py fields resolve ISSUE`"
                )
            })
    }

    /// The read before the write, then the write, with the field id `id` in field mode.
    async fn attempt(
        &self,
        pass: &FieldPass<'_>,
        issue: u64,
        id: Option<u64>,
        to: DecisionState,
    ) -> Result<Written, FieldError> {
        let field: FieldRef = self.settings.field_ref();
        match pass.read_field(IssueNumber(issue), &field, id).await {
            Ok(FieldRead::Value(current)) if current.name == to.as_str() => {
                return Ok(Written::Unchanged);
            }
            Ok(_) | Err(FieldError::Field(FieldFinding::OptionUnmapped)) => {}
            Err(error) => return Err(error),
        }
        pass.set_field(IssueNumber(issue), &field, id, Some(to.as_str()))
            .await?;
        Ok(Written::Written)
    }
}

/// A write GitHub rejected, with no other id to retry with.
fn rejected(issue: u64, name: &str, error: &FieldError) -> String {
    format!(
        "#{issue}: GitHub rejected the write to {name:?} and no other field id was found \
         ({error}): the field may lack the option, which an organisation admin adds, or the field \
         was recreated, which `msw-state.py fields resolve ISSUE` fixes"
    )
}
