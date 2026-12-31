//! `mintswarm`, the client people run to sign in to the plane, read the factory and file
//! tickets through the Control API.
//!
//! Each command makes one `mintswarm.control.v1.ObserveService`,
//! `mintswarm.control.v1.IntakeService` or `mintswarm.facts.v1.FactsService` call over gRPC to
//! the plane's API listener, whose address comes from the CLI's own config (see [`config`]), and
//! prints the answer on stdout as ProtoJSON with default values written, except `facts report`,
//! which writes the answer's `text` as it is, with no newline added, not as ProtoJSON (see
//! [`facts`]). A failure prints one line on stderr and exits with
//! its class's code (see [`error`]). The `tickets` commands draft, check, search for and file
//! tickets (see [`tickets`]). `login` and `logout` sign in and out, and `link` and `unlink`
//! link GitHub and drop the link, through `mintswarm.auth.v1.AuthService` (see [`auth`]).
//! `session` shows the session and its admin window, `admin-window open` opens the window by
//! fresh sign-in or host confirmation, and `accepted-state` and `accept-owners` show a
//! repository's accepted states and accept a branch's pending owners after an explicit yes
//! (see [`admin`]). The item and pull request reads leave out the actions not offered (see
//! [`availability`]). The
//! session is kept in the keychain or a 0600 file (see [`store`]), and every call carries it,
//! checked before a command's first call (see [`commands`]).

mod admin;
mod auth;
mod availability;
mod commands;
mod config;
mod error;
mod facts;
mod loopback;
mod store;
mod tickets;

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Args, Parser, Subcommand};

/// Sign in to the mintswarm plane, read the factory and file tickets through the Control API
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
    /// Draft, check, search for and file tickets
    #[command(subcommand)]
    Tickets(Box<Tickets>),
    /// The facts the plane holds
    #[command(subcommand)]
    Facts(Facts),
    /// Sign in to the plane and store the session (ListProviders, BeginLogin, PollDeviceLogin,
    /// CompleteLogin); a login token is read from stdin, never from the command line
    Login {
        /// The login provider, needed when the plane offers several
        #[arg(long, value_name = "ID")]
        provider: Option<String>,
    },
    /// End the stored session and remove it (Logout)
    Logout,
    /// Link the signed-in identity to a GitHub account by device flow (BeginLink,
    /// PollDeviceLink)
    Link,
    /// Drop the GitHub link (Unlink)
    Unlink,
    /// Show the stored session, with whether its admin window is open and until when
    /// (GetSession)
    Session,
    /// The stored session's admin window
    #[command(subcommand)]
    AdminWindow(AdminWindow),
    /// Show a repository's accepted states: the ownership policy and, per branch, the accepted
    /// commit, the owners, the pending change and the branch's rules (GetAcceptedState)
    AcceptedState {
        /// The repository
        #[arg(value_name = "OWNER/REPO")]
        repository: String,
    },
    /// Show a branch's pending owners change, ask for yes on stdin, and accept the owners at
    /// the commit shown, opening the admin window when needed (GetAcceptedState, AcceptOwners)
    AcceptOwners {
        /// The repository
        #[arg(value_name = "OWNER/REPO")]
        repository: String,
        /// The branch whose pending change is accepted
        #[arg(long, value_name = "BRANCH", value_enum, default_value_t = Branch::Default)]
        branch: Branch,
    },
}

/// `admin-window` verbs.
#[derive(Debug, Subcommand)]
enum AdminWindow {
    /// Open the admin window: a fresh sign-in for a github or oidc session, by device flow or a
    /// browser sign-in, a GitHub fresh sign-in through the GitHub link for an admin-level GitHub
    /// action, else a host confirmation code to enter on the plane's host (GetSession,
    /// ListProviders, GetLink, BeginFreshSignIn with PollFreshSignIn or CompleteFreshSignIn, or
    /// BeginHostConfirm)
    Open {
        /// The action the window is for: a plane administration action, needed for a host
        /// confirmation, or an admin-level GitHub action, which needs a GitHub fresh sign-in; a
        /// fresh sign-in's window covers every purpose
        #[arg(long, value_name = "PURPOSE", value_enum)]
        purpose: Option<Purpose>,
    },
}

/// An admin window purpose, as `admin-window open --purpose` takes it: the five plane
/// administration values, then the five endpoint admin rows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
enum Purpose {
    AcceptOwners,
    RunnerRegistrationToken,
    LoginToken,
    RevokeAnySession,
    PlaneSettings,
    BranchProtection,
    Rulesets,
    RepositorySettings,
    IssueTypes,
    IssueFields,
}

