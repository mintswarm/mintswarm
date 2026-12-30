//! `project fields setup`: creates the fields and options a tracker's mapping names in field mode
//! that its field account lacks, with the operator's token (#313, as #900 re-scopes it).
//!
//! It reads the tracker's mapping at the head of the settings location, takes the fields of its
//! field-mode state, verdicts, short title and field roles ([`field_mode_fields`]), and lists the
//! field account's issue fields. A missing field is created with all its options; a present
//! single-select field missing some options gets them in one write that keeps every option it
//! holds by id, so none is renamed or removed. Labels and a field-mode components field are left
//! out: the probe reports missing labels, and a components field's options are the project's
//! components.
//!
//! It prints `present`, `created` or `refused <status>` per field and option, and exits
//! [`FAILED`] when anything was refused, after making the rest. It opens no database and writes
//! no file, document or id.

use std::io::Write;

use mintswarm_config::load_tracker_mapping;
use mintswarm_core::field_ids::{FieldShape, field_account, field_mode_fields};
use mintswarm_core::pins::{HostedLocations, HostedRepo, PinHost};
use mintswarm_github::{IssueField, IssueFieldWrites, Written};

use super::{
    FAILED, PASSED, REFUSED, Refusal, Request, line, load, operator_host, organisation_only,
    read_token,
};

/// The subcommand's name in its lines.
const COMMAND: &str = "mintswarm-server project fields setup";

/// Runs setup for `request`, as the module describes: exit [`PASSED`], [`FAILED`] or
/// [`REFUSED`].
pub async fn run(request: &Request, out: &mut impl Write, err: &mut impl Write) -> u8 {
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
    let location = record.settings();
    let head = match host
        .branch_head(&HostedRepo::of_location(location), &location.git_ref)
        .await
    {
        Ok(head) => head,
        Err(error) => {
            return refuse(
                err,
                FAILED,
                &format!("the settings location's head cannot be read: {error}"),
            );
        }
    };
    let reads = HostedLocations::new(&host);
    let document = match load_tracker_mapping(&reads, record, &tracker.tracker_key, &head).await {
        Ok(document) => document,
        Err(error) => {
            return refuse(
                err,
                FAILED,
                &format!("the tracker's mapping does not load at {}: {error}", head.0),
            );
        }
    };
    let fields = match field_mode_fields(document.typed()) {
        Ok(fields) => fields,
        Err(error) => {
            return refuse(
                err,
                FAILED,
                &format!("the tracker's mapping does not type: {error}"),
            );
        }
    };
    if fields.is_empty() {
        line(
            out,
            "nothing to set up: the mapping names no field in field mode",
        );
        return PASSED;
    }
    match organisation_only(&loaded.api, tracker, &token).await {
        Ok(Ok(())) => {}
        Ok(Err(Refusal(message))) => return refuse(err, REFUSED, &message),
        Err(message) => return refuse(err, FAILED, &message),
    }
    let account = field_account(tracker);
    let writes = match IssueFieldWrites::new(&loaded.api, &account.0, token) {
        Ok(writes) => writes,
        Err(error) => return refuse(err, REFUSED, &format!("the field account: {error}")),
    };
    let listed = match writes.fields().await {
        Ok(listed) => listed,
        Err(error) => {
            return refuse(
                err,
                FAILED,
                &format!("the field account's issue fields cannot be listed: {error}"),
            );
        }
    };
    let mut refused = false;
    for (name, shape) in &fields {
        let outcome = match listed.iter().find(|field| field.name == *name) {
            Some(field) => complete(&writes, field, shape, out).await,
            None => create(&writes, name, shape, out).await,
        };
        match outcome {
            Ok(any_refused) => refused |= any_refused,
            Err(message) => {
                let _ = writeln!(err, "{COMMAND}: {message}");
                refused = true;
            }
        }
    }
    if refused { FAILED } else { PASSED }
}

/// The word a result is printed as: `present`, `created` or `refused <status>`.
fn word(written: Written) -> String {
    match written {
        Written::Created => "created".to_owned(),
        Written::Present => "present".to_owned(),
        Written::Refused(status) => format!("refused {status}"),
    }
}

fn field_line(out: &mut impl Write, written: Written, name: &str) {
    line(out, &format!("{} field {name:?}", word(written)));
}

fn option_line(out: &mut impl Write, written: Written, field: &str, option: &str) {
    line(
        out,
        &format!("{} option {field:?} {option:?}", word(written)),
    );
}

/// Creates the missing field `name` of `shape`, printing the field's and each option's result;
/// whether anything was refused.
async fn create(
    writes: &IssueFieldWrites,
    name: &str,
    shape: &FieldShape,
    out: &mut impl Write,
) -> Result<bool, String> {
    let options = match shape {
        FieldShape::SingleSelect(options) => Some(options.as_slice()),
        FieldShape::Text => None,
    };
    let created = writes
        .create_field(name, options)
        .await
        .map_err(|error| format!("the field {name:?} cannot be created: {error}"))?;
    field_line(out, created.field, name);
    for (option, written) in &created.options {
        option_line(out, *written, name, option);
    }
    let refused = |written: &Written| matches!(written, Written::Refused(_));
    Ok(refused(&created.field) || created.options.iter().any(|(_, written)| refused(written)))
}

/// Adds the options of `shape` that the present `field` lacks, printing the field's and each
/// option's result; whether anything was refused. A text field, and a field whose options are
/// all there, sends no write.
async fn complete(
    writes: &IssueFieldWrites,
    field: &IssueField,
    shape: &FieldShape,
    out: &mut impl Write,
) -> Result<bool, String> {
    field_line(out, Written::Present, &field.name);
    let FieldShape::SingleSelect(wanted) = shape else {
        return Ok(false);
    };
    let held = writes
        .field(field.id)
        .await
        .map_err(|error| format!("the field {:?} cannot be read: {error}", field.name))?
        .map(|field| field.options)
        .unwrap_or_default();
    let mut missing = Vec::new();
    for option in wanted {
        if held.iter().any(|(_, name)| name == option) {
            option_line(out, Written::Present, &field.name, option);
        } else {
            missing.push(option.clone());
        }
    }
    if missing.is_empty() {
        return Ok(false);
    }
    let added = writes
        .add_options(field.id, &held, &missing)
        .await
        .map_err(|error| {
            format!(
                "the options of the field {:?} cannot be added: {error}",
                field.name
            )
        })?;
    let mut refused = false;
    for (option, written) in &added {
        option_line(out, *written, &field.name, option);
        refused |= matches!(written, Written::Refused(_));
    }
    Ok(refused)
}
