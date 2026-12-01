//! `mintswarm-runner tool check <name>`: the live checks, each a tool run as a gate that
//! validates files given as arguments and reads nothing else. [`config`] is the first.
//!
//! The first operand names the check, and the check reads the rest. A missing or unknown name
//! is one `check: ` line on stderr, exit 2 and nothing on stdout. Each check keeps the gate exit
//! contract: findings on stdout and exit 1, none and exit 0, unusable input exit 2.
//!
//! [`file_flags`] reads a tool's file arguments, each a required `--name FILE` given once; the
//! checks and [`super::gate_paths`] share it.

pub mod config;

use std::ffi::OsString;
use std::io::Write;
use std::path::{Path, PathBuf};

use mintswarm_rules::exit::{Outcome, Unusable};

/// The usage line, appended to the refusal of a missing or unknown check.
pub const USAGE: &str = "usage: mintswarm-runner tool check config --config FILE --setup FILE";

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
}
