//! `project fields check`: the operator check of one tracker (#313, design #299 §4.4, as #900
//! re-scopes it), with the operator's token.
//!
//! For each field role of the tracker's mapping that is not `off`, it resolves the role's entry
//! at the head of the settings location ([`resolve_head`], which tracks the row as the
//! `WorkHead` read does), lists the field's options through the [`GitHubFieldCatalogue`], and
//! compares them with the mapping ([`operator_findings`]). With no finding it records the pass
//! ([`PgFieldMaps::check_passed`]): `ok`, `full_checked_at`, the mapping findings cleared.
//! Otherwise it records the findings ([`PgFieldMaps::check_failed`]) and prints each; no
//! `field_map_drift` event is appended and no operator warning raised, since the findings go to
//! the operator here. Then it makes the settings-location checks ([`settings::run`]), which
//! write nothing to `field_maps`.
//!
//! It exits [`FAILED`] when a role has a finding or an error, or a settings check an error, and
//! [`PASSED`] otherwise, warnings included.

use std::collections::BTreeMap;
use std::io::Write;

use mintswarm_config::{TrackerMapping, load_tracker_mapping};
use mintswarm_core::blob::PgBlobs;
use mintswarm_core::field_ids::field_account;
use mintswarm_core::field_maps::{PgFieldMaps, operator_findings, resolve_head};
use mintswarm_core::pins::{HostedLocations, HostedRepo, PinHost};
use mintswarm_core::plane;
use mintswarm_domain::field::{FieldCatalogue, FieldError, FieldFinding, FieldSource, FieldValue};
use mintswarm_domain::project::{ProjectRecord, Tracker};
use mintswarm_domain::role::{PriorityRole, Role, SizeRole};
use mintswarm_github::{GitHubFieldCatalogue, KeyStoreEnv, KeyStoreError, Token};

use super::settings;
use super::{
    FAILED, OperatorTokens, PASSED, REFUSED, Refusal, Request, line, load, operator_host,
    organisation_only, read_token, split,
};
use mintswarm_core::pins::github::GitHubPinHost;

/// The subcommand's name in its lines.
const COMMAND: &str = "mintswarm-server project fields check";

/// What the check reads and records through.
struct Context<'a> {
    api: &'a str,
    token: &'a Token,
    host: &'a GitHubPinHost<OperatorTokens>,
    maps: &'a PgFieldMaps,
    blobs: &'a PgBlobs,
    record: &'a ProjectRecord,
    tracker: &'a Tracker,
}

/// Runs the check for `request`, as the module describes, the SecretStore opening with `env`:
/// exit [`PASSED`], [`FAILED`] or [`REFUSED`].
pub async fn run(
    request: &Request,
    env: Result<KeyStoreEnv, KeyStoreError>,
    out: &mut impl Write,
    err: &mut impl Write,
) -> u8 {
    let refuse = |err: &mut dyn Write, code: u8, message: &str| {
        let _ = writeln!(err, "{COMMAND}: {message}");
        code
    };
    let (loaded, token) = match load(request).and_then(|loaded| {
        let token = read_token(request.token_file.as_deref())?;
        Ok((loaded, token))
    }) {
        Ok(loaded) => loaded,
        Err(Refusal(message)) => return refuse(err, REFUSED, &message),
    };
    let Some(tracker) = loaded.tracker.as_ref() else {
        return refuse(err, REFUSED, "--tracker is required");
    };
    let record = &loaded.record;
    let host = operator_host(&loaded.api, &token);
    match field_mode_roles(&host, record, tracker).await {
        Ok(false) => {}
        Ok(true) => match organisation_only(&loaded.api, tracker, &token).await {
            Ok(Ok(())) => {}
            Ok(Err(Refusal(message))) => return refuse(err, REFUSED, &message),
            Err(message) => return refuse(err, FAILED, &message),
        },
        Err(message) => return refuse(err, FAILED, &message),
    }
    let pool = match plane::database_config(&loaded.config.database)
        .map_err(|error| error.to_string())
        .and_then(|database| plane::open_pool(&database).map_err(|error| error.to_string()))
    {
        Ok(pool) => pool,
        Err(error) => {
            return refuse(
                err,
                FAILED,
                &format!("the database cannot be opened: {error}"),
            );
        }
    };
    let maps = PgFieldMaps::new(pool.clone());
    let blobs = PgBlobs::new(pool.clone());
    let context = Context {
        api: &loaded.api,
        token: &token,
        host: &host,
        maps: &maps,
        blobs: &blobs,
        record,
        tracker,
    };
    let mut failed = false;
    failed |= check_role::<SizeRole>(&context, out, err).await;
    failed |= check_role::<PriorityRole>(&context, out, err).await;
    let checks = settings::Inputs {
        config: &loaded.config,
        record,
        api: &loaded.api,
        token: &token,
        host: &host,
        env,
    };
    failed |= settings::run(checks, out).await;
    if failed { FAILED } else { PASSED }
}

