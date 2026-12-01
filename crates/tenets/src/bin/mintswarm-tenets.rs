//! `mintswarm-tenets`: tenet tools that need nothing of the runner.
//!
//! - `validate [ROOT]` checks the packs the repository at ROOT (the current directory by
//!   default) exports and imports. It prints one problem per line and exits 0 when everything
//!   holds, 1 when it finds problems, and 2 on a usage error or a ROOT that isn't a directory.
//! - `check --config C --manifest M --packs D [--packs D]...` applies the same rules to the
//!   config C and the export manifest M, reading the manifest's packs from the current
//!   directory, and also requires every pack M lists to lie under a D and every `pack.yaml`
//!   under a D to be a pack M lists. It reads nothing else. It prints one problem per line and
//!   exits 0 when everything holds, 1 when it finds problems, and 2 on a usage error, when C or
//!   M is not a file, or when a D is not a directory, is absolute or leaves the current
//!   directory.
//! - `schema NAME` prints the YAML schema of one document: `manifest` (`.mintswarm/tenets.yaml`),
//!   `pack` (`pack.yaml`), `tenet` (a tenet's front matter) or `settings` (the `tenets` section
//!   of `.mintswarm/config.yaml`) or `glossary` (a file of `.mintswarm/glossary`). It exits 2 on any
//!   other name.
//! - `render --kind KIND... [--component NAME]... [--path PATH]... [--root DIR] [--at REV]
//!   [--clone URL=DIR]... [--record]` builds the selection a stage renders for (one `--kind` per
//!   kind it produces or judges), the same one the
//!   runner builds from a job, and prints the index for it, or with `--record` how it was chosen.
//!   It reads the repository at DIR (the current directory), as checked out or at REV, and each
//!   external pack from the local clone of its URL at its pin. It exits 0 when it renders, 1
//!   with one problem per line on stderr, and 2 on a usage error.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Component, Path, PathBuf};
use std::process::ExitCode;

use mintswarm_domain::tenets::{Kind, Selection};
use mintswarm_tenets::render::{GitTree, Tree, WorkTree, render};
use mintswarm_tenets::schemas;

const USAGE: &str = "usage: mintswarm-tenets validate [ROOT]\n       mintswarm-tenets check --config C --manifest M --packs D [--packs D]...\n       mintswarm-tenets schema manifest|pack|tenet|settings|glossary\n       mintswarm-tenets render --kind KIND... [--component NAME]... [--path PATH]... [--root DIR] [--at REV] [--clone URL=DIR]... [--record]";

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.as_slice() {
        [command] if command == "validate" => validate(PathBuf::from(".")),
        [command, root] if command == "validate" => validate(PathBuf::from(root)),
        [command, rest @ ..] if command == "check" => check_command(rest),
        [command, name] if command == "schema" => schema(name),
        [command, rest @ ..] if command == "render" => render_command(rest),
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

/// `check`'s flags: `--config` and `--manifest` exactly once, `--packs` at least once.
fn check_args(args: &[String]) -> Option<(PathBuf, PathBuf, Vec<PathBuf>)> {
    let mut config = None;
    let mut manifest = None;
    let mut packs = Vec::new();
    let mut args = args.iter();
    while let Some(flag) = args.next() {
        let value = PathBuf::from(args.next()?);
        let slot = match flag.as_str() {
            "--config" => &mut config,
            "--manifest" => &mut manifest,
            "--packs" => {
                packs.push(value);
                continue;
            }
            _ => return None,
        };
        if slot.replace(value).is_some() {
            return None;
        }
    }
    if packs.is_empty() {
        return None;
    }
    Some((config?, manifest?, packs))
}

/// Whether a path is relative and stays inside the current directory.
fn inside(path: &Path) -> bool {
    path.components()
        .all(|c| matches!(c, Component::Normal(_) | Component::CurDir))
}

fn check_command(args: &[String]) -> ExitCode {
    let Some((config, manifest, packs)) = check_args(args) else {
        return usage();
    };
    for file in [&config, &manifest] {
        if !file.is_file() {
            eprintln!("mintswarm-tenets: {} is not a file", file.display());
            return ExitCode::from(2);
        }
    }
    for dir in &packs {
        if !inside(dir) {
            eprintln!(
                "mintswarm-tenets: {} is not inside the current directory",
                dir.display()
            );
            return ExitCode::from(2);
        }
        if !dir.is_dir() {
            eprintln!("mintswarm-tenets: {} is not a directory", dir.display());
            return ExitCode::from(2);
        }
    }
    let problems = mintswarm_tenets::check(&config, &manifest, &packs);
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

/// `render`'s flags.
#[derive(Default)]
struct RenderArgs {
    kinds: BTreeSet<Kind>,
    components: Vec<String>,
    paths: Vec<String>,
    root: Option<PathBuf>,
    at: Option<String>,
    clones: BTreeMap<String, PathBuf>,
    record: bool,
}

fn render_args(args: &[String]) -> Option<RenderArgs> {
    let mut out = RenderArgs::default();
    let mut args = args.iter();
    while let Some(flag) = args.next() {
        match flag.as_str() {
            "--record" => out.record = true,
            "--kind" => {
                let name = args.next()?;
                out.kinds
                    .insert(serde_json::from_value(name.as_str().into()).ok()?);
            }
            "--component" => out.components.push(args.next()?.clone()),
            "--path" => out.paths.push(args.next()?.clone()),
            "--root" => out.root = Some(PathBuf::from(args.next()?)),
            "--at" => out.at = Some(args.next()?.clone()),
            "--clone" => {
                let (url, dir) = args.next()?.split_once('=')?;
                out.clones.insert(url.to_owned(), PathBuf::from(dir));
            }
            _ => return None,
        }
    }
    if out.kinds.is_empty() {
        return None;
    }
    Some(out)
}

fn render_command(args: &[String]) -> ExitCode {
    let Some(args) = render_args(args) else {
        return usage();
    };
    let root = args.root.unwrap_or_else(|| PathBuf::from("."));
    if !root.is_dir() {
        eprintln!("mintswarm-tenets: {} is not a directory", root.display());
        return ExitCode::from(2);
    }
    let tree: Box<dyn Tree> = match &args.at {
        None => Box::new(WorkTree(root)),
        Some(revision) => match GitTree::at(&root, revision) {
            Ok(tree) => Box::new(tree),
            Err(error) => {
                eprintln!("mintswarm-tenets: {error}");
                return ExitCode::from(2);
            }
        },
    };
    let selection = Selection {
        kinds: args.kinds,
        components: args.components,
        paths: args.paths,
    };
    match render(tree.as_ref(), &selection, &args.clones) {
        Ok(rendered) if args.record => {
            print!("{}", rendered.record.yaml());
            ExitCode::SUCCESS
        }
        Ok(rendered) => {
            print!("{}", rendered.index);
            ExitCode::SUCCESS
        }
        Err(problems) => {
            for problem in &problems {
                eprintln!("{problem}");
            }
            ExitCode::FAILURE
        }
    }
}
