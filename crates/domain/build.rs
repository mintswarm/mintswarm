//! Generates `OUT_DIR/artefact_kind.rs`, the domain `ArtefactKind`, from the proto
//! `ArtefactKind` in `api/proto/mintswarm/runner/v1/artefact.proto`, the one list of kinds, and
//! the string and null rule tables of the data messages: `OUT_DIR/string_rules.rs` for every
//! message reachable from an `artefact_data` option, and, for the test fixtures,
//! `OUT_DIR/string_rules_fixture.rs` and `OUT_DIR/string_rules_fixture.bin`, the table and the
//! encoded descriptor set of `tests/fixtures/string_rules.proto`.
//!
//! The proto is compiled with `protox`, and each value's `artefact_class`, `artefact_data`,
//! `artefact_without_frontmatter` and `artefact_data_only` options are read through the
//! `prost-reflect` pool `protox` builds, which keeps extension options; `prost_types` descriptors
//! drop them. The generator is `src/artefact/codegen.rs`, included by `#[path]` so its unit tests
//! run with the crate's. A value without a class, or with it unspecified, a malformed data name,
//! both frontmatter options, or the data-only option without `artefact_data` or together with
//! `artefact_without_frontmatter` fails the build, naming the value.
//!
//! The rule tables come from `src/artefact/rules_codegen.rs`, also included by `#[path]`, over
//! one pool holding `artefact.proto`, `data.proto` and `events.proto`, the files that hold or may
//! hold data messages, and the fixture proto. A message carrying `external_schema` is left out:
//! the reader keeps its plain line-break check under it. A field option the schema generator
//! would refuse fails the build, naming the field.
//!
//! Only those protos, this file and the two generators are watched, so no other proto edit
//! reruns it.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use prost_reflect::{DescriptorPool, FieldDescriptor, Kind, MessageDescriptor, Value};

#[path = "src/artefact/codegen.rs"]
mod codegen;

#[path = "src/artefact/rules_codegen.rs"]
mod rules_codegen;

/// The proto, relative to `api/proto`.
const PROTO: &str = "mintswarm/runner/v1/artefact.proto";

/// The protos besides [`PROTO`] that hold or may hold data messages, relative to `api/proto`.
const DATA_PROTOS: [&str; 2] = [
    "mintswarm/runner/v1/data.proto",
    "mintswarm/runner/v1/events.proto",
];

/// The fixture proto of the string and null rules, relative to `tests/fixtures`.
const FIXTURE: &str = "string_rules.proto";

/// The package of the fixture proto's messages.
const FIXTURE_PACKAGE: &str = "mintswarm.domain.fixtures";

/// The full name of the field option setting a string field's rule.
const STRING_RULE: &str = "mintswarm.runner.v1.string_rule";

/// The full name of the field option marking a string that may span lines.
const MULTILINE: &str = "mintswarm.runner.v1.multiline";

/// The full name of the field option marking a field that must be present.
const PRESENT: &str = "mintswarm.runner.v1.present";

/// The full name of the message option marking never-null repeated fields.
const NEVER_NULL: &str = "mintswarm.runner.v1.never_null";

/// The full name of the message option of a placeholder with an external schema.
const EXTERNAL_SCHEMA: &str = "mintswarm.runner.v1.external_schema";

/// The full name of the enum the kinds come from.
const ENUM: &str = "mintswarm.runner.v1.ArtefactKind";

/// The full name of the class option on its values.
const OPTION: &str = "mintswarm.runner.v1.artefact_class";

/// The full name of the data message option on its values.
const DATA: &str = "mintswarm.runner.v1.artefact_data";

/// The full name of the option that marks a kind without frontmatter.
const WITHOUT_FRONTMATTER: &str = "mintswarm.runner.v1.artefact_without_frontmatter";

/// The full name of the option that marks a data-only kind.
const DATA_ONLY: &str = "mintswarm.runner.v1.artefact_data_only";

fn main() -> ExitCode {
    // Read at run time: in a shared target, cargo may run a script compiled in another source
    // folder, which `env!` would name. Cargo reruns it for this folder only if a watched path
    // starts with `manifest` as given, so never make them all relative or shorten with `parent()`.
    // gate-inputs: api/proto/**
    let Some(manifest) = env::var_os("CARGO_MANIFEST_DIR").map(PathBuf::from) else {
        eprintln!("CARGO_MANIFEST_DIR is not set");
        return ExitCode::FAILURE;
    };
    let root = manifest.join("../../api/proto");
    let fixtures = manifest.join("tests/fixtures");
    for proto in std::iter::once(PROTO).chain(DATA_PROTOS) {
        println!("cargo:rerun-if-changed={}", root.join(proto).display());
    }
    println!(
        "cargo:rerun-if-changed={}",
        fixtures.join(FIXTURE).display()
    );
    println!("cargo:rerun-if-changed=build.rs");
    // The generators are compiled into this script, so an edit to either must rerun it.
    println!("cargo:rerun-if-changed=src/artefact/codegen.rs");
    println!("cargo:rerun-if-changed=src/artefact/rules_codegen.rs");

    match generate(&root, &fixtures) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{PROTO}: {error}");
            ExitCode::FAILURE
        }
    }
}

