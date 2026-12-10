//! `cargo xtask`: repository tasks. Every path a task reads or writes is a named argument,
//! resolved against the working directory, except for `pack tooling` and `pack plugin`, whose
//! command lines the release fixes: their paths are fixed, relative to the working directory,
//! which must be the repository root.
//!
//! - `schemas --api A` writes the schemas generated from Rust types under `A/schemas/` (the
//!   tenet ones as YAML).
//! - `schemas --check --api A --attributes F --vendor-script S` fails when a committed schema
//!   under `A` differs from the generated one, when the vendored OTLP protos in the fetcher's
//!   directory (the directory of `S`, under `A`) are not the pinned set, when the whitespace
//!   attribute that the root attributes file `F` and the `.gitattributes` files under `A` give
//!   is unset on any other file than the vendored ones, or when the fetcher `S` does not refuse
//!   to fetch without its recorded hash.
//! - `tenet-imports --config C --clones D` validates the tenet packs the config `C` imports from
//!   other repositories, at their pins, with this workspace's validator, keeping bare clones
//!   under `D`.
//! - `xref-verify --api URL --upstream O/R --fork O/R --run-tag T --wait S --report F --summary M`
//!   checks which reference forms written on the fork `--fork` create cross-reference events on
//!   the upstream `--upstream`, through the REST API at `URL`, with the token from
//!   `XREF_VERIFY_TOKEN`, waiting `S` seconds (at most 2400) for the events; it writes the JSON
//!   report to `F` and appends a table to `M`. It runs only from the manually dispatched
//!   `xref-verify` workflow.
//! - `ort-fetch --cargo-config C` fetches pyke's static onnxruntime archive for the host into the
//!   `ORT_LIB_LOCATION` the cargo config `C` gives, which must be `build/ort/<version>` relative
//!   to the config's root, and checks it against the SHA-256 in `ort.tsv`; it makes no request
//!   when that archive is already unpacked there.
//! - `model-fetch --pins P --dir D [--record]` fetches the files the model pins file `P` names
//!   into `D/models/<stem of P>/`, each checked against its SHA-256 in `P` and skipped when
//!   already present; `--record` fetches the files without a hash and writes their hashes into
//!   `P`, checking each file Hugging Face stores in LFS against its tree listing first.
//! - `pack tooling --version X.Y.Z` packs the tooling archive from HEAD: the files
//!   `packaging/release/tooling.txt` selects, under `tree/`, beside `LICENSE.md` and the model
//!   pins file, with the release tag `vX.Y.Z` written into the adopter's glossary workflow. It
//!   writes `build/dist/mintswarm-tooling.tar.xz` and its `.sha256`, and nothing else; `X.Y.Z`
//!   must be the workspace version of HEAD's `Cargo.toml`.
//! - `pack tooling --check` writes nothing: it checks at HEAD that the list selects the adopter's
//!   gates and glossary workflows and the yq action they use, that the glossary workflow takes
//!   the workspace version's tag, and the shipped workflows against their rules.
//! - `pack plugin` packs the plugin archive: the session plugin's files at HEAD under
//!   `mintswarm-session/`, with the bundles `pnpm --dir mcp build` wrote under its `build/mcp/`,
//!   beside `LICENSE.md` and the repository's marketplace with the plugin's source rewritten to
//!   `./mintswarm-session`. It writes `build/dist/mintswarm-session-plugin.tar.xz` and its
//!   `.sha256`, and nothing else.

use std::path::{Path, PathBuf};
use std::process::ExitCode;

mod attributes;
mod fetch;
mod model_fetch;
mod ort_fetch;
mod pack;
mod pack_plugin;
mod schemas;
mod tenet_imports;
mod vendored;
mod workflows;
mod xref_verify;

const USAGE: &str = "usage: cargo xtask schemas --api <dir>
       cargo xtask schemas --check --api <dir> --attributes <file> --vendor-script <file>
       cargo xtask tenet-imports --config <file> --clones <dir>
       cargo xtask xref-verify --api <url> --upstream <owner/repo> --fork <owner/repo> \
           --run-tag <tag> --wait <seconds> --report <file> --summary <file>
       cargo xtask ort-fetch --cargo-config <file>
       cargo xtask model-fetch --pins <file> --dir <dir> [--record]
       cargo xtask pack tooling --version <X.Y.Z>
       cargo xtask pack tooling --check
       cargo xtask pack plugin