/// A branch with an accepted state, as `accept-owners --branch` takes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
enum Branch {
    /// The repository's default branch
    Default,
    /// The settings location's branch, when it is another
    Settings,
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

/// `tickets` verbs.
#[derive(Debug, Subcommand)]
enum Tickets {
    /// Create a ticket draft, or with --draft and --etag replace a draft's whole content: a
    /// flag left out clears its field (DraftTicket)
    Draft {
        /// The draft to update, its full name projects/{project}/ticketDrafts/{draft}
        #[arg(long, value_name = "NAME", requires = "etag")]
        draft: Option<String>,
        /// The draft's current etag, for an update
        #[arg(long, value_name = "E", requires = "draft")]
        etag: Option<String>,
        #[command(flatten)]
        content: Content,
        #[command(flatten)]
        identity: Identity,
    },
    /// Check a draft and show its findings and state (ValidateTicket)
    Validate {
        /// The draft's full name, projects/{project}/ticketDrafts/{draft}
        name: String,
    },
    /// Search the project's tickets by title (SearchTickets)
    Search {
        /// The text to search the titles for
        query: Option<String>,
        /// Only tickets of this kind; repeat for any of several
        #[arg(long = "kind", value_name = "KIND", value_enum)]
        kinds: Vec<TicketKind>,
        /// Only tickets in this lifecycle state; repeat for any of several
        #[arg(long = "state", value_name = "STATE")]
        states: Vec<String>,
        /// Only open tickets (alone: true), or only closed ones (=false)
        #[arg(long, value_name = "BOOL", num_args = 0..=1, require_equals = true, default_missing_value = "true")]
        open: Option<bool>,
        /// Only tickets of this component; repeat for any of several
        #[arg(long = "component", value_name = "COMPONENT")]
        components: Vec<String>,
        #[command(flatten)]
        page: Page,
    },
    /// File a draft as a ticket and show it with its issue number (SubmitTicket)
    Submit {
        /// The draft's full name, projects/{project}/ticketDrafts/{draft}
        name: String,
        /// The draft's current etag
        #[arg(long, value_name = "E")]
        etag: String,
        #[command(flatten)]
        identity: Identity,
    },
}

/// `facts` verbs.
#[derive(Debug, Subcommand)]
enum Facts {
    /// Print the metrics report of a window of the facts table, as it is (GetReport)
    Report {
        /// The window, as `tool metrics report --window` takes it
        #[arg(long, value_name = "FROM..TO")]
        window: String,
        /// How the report groups the window's figures
        #[arg(long, value_name = "GROUPING", value_enum)]
        by: Grouping,
        /// How the report is written
        #[arg(long, value_name = "FORMAT", value_enum)]
        format: ReportFormat,
        /// The RFC 3339 time the report's ages count to: the plane's clock when unset
        #[arg(long, value_name = "TIME", value_parser = facts::parse_at)]
        at: Option<mintswarm_proto::prost_types::Timestamp>,
    },
}

/// A report's grouping, as `facts report --by` takes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
enum Grouping {
    Item,
    Stage,
    Week,
}

/// A report's format, as `facts report --format` takes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
enum ReportFormat {
    /// Markdown
    Md,
    /// JSON Lines
    Jsonl,
    /// CSV
    Csv,
}

/// A ticket's kind, as `tickets search --kind` takes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
enum TicketKind {
    Design,
    Plan,
    Implementation,
    Goal,
    Idea,
}

/// A draft's content; an update sends it whole, so a flag left out clears its field.
#[derive(Debug, Args)]
struct Content {
    /// The ticket's kind
    #[arg(long, value_name = "KIND")]
    kind: Option<String>,
    /// The ticket's title
    #[arg(long, value_name = "TEXT")]
    title: Option<String>,
    /// The problem the ticket solves
    #[arg(long, value_name = "TEXT")]
    problem: Option<String>,
    /// The suggested approach
    #[arg(long, value_name = "TEXT")]
    suggested_approach: Option<String>,
    /// What the ticket leaves out
    #[arg(long, value_name = "TEXT")]
    non_goals: Option<String>,
    /// An acceptance criterion; repeat for each
    #[arg(long = "criterion", value_name = "TEXT")]
    criteria: Vec<String>,
    /// A component the ticket touches; repeat for each
    #[arg(long = "component", value_name = "COMPONENT")]
    components: Vec<String>,
    /// The issue number of the ticket's parent
    #[arg(long, value_name = "N")]
    parent_issue: Option<u64>,
    /// The issue number of a ticket this one waits on; repeat for each
    #[arg(long = "blocked-by", value_name = "N")]
    blocked_by: Vec<u64>,
    /// A label for the ticket; repeat for each
    #[arg(long = "label", value_name = "LABEL")]
    labels: Vec<String>,
    /// Give the ticket the mintswarm label, so the factory takes it in
    #[arg(long)]
    mintswarm_label: bool,
}

/// The identity a write sends; a retry of a failed write passes the ids it printed, so the
/// plane replays or resumes it.
#[derive(Debug, Args)]
struct Identity {
    /// The session the write is sent under: a fresh UUIDv7 when unset
    #[arg(long, value_name = "UUID")]
    session: Option<uuid::Uuid>,
    /// The write's request id: a fresh UUIDv7 when unset
    #[arg(long, value_name = "UUID")]
    request_id: Option<uuid::Uuid>,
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
