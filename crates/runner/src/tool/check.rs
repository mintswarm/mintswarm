//! `mintswarm-runner tool check <name>`: the live checks, each a tool run as a gate that
//! validates files given as arguments, or the commit of a checkout given as one, and reads nothing
//! else: [`config`] checks a repository config and a project setup file, [`experimental`] checks
//! that production code names no path into an experimental folder, [`otlp_boundary`] checks that the generated OTLP types stay
//! inside the paths the gate excepts, [`pipelines`] checks pipeline definitions and packs
//! against a config's tracker actions and settings, and [`sync`] checks that files which repeat
//! one another agree.
//!
//! The first operand names the check, and the check reads the rest. A missing or unknown name
//! is one `check: ` line on stderr, exit 2 and nothing on stdout. Each check keeps the gate exit
//! contract: findings on stdout and exit 1, none and exit 0, unusable input exit 2.
//!
//! [`file_flags`] reads a tool's file arguments, each a required `--name FILE` given once; the
//! checks and [`super::gate_paths`] share it. [`path_flags`] reads repeatable `--name PATH`
//! arguments.

pub mod config;
pub mod experimental;
pub mod otlp_boundary;
pub mod pipelines;
pub mod sync;

use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};

use mintswarm_rules::exit::{Outcome, Unusable};

/// The usage line, appended to the refusal of a missing or unknown check.
pub const USAGE: &str = "usage: mintswarm-runner tool check config --config FILE --setup FILE; \
                         mintswarm-runner tool check experimental --worktree DIR --config FILE \
                         [--markdown PATH...]; \
                         mintswarm-runner tool check otlp-boundary --manifests PATH... \
                         --sources PATH... [--except PATH...]; \
                         mintswarm-runner tool check pipelines --definitions DIR --packs DIR... \
                         --config FILE [--settings DIR]; \
                         mintswarm-runner tool check sync --stages FILE --stage-dir DIR \
                         --fragment-dir DIR --agents DIR --runner-sources DIR --cargo-toml FILE \
                         --toolchain FILE --dockerignore FILE";

/// Runs the check `argv` names first, on the rest of `argv`, in the working directory `cwd`.
/// Failures to write either stream are ignored.
pub fn run(
    argv: &[OsString],
    cwd: &Path,
    stdout: &mut impl Write,
    stderr: &mut impl Write,
) -> Outcome {
    match argv.first().and_then(|name| name.to_str()) {
        Some("config") => config::run(&argv[1..], cwd, stdout, stderr),
        Some("experimental") => experimental::run(&argv[1..], cwd, stdout, stderr),
        Some("otlp-boundary") => otlp_boundary::run(&argv[1..], cwd, stdout, stderr),
        Some("pipelines") => pipelines::run(&argv[1..], cwd, stdout, stderr),
        Some("sync") => sync::run(&argv[1..], cwd, stdout, stderr),
        Some(name) => refuse(stderr, format!("unknown check {name:?}; {USAGE}")),
        None if argv.is_empty() => refuse(stderr, format!("names no check; {USAGE}")),
        None => refuse(stderr, format!("unknown check; {USAGE}")),
    }
}

fn refuse(stderr: &mut impl Write, message: String) -> Outcome {
    let unusable = Unusable::new(message);
    let _ = writeln!(stderr, "check: {unusable}");
    Err(unusable)
}

/// The values of the flags `names` in `argv`, in `names`' order, joined to `cwd` when relative.
/// Each flag is required and given once as `--name FILE`; an unknown argument, a repeated or
/// missing flag, or a missing or empty value is refused with `usage`.
pub(crate) fn file_flags<const N: usize>(
    argv: &[OsString],
    names: [&str; N],
    cwd: &Path,
    usage: &str,
) -> Result<[PathBuf; N], Unusable> {
    let mut values: [Option<PathBuf>; N] = std::array::from_fn(|_| None);
    let mut i = 0;
    while i < argv.len() {
        let Some(index) = names.iter().position(|name| argv[i] == **name) else {
            let arg = argv[i].to_string_lossy();
            return Err(Unusable::new(format!("unknown argument {arg:?}; {usage}")));
        };
        let name = names[index];
        if values[index].is_some() {
            return Err(Unusable::new(format!("{name} given twice; {usage}")));
        }
        match argv.get(i + 1) {
            Some(value) if !value.is_empty() && !names.iter().any(|n| value == *n) => {
                values[index] = Some(cwd.join(value));
            }
            _ => return Err(Unusable::new(format!("{name} needs a value; {usage}"))),
        }
        i += 2;
    }
    let missing: Vec<&str> = names
        .iter()
        .zip(&values)
        .filter(|(_, value)| value.is_none())
        .map(|(name, _)| *name)
        .collect();
    if !missing.is_empty() {
        return Err(Unusable::new(format!(
            "missing {}; {usage}",
            missing.join(", ")
        )));
    }
    Ok(values.map(|value| value.expect("every flag is given")))
}