/// Reads the values and their options, and writes the generated enum and the rule tables.
fn generate(root: &Path, fixtures: &Path) -> Result<(), String> {
    let mut compiler =
        protox::Compiler::new([root, fixtures]).map_err(|error| error.to_string())?;
    for proto in std::iter::once(PROTO).chain(DATA_PROTOS) {
        compiler
            .open_file(root.join(proto))
            .map_err(|error| error.to_string())?;
    }
    compiler
        .open_file(fixtures.join(FIXTURE))
        .map_err(|error| format!("{FIXTURE}: {error}"))?;
    let pool = compiler.descriptor_pool();
    let kinds = pool
        .get_enum_by_name(ENUM)
        .ok_or_else(|| format!("{ENUM} is not defined"))?;
    let extension = |name: &str| {
        pool.get_extension_by_name(name)
            .ok_or_else(|| format!("{name} is not defined"))
    };
    let option = extension(OPTION)?;
    let data = extension(DATA)?;
    let without_frontmatter = extension(WITHOUT_FRONTMATTER)?;
    let data_only = extension(DATA_ONLY)?;

    let values: Vec<codegen::Value> = kinds
        .values()
        .filter(|value| value.number() != 0)
        .map(|value| {
            let options = value.options();
            let class = options
                .has_extension(&option)
                .then(|| match options.get_extension(&option).as_ref() {
                    Value::EnumNumber(number) => Some(*number),
                    _ => None,
                })
                .flatten();
            let data = options
                .has_extension(&data)
                .then(|| match options.get_extension(&data).as_ref() {
                    Value::String(name) => Some(name.clone()),
                    _ => None,
                })
                .flatten();
            let without_frontmatter = options.has_extension(&without_frontmatter)
                && matches!(
                    options.get_extension(&without_frontmatter).as_ref(),
                    Value::Bool(true)
                );
            let data_only = options.has_extension(&data_only)
                && matches!(
                    options.get_extension(&data_only).as_ref(),
                    Value::Bool(true)
                );
            codegen::Value {
                name: value.name().to_owned(),
                class,
                data,
                without_frontmatter,
                data_only,
            }
        })
        .collect();
    let source = codegen::generate(&values)?;

    let roots: Vec<String> = values
        .iter()
        .filter_map(|value| value.data.clone())
        .collect();
    let rules = rules_codegen::generate("STRING_RULES", &reachable(&pool, &roots)?)?;
    let fixture_roots: Vec<String> = pool
        .all_messages()
        .filter(|message| message.package_name() == FIXTURE_PACKAGE)
        .map(|message| message.full_name().to_owned())
        .collect();
    let fixture_rules =
        rules_codegen::generate("FIXTURE_RULES", &reachable(&pool, &fixture_roots)?)
            .map_err(|error| format!("{FIXTURE}: {error}"))?;

    let out = env::var_os("OUT_DIR")
        .map(PathBuf::from)
        .ok_or("OUT_DIR is not set")?;
    let write = |name: &str, bytes: &[u8]| {
        fs::write(out.join(name), bytes).map_err(|error| format!("{name}: {error}"))
    };
    write("artefact_kind.rs", source.as_bytes())?;
    write("string_rules.rs", rules.as_bytes())?;
    write("string_rules_fixture.rs", fixture_rules.as_bytes())?;
    write("string_rules_fixture.bin", &pool.encode_to_vec())
}

/// The messages `roots` name and every message their fields reach, leaving out placeholders
/// with an external schema and the well-known types, read into the rule generator's input.
fn reachable(
    pool: &DescriptorPool,
    roots: &[String],
) -> Result<Vec<rules_codegen::Message>, String> {
    let mut seen: Vec<String> = Vec::new();
    let mut queue: Vec<MessageDescriptor> = roots
        .iter()
        .map(|name| {
            pool.get_message_by_name(name)
                .ok_or_else(|| format!("the data message {name} is not defined"))
        })
        .collect::<Result<_, _>>()?;
    let mut messages = Vec::new();
    while let Some(message) = queue.pop() {
        if seen.iter().any(|name| name == message.full_name()) || !described(pool, &message) {
            continue;
        }
        seen.push(message.full_name().to_owned());
        let mut fields = Vec::new();
        for field in message.fields() {
            let kind = match field.kind() {
                Kind::String => rules_codegen::FieldKind::String,
                Kind::Message(nested) if described(pool, &nested) => {
                    let name = nested.full_name().to_owned();
                    queue.push(nested);
                    rules_codegen::FieldKind::Message(Some(name))
                }
                Kind::Message(_) => rules_codegen::FieldKind::Message(None),
                _ => rules_codegen::FieldKind::Other,
            };
            fields.push(rules_codegen::Field {
                name: field.name().to_owned(),
                kind,
                list: field.is_list(),
                rule: field_option(pool, &field, STRING_RULE).map_or(0, |value| match value {
                    Value::EnumNumber(number) => number,
                    _ => 0,
                }),
                multiline: field_option(pool, &field, MULTILINE) == Some(Value::Bool(true)),
                present: field_option(pool, &field, PRESENT) == Some(Value::Bool(true)),
            });
        }
        let never_null = pool
            .get_extension_by_name(NEVER_NULL)
            .is_some_and(|option| {
                let options = message.options();
                options.has_extension(&option)
                    && matches!(options.get_extension(&option).as_ref(), Value::Bool(true))
            });
        messages.push(rules_codegen::Message {
            name: message.full_name().to_owned(),
            never_null,
            fields,
        });
    }
    Ok(messages)
}

/// Whether the rule table describes `message`: it is neither a well-known type nor a
/// placeholder carrying `external_schema`.
fn described(pool: &DescriptorPool, message: &MessageDescriptor) -> bool {
    if message.package_name() == "google.protobuf" {
        return false;
    }
    !pool
        .get_extension_by_name(EXTERNAL_SCHEMA)
        .is_some_and(|option| message.options().has_extension(&option))
}

/// The value of `field`'s option `name`, when it is set.
fn field_option(pool: &DescriptorPool, field: &FieldDescriptor, name: &str) -> Option<Value> {
    let option = pool.get_extension_by_name(name)?;
    let options = field.options();
    options
        .has_extension(&option)
        .then(|| options.get_extension(&option).into_owned())
}