regenerate this repository's schemas with: cargo xtask schemas --api api";

/// One task, with every path it reads or writes.
#[derive(Debug, PartialEq, Eq)]
enum Task {
    /// Write the generated schemas under `api`.
    Write { api: PathBuf },
    /// Check the schemas, the vendored protos, their attributes and the fetcher.
    Check {
        api: PathBuf,
        attributes: PathBuf,
        vendor_script: PathBuf,
    },
    /// Validate the pinned tenet imports.
    TenetImports { config: PathBuf, clones: PathBuf },
    /// Verify cross-reference events on a scratch repository pair.
    XrefVerify(xref_verify::Options),
    /// Fetch the host's onnxruntime archive where the cargo config points.
    OrtFetch { cargo_config: PathBuf },
    /// Fetch a model's pinned files, or record their first hashes.
    ModelFetch {
        pins: PathBuf,
        dir: PathBuf,
        record: bool,
    },
    /// Pack the tooling archive of HEAD for the workspace version `version`.
    PackTooling { version: String },
    /// Check the tooling archive's workflows at HEAD, writing nothing.
    PackToolingCheck,
    /// Pack the plugin archive of HEAD and the built bundles.
    PackPlugin,
}

/// The command line does not name one task with all its arguments.
#[derive(Debug, PartialEq, Eq)]
struct UsageError;

/// The values of the named flags `args` gives, each once, or a usage error for an unknown,
/// valueless or repeated flag. `switches` take no value; their entry holds an empty string.
fn flags<'a>(
    args: &[&'a str],
    valued: &[&str],
    switches: &[&str],
) -> Result<Vec<(&'a str, &'a str)>, UsageError> {
    let mut found: Vec<(&str, &str)> = Vec::new();
    let mut rest = args.iter();
    while let Some(&flag) = rest.next() {
        let value = if switches.contains(&flag) {
            ""
        } else if valued.contains(&flag) {
            match rest.next() {
                Some(&value) if !value.starts_with("--") => value,
                _ => return Err(UsageError),
            }
        } else {
            return Err(UsageError);
        };
        if found.iter().any(|(name, _)| *name == flag) {
            return Err(UsageError);
        }
        found.push((flag, value));
    }
    Ok(found)
}

/// The value of `flag`, which must be present.
fn required(found: &[(&str, &str)], flag: &str) -> Result<PathBuf, UsageError> {
    found
        .iter()
        .find(|(name, _)| *name == flag)
        .map(|(_, value)| PathBuf::from(value))
        .ok_or(UsageError)
}

/// The value of `flag`, which must be present, as a string.
fn required_str(found: &[(&str, &str)], flag: &str) -> Result<String, UsageError> {
    found
        .iter()
        .find(|(name, _)| *name == flag)
        .map(|(_, value)| (*value).to_owned())
        .ok_or(UsageError)
}

