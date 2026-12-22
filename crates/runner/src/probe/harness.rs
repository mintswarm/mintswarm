//! What the harness probes add beyond their definitions: the login facts, the model probe and the
//! `Harness` list that `Hello` and `CapabilitiesUpdate` carry.
//!
//! - **Login facts.** A harness probe whose result is known gains `logged_in` and
//!   `credential_mode` from [`usage::login`], run in the probe's own task within what is left of
//!   its definition's timeout (`add_login`): a subscription login gives true and
//!   `subscription`, a key, token or endpoint variable true and `variable`, another login true
//!   and `other`, and a logged-out CLI false and `logged_out`. A login that cannot be told, or
//!   that the timeout cuts off, adds no fact.
//!
//! For each catalogue harness with a result `harness.<name>`, once every probe has run
//! (`enrich`):
//!
//! - **Model probe.** A result `harness.<name>.models` is added as `unknown`, since no harness
//!   exposes the models it can run, with the harness result's source and time.
//! - **`Harness`.** A known harness that `runner.yaml` enables is listed with its version, its
//!   login facts and an empty model list, which the plane's `misfit` reads as any model.

use std::time::Instant;

use mintswarm_domain::facts::catalogue::Harness;
use mintswarm_proto::runner::v1::{self as wire, ProbeResult, probe_result};

use crate::harness::usage::{self, LoginClass, Setup};

/// The fact that tells whether the harness is logged in.
pub const LOGGED_IN: &str = "logged_in";

/// The fact that tells how the harness holds its credentials.
pub const CREDENTIAL_MODE: &str = "credential_mode";

/// The id of the model probe of the harness result `id`.
pub fn models_id(id: &str) -> String {
    format!("{id}.models")
}

/// Adds the login facts of the catalogue harness named `name` to a known `value`, asking its CLI
/// no later than `deadline`. Nothing for a name the catalogue does not know or an `unknown`
/// value.
pub(super) async fn add_login(
    name: &str,
    value: &mut probe_result::Result,
    deadline: Instant,
    setup: &Setup,
) {
    let Some(harness) = Harness::ALL.iter().copied().find(|h| h.name() == name) else {
        return;
    };
    let probe_result::Result::Known(probe_result::Known { facts, .. }) = value else {
        return;
    };
    let left = deadline.saturating_duration_since(Instant::now());
    if left.is_zero() {
        return;
    }
    let setup = Setup {
        deadline: left,
        ..setup.clone()
    };
    if let Some((logged_in, mode)) = login_facts(usage::login(harness, &setup).await.class) {
        let fact = |value| probe_result::Fact { value: Some(value) };
        facts.insert(
            LOGGED_IN.to_owned(),
            fact(probe_result::fact::Value::Flag(logged_in)),
        );
        facts.insert(
            CREDENTIAL_MODE.to_owned(),
            fact(probe_result::fact::Value::Text(mode.to_owned())),
        );
    }
}

/// Adds the model probes to `results`, keeping them sorted by id, and gives the harnesses of
/// `enabled` that were found.
pub(super) fn enrich(results: &mut Vec<ProbeResult>, enabled: &[Harness]) -> Vec<wire::Harness> {
    let mut harnesses = Vec::new();
    for &harness in Harness::ALL {
        let id = format!("harness.{}", harness.name());
        let Some(result) = results.iter().find(|result| result.id == id) else {
            continue;
        };
        let models = ProbeResult {
            id: models_id(&id),
            source: result.source.clone(),
            observed_at: result.observed_at,
            result: Some(probe_result::Result::Unknown(probe_result::Unknown {})),
        };
        if let Some(probe_result::Result::Known(known)) = &result.result
            && enabled.contains(&harness)
        {
            let logged_in = matches!(
                known
                    .facts
                    .get(LOGGED_IN)
                    .and_then(|fact| fact.value.as_ref()),
                Some(probe_result::fact::Value::Flag(true))
            );
            let credential_mode = match known
                .facts
                .get(CREDENTIAL_MODE)
                .and_then(|fact| fact.value.as_ref())
            {
                Some(probe_result::fact::Value::Text(mode)) => mode.clone(),
                _ => String::new(),
            };
            harnesses.push(wire::Harness {
                id: harness.name().to_owned(),
                version: known.version.clone().unwrap_or_default(),
                logged_in,
                credential_mode,
                models: Vec::new(),
            });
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