/// The values of the flags `required` and then `optional` in `argv`, one list per flag in that
/// order, each value as given. Each flag may repeat as `--name PATH`, and each of `required`
/// needs at least one value; an unknown argument, or a missing or empty value, is refused with
/// `usage`. A value that is itself one of the flags counts as missing.
pub(crate) fn path_flags(
    argv: &[OsString],
    required: &[&str],
    optional: &[&str],
    usage: &str,
) -> Result<Vec<Vec<PathBuf>>, Unusable> {
    let names: Vec<&str> = required.iter().chain(optional).copied().collect();
    let mut values: Vec<Vec<PathBuf>> = vec![Vec::new(); names.len()];
    let mut i = 0;
    while i < argv.len() {
        let Some(index) = names.iter().position(|name| argv[i] == **name) else {
            let arg = argv[i].to_string_lossy();
            return Err(Unusable::new(format!("unknown argument {arg:?}; {usage}")));
        };
        let name = names[index];
        match argv.get(i + 1) {
            Some(value) if !value.is_empty() && !names.iter().any(|n| value == *n) => {
                values[index].push(PathBuf::from(value));
            }
            _ => return Err(Unusable::new(format!("{name} needs a value; {usage}"))),
        }
        i += 2;
    }
    let missing: Vec<&str> = required
        .iter()
        .zip(&values)
        .filter(|(_, given)| given.is_empty())
        .map(|(name, _)| *name)
        .collect();
    if !missing.is_empty() {
        return Err(Unusable::new(format!(
            "missing {}; {usage}",
            missing.join(", ")
        )));
    }
    Ok(values)
}

/// The bytes of the file at `path`, or why it cannot be read.
pub(crate) fn read(path: &Path) -> Result<Vec<u8>, Unusable> {
    std::fs::read(path)
        .map_err(|error| Unusable::new(format!("cannot read {}: {error}", path.display())))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn os(args: &[&str]) -> Vec<OsString> {
        args.iter().map(OsString::from).collect()
    }

    #[test]
    fn file_flags_are_read_in_names_order() {
        let cwd = Path::new("/work");
        assert_eq!(
            file_flags(&os(&["--b", "y", "--a", "/x"]), ["--a", "--b"], cwd, "u")
                .expect("arguments"),
            [PathBuf::from("/x"), PathBuf::from("/work/y")]
        );
    }

    #[test]
    fn file_flags_refuse_what_is_not_one_value_per_flag() {
        let cwd = Path::new("/work");
        for argv in [
            &["--a"][..],
            &["--a", ""],
            &["--a", "--b", "y"],
            &["--a", "x", "--a", "y", "--b", "z"],
            &["--a", "x"],
            &["--c", "x"],
            &["x"],
        ] {
            assert!(
                file_flags(&os(argv), ["--a", "--b"], cwd, "u").is_err(),
                "{argv:?}"
            );
        }
    }

    #[test]
    fn path_flags_keep_repeated_values_in_order() {
        let paths = |values: &[&str]| values.iter().map(PathBuf::from).collect::<Vec<_>>();
        assert_eq!(
            path_flags(
                &os(&["--b", "y", "--a", "x", "--b", "/z", "--c", "w"]),
                &["--a", "--b"],
                &["--c"],
                "u"
            )
            .expect("arguments"),
            [paths(&["x"]), paths(&["y", "/z"]), paths(&["w"])]
        );
    }

    #[test]
    fn path_flags_give_an_absent_optional_flag_no_values() {
        assert_eq!(
            path_flags(&os(&["--a", "x"]), &["--a"], &["--c"], "u").expect("arguments"),
            [vec![PathBuf::from("x")], Vec::new()]
        );
    }

    #[test]
    fn path_flags_refuse_a_missing_flag_or_value_and_unknown_arguments() {
        for argv in [
            &[][..],
            &["--c", "w"],
            &["--a"],
            &["--a", ""],
            &["--a", "--c", "w"],
            &["--a", "x", "--c"],
            &["--a", "x", "--d", "y"],
            &["x"],
        ] {
            assert!(
                path_flags(&os(argv), &["--a"], &["--c"], "u").is_err(),
                "{argv:?}"
            );
        }
    }
}