/// The task the arguments name.
fn parse(args: &[&str]) -> Result<Task, UsageError> {
    match args {
        ["schemas", rest @ ..] => {
            let found = flags(
                rest,
                &["--api", "--attributes", "--vendor-script"],
                &["--check"],
            )?;
            let api = required(&found, "--api")?;
            if found.iter().any(|(name, _)| *name == "--check") {
                Ok(Task::Check {
                    api,
                    attributes: required(&found, "--attributes")?,
                    vendor_script: required(&found, "--vendor-script")?,
                })
            } else if found.len() == 1 {
                Ok(Task::Write { api })
            } else {
                Err(UsageError)
            }
        }
        ["tenet-imports", rest @ ..] => {
            let found = flags(rest, &["--config", "--clones"], &[])?;
            Ok(Task::TenetImports {
                config: required(&found, "--config")?,
                clones: required(&found, "--clones")?,
            })
        }
        ["xref-verify", rest @ ..] => {
            let found = flags(
                rest,
                &[
                    "--api",
                    "--upstream",
                    "--fork",
                    "--run-tag",
                    "--wait",
                    "--report",
                    "--summary",
                ],
                &[],
            )?;
            Ok(Task::XrefVerify(xref_verify::Options {
                api: required_str(&found, "--api")?,
                upstream: required_str(&found, "--upstream")?,
                fork: required_str(&found, "--fork")?,
                run_tag: required_str(&found, "--run-tag")?,
                wait: required_str(&found, "--wait")?
                    .parse()
                    .ok()
                    .filter(|wait| *wait <= xref_verify::MAX_WAIT)
                    .ok_or(UsageError)?,
                report: required(&found, "--report")?,
                summary: required(&found, "--summary")?,
            }))
        }
        ["ort-fetch", rest @ ..] => {
            let found = flags(rest, &["--cargo-config"], &[])?;
            Ok(Task::OrtFetch {
                cargo_config: required(&found, "--cargo-config")?,
            })
        }
        ["model-fetch", rest @ ..] => {
            let found = flags(rest, &["--pins", "--dir"], &["--record"])?;
            Ok(Task::ModelFetch {
                pins: required(&found, "--pins")?,
                dir: required(&found, "--dir")?,
                record: found.iter().any(|(name, _)| *name == "--record"),
            })
        }
        ["pack", "tooling", rest @ ..] => {
            let found = flags(rest, &["--version"], &["--check"])?;
            match found[..] {
                [("--check", _)] => Ok(Task::PackToolingCheck),
                _ if found.iter().any(|(name, _)| *name == "--check") => Err(UsageError),
                _ => Ok(Task::PackTooling {
                    version: required_str(&found, "--version")?,
                }),
            }
        }
        ["pack", "plugin"] => Ok(Task::PackPlugin),
        _ => Err(UsageError),
    }
}

