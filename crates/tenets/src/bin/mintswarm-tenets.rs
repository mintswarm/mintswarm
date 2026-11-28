//! `mintswarm-tenets`: tenet tools that need nothing of the runner.
//!
//! - `validate [ROOT]` checks the packs the repository at ROOT (the current directory by
//!   default) exports and imports. It prints one problem per line and exits 0 when everything
//!   holds, 1 when it finds problems, and 2 on a usage error or a ROOT that isn't a directory.

use std::path::PathBuf;
use std::process::ExitCode;

const USAGE: &str = "usage: mintswarm-tenets validate [ROOT]";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let root = match args.as_slice() {
        [command] if command == "validate" => PathBuf::from("."),
        [command, root] if command == "validate" => PathBuf::from(root),
        _ => {
            eprintln!("{USAGE}");
            return ExitCode::from(2);
        }
    };
    if !root.is_dir() {
        eprintln!("mintswarm-tenets: {} is not a directory", root.display());
        return ExitCode::from(2);
    }
    let problems = mintswarm_tenets::validate(&root);
    for problem in &problems {
        println!("{problem}");
    }
    if problems.is_empty() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}
