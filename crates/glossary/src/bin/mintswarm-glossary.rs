//! `mintswarm-glossary`: the glossary checks, which need nothing of the runner.
//!
//! - `check [ROOT]` reads the glossary of the repository at ROOT (the current directory by
//!   default): `.mintswarm/glossary.yaml`, or every `*.yaml` under `.mintswarm/glossary/`. It
//!   prints one problem per line on stdout and exits 0 when there are none or the repository
//!   has no glossary, 1 when it finds problems, and 2 on a usage error or a ROOT that isn't a
//!   directory.

use std::path::PathBuf;
use std::process::ExitCode;

const USAGE: &str = "usage: mintswarm-glossary check [ROOT]";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.as_slice() {
        [command] if command == "check" => check(PathBuf::from(".")),
        [command, root] if command == "check" => check(PathBuf::from(root)),
        _ => {
            eprintln!("{USAGE}");
            ExitCode::from(2)
        }
    }
}

fn check(root: PathBuf) -> ExitCode {
    if !root.is_dir() {
        eprintln!("mintswarm-glossary: {} is not a directory", root.display());
        return ExitCode::from(2);
    }
    let problems = mintswarm_glossary::problems(&root);
    for problem in &problems {
        println!("{problem}");
    }
    if problems.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
