//! `mintswarm-tenets`: tenet tools that need nothing of the runner.
//!
//! - `validate [ROOT]` checks the packs the repository at ROOT (the current directory by
//!   default) exports and imports. It prints one problem per line and exits 0 when everything
//!   holds, 1 when it finds problems, and 2 on a usage error or a ROOT that isn't a directory.
//! - `schema NAME` prints the YAML schema of one document: `manifest` (`.mintswarm/tenets.yaml`),
//!   `pack` (`pack.yaml`), `tenet` (a tenet's front matter) or `settings` (the `tenets` section
//!   of `.mintswarm/config.yaml`). It exits 2 on any other name.

use std::path::PathBuf;
use std::process::ExitCode;

use mintswarm_tenets::schemas;

const USAGE: &str = "usage: mintswarm-tenets validate [ROOT]\n       mintswarm-tenets schema manifest|pack|tenet|settings";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.as_slice() {
        [command] if command == "validate" => validate(PathBuf::from(".")),
        [command, root] if command == "validate" => validate(PathBuf::from(root)),
        [command, name] if command == "schema" => schema(name),
        _ => usage(),
    }
}

fn usage() -> ExitCode {
    eprintln!("{USAGE}");
    ExitCode::from(2)
}

fn validate(root: PathBuf) -> ExitCode {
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

fn schema(name: &str) -> ExitCode {
    match schemas::schema(name) {
        Some(text) => {
            print!("{text}");
            ExitCode::SUCCESS
        }
        None => usage(),
    }
}
