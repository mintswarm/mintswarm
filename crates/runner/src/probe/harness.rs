//! What the harness probes add beyond their definitions: the login facts, the model probe and the
//! `Harness` list that `Hello` and `CapabilitiesUpdate` carry.
//!
//! For each catalogue harness with a result `harness.<name>`:
//!
//! - **Login facts.** A known result gains `logged_in` and `credential_mode` from
//!   [`usage::login`], run within the harness definition's timeout: a subscription login gives
//!   true and `subscription`, a key, token or endpoint variable true and `variable`, another login
//!   true and `other`, and a logged-out CLI false and `logged_out`. A login that cannot be told
//!   adds no fact.
//! - **Model probe.** A result `harness.<name>.models` is added as `unknown`, since no harness
//!   exposes the models it can run, with the harness result's source and time.
//! - **`Harness`.** A known harness that `runner.yaml` enables is listed with its version, its
//!   login and an empty model list, which the plane's `misfit` reads as any model.

use mintswarm_domain::facts::catalogue::Harness;
use mintswarm_proto::runner::v1::{self as wire, ProbeResult, probe_result};

use super::Merged;
use crate::harness::usage::{self, LoginClass, Setup};

/// The fact that tells whether the harness is logged in.
pub const LOGGED_IN: &str = "logged_in";

/// The fact that tells how the harness holds its credentials.
pub const CREDENTIAL_MODE: &str = "credential_mode";

/// The id of the model probe of the harness result `id`.
pub fn models_id(id: &str) -> String {
    format!("{id}.models")
}

/// Adds the login facts and the model probes to `results`, keeping them sorted by id, and gives
/// the harnesses of `enabled` that were found.
pub(super) async fn enrich(
    results: &mut Vec<ProbeResult>,
    merged: &Merged,
    enabled: &[Harness],
    setup: &Setup,
) -> Vec<wire::Harness> {
    let mut harnesses = Vec::new();
    for &harness in Harness::ALL {
        let id = format!("harness.{}", harness.name());
        let Some(result) = results.iter_mut().find(|result| result.id == id) else {
            continue;
        };
        let models = ProbeResult {
            id: models_id(&id),
            source: result.source.clone(),
            observed_at: result.observed_at,
            result: Some(probe_result::Result::Unknown(probe_result::Unknown {})),
        };
        if let Some(probe_result::Result::Known(known)) = &mut result.result {
            let setup = Setup {
                deadline: merged
                    .get(harness.name())
                    .map_or(setup.deadline, |(_, definition)| definition.timeout()),
                ..setup.clone()
            };
            let told = login_facts(usage::login(harness, &setup).await.class);
            if let Some((logged_in, mode)) = told {
                known
                    .facts
                    .insert(LOGGED_IN.to_owned(), fact_flag(logged_in));
                known
                    .facts
                    .insert(CREDENTIAL_MODE.to_owned(), fact_text(mode));
            }
            if enabled.contains(&harness) {
                let (logged_in, mode) = told.unwrap_or((false, ""));
                harnesses.push(wire::Harness {
                    id: harness.name().to_owned(),
                    version: known.version.clone().unwrap_or_default(),
                    logged_in,
                    credential_mode: mode.to_owned(),
                    models: Vec::new(),
                });
            }
        }
        results.push(models);
    }
    results.sort_by(|a, b| a.id.cmp(&b.id));
    harnesses
}

/// `logged_in` and `credential_mode` for a login, `None` when it was not told.
fn login_facts(class: LoginClass) -> Option<(bool, &'static str)> {
    match class {
        LoginClass::Subscription => Some((true, "subscription")),
        LoginClass::Variable(_) => Some((true, "variable")),
        LoginClass::Other => Some((true, "other")),
        LoginClass::LoggedOut => Some((false, "logged_out")),
        LoginClass::Unknown | LoginClass::Ended(_) => None,
    }
}

fn fact_flag(flag: bool) -> probe_result::Fact {
    probe_result::Fact {
        value: Some(probe_result::fact::Value::Flag(flag)),
    }
}

fn fact_text(text: &str) -> probe_result::Fact {
    probe_result::Fact {
        value: Some(probe_result::fact::Value::Text(text.to_owned())),
    }
}
