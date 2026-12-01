//! `cargo xtask`: repository tasks. Every path a task reads or writes is a named argument,
//! resolved against the working directory.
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

use std::path::PathBuf;
use std::process::ExitCode;

mod attributes;
mod schemas;
mod tenet_imports;
mod vendored;

const USAGE: &str = "usage: cargo xtask schemas --api <dir>
       cargo xtask schemas --check --api <dir> --attributes <file> --vendor-script <file>
       cargo xtask tenet-imports --config <file> --clones <dir>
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
        _ => Err(UsageError),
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

    #[test]
    fn usage_names_the_regenerator() {
        assert!(USAGE.contains(schemas::FIX));
    }
}