/// Runs `xref-verify` with the token from its own variable, the system clock and a `reqwest`
/// transport; an inconclusive run is an error, after its report is written.
fn xref_verify(options: &xref_verify::Options) -> Result<(), String> {
    let token = xref_verify::token(&|name| std::env::var(name).ok())?;
    let transport = xref_verify::github::ReqwestTransport::new(&options.api, token)?;
    let clock = xref_verify::github::SystemClock::new();
    match xref_verify::run(options, &transport, &clock)? {
        xref_verify::Verdict::Conclusive => Ok(()),
        xref_verify::Verdict::Inconclusive => Err(format!(
            "inconclusive: a surface's raw control produced no event; see {}",
            options.report.display()
        )),
    }
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let Ok(task) = parse(&args) else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    let result = match task {
        Task::Write { api } => schemas::write(&api).map_err(|e| e.to_string()),
        Task::Check {
            api,
            attributes,
            vendor_script,
        } => schemas::check(
            &api,
            &attributes,
            &vendor_script,
            vendored::TAG,
            vendored::FILES,
        ),
        Task::TenetImports { config, clones } => tenet_imports::check(&config, &clones),
        Task::XrefVerify(options) => xref_verify(&options),
        Task::OrtFetch { cargo_config } => fetch::ReqwestTransport::new()
            .and_then(|transport| ort_fetch::run(&cargo_config, &transport)),
        Task::ModelFetch { pins, dir, record } => fetch::ReqwestTransport::new()
            .and_then(|transport| model_fetch::run(&pins, &dir, record, &transport)),
        Task::PackTooling { version } => pack::tooling(Path::new("."), &version),
        Task::PackToolingCheck => pack::check(Path::new(".")),
        Task::PackPlugin => pack_plugin::plugin(Path::new(".")),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("error: {error}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write(api: &str) -> Task {
        Task::Write { api: api.into() }
    }

    fn check(api: &str, attributes: &str, vendor_script: &str) -> Task {
        Task::Check {
            api: api.into(),
            attributes: attributes.into(),
            vendor_script: vendor_script.into(),
        }
    }

    #[test]
    fn schemas_needs_api() {
        assert_eq!(parse(&["schemas", "--api", "a"]), Ok(write("a")));
        assert_eq!(parse(&["schemas"]), Err(UsageError));
        assert_eq!(parse(&["schemas", "--api"]), Err(UsageError));
    }

    #[test]
    fn check_takes_its_flags_in_any_order() {
        let expected = Ok(check("a", "f", "s"));
        assert_eq!(
            parse(&[
                "schemas",
                "--check",
                "--api",
                "a",
                "--attributes",
                "f",
                "--vendor-script",
                "s"
            ]),
            expected
        );
        assert_eq!(
            parse(&[
                "schemas",
                "--vendor-script",
                "s",
                "--attributes",
                "f",
                "--api",
                "a",
                "--check"
            ]),
            expected
        );
    }

    #[test]
    fn check_needs_each_flag() {
        let full = [
            "--check",
            "--api",
            "a",
            "--attributes",
            "f",
            "--vendor-script",
            "s",
        ];
        for missing in ["--api", "--attributes", "--vendor-script"] {
            let mut args = vec!["schemas"];
            let mut rest = full.iter();
            while let Some(&arg) = rest.next() {
                if arg == missing {
                    rest.next();
                } else {
                    args.push(arg);
                }
            }
            assert_eq!(parse(&args), Err(UsageError), "without {missing}");
        }
    }

    #[test]
    fn write_takes_no_check_flags() {
        assert_eq!(
            parse(&["schemas", "--api", "a", "--attributes", "f"]),
            Err(UsageError)
        );
    }

    #[test]
    fn tenet_imports_takes_its_flags_in_any_order() {
        let expected = Ok(Task::TenetImports {
            config: "c".into(),
            clones: "d".into(),
        });
        assert_eq!(
            parse(&["tenet-imports", "--config", "c", "--clones", "d"]),
            expected
        );
        assert_eq!(
            parse(&["tenet-imports", "--clones", "d", "--config", "c"]),
            expected
        );
        assert_eq!(parse(&["tenet-imports", "--config", "c"]), Err(UsageError));
        assert_eq!(parse(&["tenet-imports", "--clones", "d"]), Err(UsageError));
        assert_eq!(parse(&["tenet-imports"]), Err(UsageError));
    }

    #[test]
    fn unknown_and_repeated_flags_are_usage_errors() {
        assert_eq!(
            parse(&["schemas", "--api", "a", "--root", "r"]),
            Err(UsageError)
        );
        assert_eq!(
            parse(&["schemas", "--api", "a", "--api", "b"]),
            Err(UsageError)
        );
        assert_eq!(
            parse(&[
                "tenet-imports",
                "--config",
                "c",
                "--clones",
                "d",
                "--clones",
                "e"
            ]),
            Err(UsageError)
        );
        assert_eq!(parse(&["schema", "--api", "a"]), Err(UsageError));
        assert_eq!(parse(&[]), Err(UsageError));
    }

    const XREF: [&str; 14] = [
        "--api",
        "https://api.example",
        "--upstream",
        "o/u",
        "--fork",
        "f/u",
        "--run-tag",
        "7-1",
        "--wait",
        "600",
        "--report",
        "r.json",
        "--summary",
        "s.md",
    ];

    fn xref(args: &[&str]) -> Result<Task, UsageError> {
        let mut all = vec!["xref-verify"];
        all.extend_from_slice(args);
        parse(&all)
    }

    fn xref_options() -> Task {
        Task::XrefVerify(xref_verify::Options {
            api: "https://api.example".into(),
            upstream: "o/u".into(),
            fork: "f/u".into(),
            run_tag: "7-1".into(),
            wait: 600,
            report: "r.json".into(),
            summary: "s.md".into(),
        })
    }

    #[test]
    fn xref_verify_takes_its_flags_in_any_order() {
        assert_eq!(xref(&XREF), Ok(xref_options()));
        let reversed: Vec<&str> = XREF
            .chunks(2)
            .rev()
            .flat_map(|pair| pair.iter().copied())
            .collect();
        assert_eq!(xref(&reversed), Ok(xref_options()));
    }

    #[test]
    fn xref_verify_needs_each_flag() {
        for pair in XREF.chunks(2) {
            let args: Vec<&str> = XREF
                .chunks(2)
                .filter(|other| *other != pair)
                .flat_map(|other| other.iter().copied())
                .collect();
            assert_eq!(xref(&args), Err(UsageError), "without {}", pair[0]);
        }
    }

    #[test]
    fn xref_verify_wait_is_a_number() {
        let mut args = XREF;
        args[9] = "ten";
        assert_eq!(xref(&args), Err(UsageError));
        args[9] = "-1";
        assert_eq!(xref(&args), Err(UsageError));
    }

    #[test]
    fn xref_verify_wait_is_bounded() {
        let mut args = XREF;
        let limit = xref_verify::MAX_WAIT.to_string();
        args[9] = &limit;
        assert!(matches!(
            xref(&args),
            Ok(Task::XrefVerify(xref_verify::Options { wait, .. })) if wait == xref_verify::MAX_WAIT
        ));
        let over = (xref_verify::MAX_WAIT + 1).to_string();
        args[9] = &over;
        assert_eq!(xref(&args), Err(UsageError));
    }

    #[test]
    fn xref_verify_refuses_a_repeated_flag() {
        let mut args = XREF.to_vec();
        args.extend_from_slice(&["--fork", "g/u"]);
        assert_eq!(xref(&args), Err(UsageError));
        let mut args = XREF.to_vec();
        args.extend_from_slice(&["--token", "t"]);
        assert_eq!(xref(&args), Err(UsageError));
    }

    #[test]
    fn ort_fetch_needs_the_cargo_config() {
        assert_eq!(
            parse(&["ort-fetch", "--cargo-config", ".cargo/config.toml"]),
            Ok(Task::OrtFetch {
                cargo_config: ".cargo/config.toml".into()
            })
        );
        assert_eq!(parse(&["ort-fetch"]), Err(UsageError));
        assert_eq!(parse(&["ort-fetch", "--cargo-config"]), Err(UsageError));
    }

    #[test]
    fn model_fetch_takes_its_flags_in_any_order() {
        let task = |record| {
            Ok(Task::ModelFetch {
                pins: "p.tsv".into(),
                dir: "build".into(),
                record,
            })
        };
        assert_eq!(
            parse(&["model-fetch", "--pins", "p.tsv", "--dir", "build"]),
            task(false)
        );
        assert_eq!(
            parse(&[
                "model-fetch",
                "--record",
                "--dir",
                "build",
                "--pins",
                "p.tsv"
            ]),
            task(true)
        );
        assert_eq!(parse(&["model-fetch", "--pins", "p.tsv"]), Err(UsageError));
        assert_eq!(parse(&["model-fetch", "--dir", "build"]), Err(UsageError));
    }

    #[test]
    fn pack_tooling_needs_the_version() {
        assert_eq!(
            parse(&["pack", "tooling", "--version", "0.1.0"]),
            Ok(Task::PackTooling {
                version: "0.1.0".into()
            })
        );
        assert_eq!(parse(&["pack", "tooling"]), Err(UsageError));
        assert_eq!(parse(&["pack", "tooling", "--version"]), Err(UsageError));
        assert_eq!(parse(&["pack"]), Err(UsageError));
    }

    #[test]
    fn pack_plugin_takes_no_flags() {
        assert_eq!(parse(&["pack", "plugin"]), Ok(Task::PackPlugin));
        assert_eq!(
            parse(&["pack", "plugin", "--version", "0.1.0"]),
            Err(UsageError)
        );
        assert_eq!(parse(&["pack", "plugin", "--check"]), Err(UsageError));
    }

    #[test]
    fn pack_tooling_check_takes_no_version() {
        assert_eq!(
            parse(&["pack", "tooling", "--check"]),
            Ok(Task::PackToolingCheck)
        );
        assert_eq!(
            parse(&["pack", "tooling", "--check", "--version", "0.1.0"]),
            Err(UsageError)
        );
        assert_eq!(
            parse(&["pack", "tooling", "--version", "0.1.0", "--check"]),
            Err(UsageError)
        );
        assert_eq!(
            parse(&["pack", "tooling", "--check", "--check"]),
            Err(UsageError)
        );
    }

    #[test]
    fn usage_names_the_regenerator() {
        assert!(USAGE.contains(schemas::FIX));
    }
}
