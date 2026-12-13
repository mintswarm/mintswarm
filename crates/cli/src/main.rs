//! `mintswarm`, the client people run to read the factory through the Control API.
//!
//! Each command makes one `mintswarm.control.v1.ObserveService` call over gRPC to the plane's
//! API listener, whose address comes from the CLI's own config (see [`config`]), and prints the
//! answer on stdout as ProtoJSON with default values written. A failure prints one line on
//! stderr and exits with its class's code (see [`error`]).

mod commands;
mod config;
mod error;

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand};

/// Read the mintswarm factory through the Control API
#[derive(Debug, Parser)]
#[command(name = "mintswarm", version, arg_required_else_help = true)]
struct Cli {
    /// The config file, instead of $XDG_CONFIG_HOME/mintswarm/cli.toml or
    /// $HOME/.config/mintswarm/cli.toml
    #[arg(long, global = true, value_name = "PATH")]
    config: Option<PathBuf>,
    /// The project, instead of the config's `project`
    #[arg(long, global = true, value_name = "NAME")]
    project: Option<String>,
    #[command(subcommand)]
    command: Command,
}

/// The resources.
#[derive(Debug, Subcommand)]
enum Command {
    /// The projects
    #[command(subcommand)]
    Projects(Projects),
    /// A project's items
    #[command(subcommand)]
    Items(Items),
    /// A project's pull requests
    #[command(subcommand)]
    Pulls(Pulls),
    /// The job queue's live jobs
    #[command(subcommand)]
    Jobs(Jobs),
    /// A project's stage runs
    #[command(subcommand)]
    Runs(Runs),
}

/// `projects` verbs.
#[derive(Debug, Subcommand)]
enum Projects {
    /// List the projects (ListProjects)
    List(Page),
}

/// `items` verbs.
#[derive(Debug, Subcommand)]
enum Items {
    /// List the project's items, newest first (ListItems)
    List {
        /// Only items in this lifecycle state; repeat for any of several
        #[arg(long = "state", value_name = "STATE")]
        states: Vec<String>,
        /// Only items waiting on someone (alone: true), or only those not waiting (=false)
        #[arg(long, value_name = "BOOL", num_args = 0..=1, require_equals = true, default_missing_value = "true")]
        waiting: Option<bool>,
        #[command(flatten)]
        page: Page,
    },
    /// Show one item, with its linked pull requests (GetItem)
    Get {
        /// The item's number
        number: u64,
    },
}

/// `pulls` verbs.
#[derive(Debug, Subcommand)]
enum Pulls {
    /// List the project's pull requests, newest first (ListPulls)
    List {
        /// Only pull requests linked to an item (alone: true), or only unlinked ones (=false)
        #[arg(long, value_name = "BOOL", num_args = 0..=1, require_equals = true, default_missing_value = "true")]
        linked: Option<bool>,
        #[command(flatten)]
        page: Page,
    },
    /// Show one pull request (GetPull)
    Get {
        /// The pull request's repository
        #[arg(value_name = "OWNER/REPO")]
        repository: String,
        /// The pull request's number
        number: u64,
    },
}

/// `jobs` verbs.
#[derive(Debug, Subcommand)]
enum Jobs {
    /// List the project's live jobs, newest first (ListJobs)
    List(Page),
    /// Show one live job, of any project or plane-wide (GetJob)
    Get {
        /// The job's id
        id: String,
    },
}

/// `runs` verbs.
#[derive(Debug, Subcommand)]
enum Runs {
    /// List the project's stage runs, newest first (ListStageRuns)
    List {
        /// Only the runs of this item
        #[arg(long, value_name = "N")]
        item: Option<u64>,
        #[command(flatten)]
        page: Page,
    },
}

/// The paging flags every list takes; one call returns one page.
#[derive(Debug, Args)]
struct Page {
    /// The page size: 50 when unset, at most 200
    #[arg(long, value_name = "N")]
    page_size: Option<i32>,
    /// The previous page's nextPageToken
    #[arg(long, value_name = "TOKEN")]
    page_token: Option<String>,
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    let result = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|error| error::Error::Internal(format!("cannot start the runtime: {error}")))
        .and_then(|runtime| runtime.block_on(commands::run(cli)));
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("mintswarm: {}: {error}", error.class());
            ExitCode::from(error.exit_code())
        }
    }
}