/// Whether the tracker's mapping at the settings head puts a field role in field mode, read
/// before anything is recorded, so a user account is refused first.
async fn field_mode_roles(
    host: &GitHubPinHost<OperatorTokens>,
    record: &ProjectRecord,
    tracker: &Tracker,
) -> Result<bool, String> {
    let location = record.settings();
    let head = host
        .branch_head(&HostedRepo::of_location(location), &location.git_ref)
        .await
        .map_err(|error| format!("the settings location's head cannot be read: {error}"))?;
    let reads = HostedLocations::new(host);
    let document = load_tracker_mapping(&reads, record, &tracker.tracker_key, &head)
        .await
        .map_err(|error| format!("the tracker's mapping does not load at {}: {error}", head.0))?;
    let mapping = TrackerMapping::from_document(document.typed())
        .map_err(|error| format!("the tracker's mapping does not type: {error}"))?;
    let field = |source: Option<&FieldSource>| matches!(source, Some(FieldSource::Field { .. }));
    Ok(field(
        mapping
            .field_map::<SizeRole>()
            .as_ref()
            .map(|map| map.source()),
    ) || field(
        mapping
            .field_map::<PriorityRole>()
            .as_ref()
            .map(|map| map.source()),
    ))
}

/// Checks field role `R` of the context's tracker, printing its result; whether it failed: a
/// finding, or an error.
async fn check_role<R: Role>(
    context: &Context<'_>,
    out: &mut impl Write,
    err: &mut impl Write,
) -> bool {
    let tracker = &context.tracker.tracker_key;
    let role = R::NAME;
    let mut error = |message: String| {
        let _ = writeln!(err, "{COMMAND}: {tracker} {role}: {message}");
        true
    };
    let resolved = match resolve_head::<R, _, _>(
        context.maps,
        context.host,
        context.blobs,
        context.record,
        tracker,
    )
    .await
    {
        Ok(Some(resolved)) => resolved,
        Ok(None) => {
            line(out, &format!("{tracker} {role} off, not checked"));
            return false;
        }
        Err(cause) => return error(format!("the mapping cannot be resolved: {cause}")),
    };
    let field = resolved.map.field_ref();
    let (owner, name) = split(&context.tracker.locator);
    let account = field_account(context.tracker);
    let owner = match &field.source {
        FieldSource::Field { .. } => account.0.as_str(),
        FieldSource::Labels { .. } => owner,
    };
    let catalogue = match GitHubFieldCatalogue::new(context.api, owner, name, context.token.clone())
    {
        Ok(catalogue) => catalogue,
        Err(cause) => return error(format!("the tracker's field cannot be read: {cause}")),
    };
    let listed: Option<Vec<FieldValue>> = match catalogue.options(&field).await {
        Ok(listed) => Some(listed),
        Err(FieldError::Field(FieldFinding::FieldMissing)) => None,
        Err(cause) => return error(format!("the field's options cannot be listed: {cause}")),
    };
    let row = match context.maps.get(&resolved.key, None).await {
        Ok((row, _)) => row,
        Err(cause) => return error(format!("the role's row cannot be read: {cause}")),
    };
    let findings = operator_findings(&resolved.map, listed.as_deref(), row.as_ref());
    let ids: BTreeMap<String, u64> = listed
        .iter()
        .flatten()
        .filter_map(|value| Some((value.name.clone(), value.option_id?)))
        .collect();
    let recorded = if findings.is_empty() {
        context
            .maps
            .check_passed(&resolved.key, &resolved.sha256, ids)
            .await
    } else {
        context
            .maps
            .check_failed(&resolved.key, &resolved.sha256, ids, &findings)
            .await
    };
    match recorded {
        Ok(true) => {}
        Ok(false) => {
            return error(
                "the role's mapping changed under the check, which records nothing; run it again"
                    .to_owned(),
            );
        }
        Err(cause) => return error(format!("the check cannot be recorded: {cause}")),
    }
    if findings.is_empty() {
        line(out, &format!("{tracker} {role} ok"));
        return false;
    }
    line(out, &format!("{tracker} {role} drifted"));
    for finding in &findings {
        let option = finding
            .option
            .as_ref()
            .map(|option| format!(" {option:?}"))
            .unwrap_or_default();
        line(out, &format!("  {}{option}", finding.finding.as_str()));
    }
    true
}
