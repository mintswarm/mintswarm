//! The mintswarm control-plane server binary.

use std::io::Write;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use clap::builder::{NonEmptyStringValueParser, RangedU64ValueParser};
use clap::{ArgGroup, Args, Parser, Subcommand, ValueEnum};
use mintswarm_config::{PlaneConfig, load_plane_config};
use mintswarm_core::mint::{MintSource, Role};
use mintswarm_core::watch::{Retention, WatchError};
use mintswarm_core::{migrations, plane, plane_source};
use mintswarm_domain::auth::SecretRef;
use mintswarm_domain::process_log;
use mintswarm_domain::project::AppRole;
use mintswarm_domain::tracker::Login;
use mintswarm_github::{
    CheckRunState, Clock, GITHUB_API, GITHUB_WEB, KeyStore, KeyStoreEnv, RetryPolicy, Tools,
};
use mintswarm_rules::command::PackageKind;
use mintswarm_rules::render;
use mintswarm_rules::render::message::Messages;
use mintswarm_server::assign::{self, ReasonArg};
use mintswarm_server::check;
use mintswarm_server::check_run;
use mintswarm_server::cla;
use mintswarm_server::comment;
use mintswarm_server::confirm;
use mintswarm_server::facts_import;
use mintswarm_server::label;
use mintswarm_server::land;
use mintswarm_server::login_tokens;
use mintswarm_server::pr;
use mintswarm_server::project_fields;
use mintswarm_server::reclassify;
use mintswarm_server::records::RecordArgs;
use mintswarm_server::request_review;
use mintswarm_server::review;
use mintswarm_server::secret;
use mintswarm_server::serve::{self, ServeSettings};
use mintswarm_server::setup;
use mintswarm_server::setup_apps;
use mintswarm_server::setup_apps_webhook;
use mintswarm_server::setup_landing;
use mintswarm_server::setup_memories;
use mintswarm_server::setup_ownership;
use mintswarm_server::state_sync;
use mintswarm_server::token;
use mintswarm_server::tool::{close_issue, file_tickets, settle_threads, tag_release};
use mintswarm_server::webhooks::{
    self, DEFAULT_IN_FLIGHT, DEFAULT_QUEUED, DEFAULT_READ_TIMEOUT, DEFAULT_SECRET_ENV, DeliveryLog,
    Limits, PATH, Receiver, SecretSource, Stopped,
};
use mintswarm_server::workflow_runs;
use mintswarm_transcode::AllowedOrigin;
use tokio::signal::unix::{Signal, SignalKind, signal};
use tokio::sync::oneshot;

/// The mintswarm control plane
#[derive(Debug, Parser)]
#[command(
    name = "mintswarm-server",
    version = mintswarm_server::VERSION,
    arg_required_else_help = true
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

/// The subcommands.
#[derive(Debug, Subcommand)]
enum Command {
    /// Run the control-plane server
    Serve(ServeArgs),
    /// Apply the database migrations, or create a new one
    Migrate(MigrateArgs),
    /// Receive the GitHub App's webhooks and append each verified delivery to a log
    Webhooks(WebhooksArgs),
    /// Check the plane's live files given as arguments: findings on stdout and exit 1, none and
    /// exit 0, unusable input exit 2
    Check(CheckArgs),
    /// Mint an installation token for one repository, narrowed to the permissions given, and
    /// print it alone on stdout: exit 0 with the token, 2 when refused before GitHub is reached,
    /// 1 when reaching GitHub fails, GitHub refuses, or the token cannot be written to stdout.
    /// The record options give the project records: a token for a source tracker's repository
    /// asks only for issues and metadata read, and with neither option every request is refused
    Token(TokenArgs),
    /// Post a UTF-8 body from a file as one comment as the keeper, with the config
    /// MSW_KEEPER_CONFIG names (a missing config, one with no usable slug, and the bee's file,
    /// slug, app id or client id are refused), minting its token in process, and print the
    /// comment's URL: exit 0 with the URL, 2 for a bad argument, an unusable body file or a
    /// refusal before GitHub is reached, 1 for anything else. With --key, the keeper's comment
    /// carrying the key's marker is edited in place, or left when its body is equal; with
    /// --external, a body holding another `<!-- mintswarm:` line is refused with exit 2. The
    /// repository is first checked against the project records --config or --project-setup
    /// gives, exactly one of them: with neither, for a repository they do not name, and for a
    /// source tracker's, it exits 2 with nothing sent
    Comment(CommentArgs),
    /// Read, close or reopen a pull request as the keeper
    Pr(PrArgs),
    /// Add or remove a label as the keeper
    Label(LabelArgs),
    /// Set the keeper's check run of a name on a pull request's head, or on the commit of it
    /// --sha names, with the config MSW_KEEPER_CONFIG names, and print nothing: a run that
    /// already holds the name, commit, state, title and content, and whose annotation count
    /// covers the annotations, is left as it is. The title is --title, decoded, trimmed and put
    /// on one line, or a fixed title per state without it. Annotations go in batches of 50 that
    /// resume from the run's count. Exit 0 when done, 2 for a bad argument, a --sha that is not
    /// a full commit id, an unusable summary, text or annotations file, a blank title, a title,
    /// summary, text or annotation holding a `<!-- mintswarm:` line, a title, summary or text
    /// too long, an annotation with no valid span of lines, or a refusal before GitHub is
    /// reached, 1 for anything else, a commit that is not a commit of the pull request and a run
    /// whose annotation count matches no batch among them
    CheckRun(CheckRunArgs),
    /// Approve a pull request's workflow runs that wait for approval as the keeper
    WorkflowRuns(WorkflowRunsArgs),
    /// Post a review on a pull request as the keeper
    Review(ReviewArgs),
    /// Assign an issue to its owner for a wait of REASON as the keeper, with the config
    /// MSW_KEEPER_CONFIG names, and print each login assigned on its own line: the issue's
    /// author, or for a bot-filed issue the author of the nearest person-filed ancestor; an
    /// unowned issue, with neither, is assigned its root code owners from CODEOWNERS at --base.
    /// Exit 0 with the logins, 2 for a bad argument (a --base that is not a full commit id among
    /// them), a pr or merge reason (they assign the code owners #358 chooses, which does not
    /// exist yet), or a refusal before GitHub is reached, 1 for anything else, an issue with no
    /// owner, an unowned issue with no --base or no root code owners at it, and an assignee
    /// GitHub leaves unchanged among them. The repository is first checked against the project
    /// records --config or --project-setup gives, exactly one of them: with neither, for a
    /// repository they do not name, and for a source tracker's, it exits 2 with nothing sent
    Assign(AssignBaseArgs),
    /// Release an issue's assignments that the keeper's or a bee's bot login or App made, keeping
    /// those a person made, whatever REASON, as the keeper: exit 0 when done, 2 for a bad
    /// argument, records that refuse the repository as `assign`'s do, or a refusal before
    /// GitHub is reached, 1 for anything else
    Release(AssignArgs),
    /// Request review of a pull request from a covering set of its code owners as the keeper,
    /// with the config MSW_KEEPER_CONFIG names, and print each login requested on its own line.
    /// The code owners come from CODEOWNERS at --base; the pull request's author, bots and
    /// owners without write access are left out, each with a note on stderr, and everyone
    /// chosen is requested, whether or not they reviewed before. Exit 0 when done, 3 when the
    /// rest were requested and printed but an approval group's own code owners could not be
    /// asked, 2 for a bad argument or a refusal before GitHub is reached, 1 for anything else, a
    /// --base GitHub does not show, a pull request with no path or nobody to ask, and a login
    /// GitHub's answer does not name among them
    RequestReview(RequestReviewArgs),
    /// Work on a project's setup
    Project(ProjectArgs),
    /// Re-classify a split implementation issue as a plan, or check a parent's type, as the
    /// keeper, with the types from the kinds of the tracker mapping at --base
    Reclassify(ReclassifyArgs),
    /// Move the plane's CLA records between its database and the files `tool cla check` reads
    /// and prints
    Cla(ClaArgs),
    /// Work on the plane's facts table
    Facts(FactsArgs),
    /// Create, revoke, remove or list the static login tokens of the plane's token login
    /// providers
    LoginTokens(LoginTokensArgs),
    /// Confirm an administration action on the plane's host with the one-time code CODE that
    /// `BeginHostConfirm` gave: print the code's session's identity, provider, client kind, host,
    /// creation time and purpose, ask for `yes`, and only then use the code and open the
    /// session's admin window for that purpose alone, opened by `host_confirmation`, in one
    /// transaction. Exit 0 when confirmed, 2 for a bad argument, settings that do not load or a
    /// runtime that cannot start, 1 for an unknown, used or expired code, a purpose that is not a
    /// plane administration action, a session or identity that is gone, a declined prompt or a
    /// database failure
    Confirm(ConfirmArgs),
    /// Run one of the plane's jobs or built-ins for one subject, as the plane runs it
    Tool(ToolArgs),
    /// Apply the msw-state rule once to each issue given: plan each issue's pair on the plane's
    /// job queue, a reconcile job and the evaluate job it blocks, at the priority of triggered
    /// evaluations, and print `planned reconcile:<project>:<repository>#<n> <job id>`, then
    /// `planned evaluate:<project>:<n> <job id>`, per issue. A running `serve` that has loaded
    /// the project runs them, with the keeper's token. Exit 0 when planned, 2 for a bad
    /// argument, unusable settings, a repository no project names or a project that tracks no
    /// GitHub repository, 1 for a database failure
    StateSync(StateSyncArgs),
    /// Judge approvals once: plan each issue's pair on the plane's job queue, a reconcile job and
    /// the evaluate job it blocks, with the sweep's state-sync and approvals causes, and each
    /// --pr pull request's evaluate job alone, which the keeper runs, at the priority of
    /// triggered evaluations, printing `planned reconcile:<project>:<repository>#<n> <job id>`
    /// and `planned evaluate:<project>:<n> <job id>` per issue, then `planned
    /// evaluate:<project>:<n> <job id>` per pull request. A running `serve` that has loaded the
    /// project runs them. Exit 0 when planned, 2 for a bad argument, no number, unusable
    /// settings, a repository no project names or a project that tracks no GitHub repository, 1
    /// for a database failure. `approvals commands <context>` prints the Commands section of a
    /// package of that context instead
    Approvals(ApprovalsArgs),
    /// Work on the SecretStore's entries
    Secret(SecretArgs),
    /// Set up the installation's own GitHub Apps and its ownership policy
    Setup(HostSetupArgs),
}

/// The `setup` options.
#[derive(Debug, Args)]
struct HostSetupArgs {
    #[command(subcommand)]
    action: HostSetupAction,
}

/// The `setup` subcommands.
#[derive(Debug, Subcommand)]
enum HostSetupAction {
    /// Create the installation's sign-in, keeper and bee Apps through GitHub's manifest flow, in
    /// that order, each role whose apps entry is not set, with a report for each creation step:
    /// check each App's manifest against its role's spec, check that the SecretStore opens, apply
    /// the migrations and probe the store's writes, check that the settings can take each apps
    /// entry and whether a public App holds each name; then for each App serve a page that posts
    /// its manifest (also written to setup-apps-page.html beside the settings file), take the
    /// code from GitHub's redirect or pasted at the prompt, convert it once, store the App's
    /// private key and webhook secret, with the sign-in App's client secret, in the SecretStore,
    /// add apps.sign-in, apps.keeper or apps.bee with only their references to the settings file,
    /// and compare the App's permissions and events with the spec. Last, walk through turning on
    /// Device Flow on the sign-in App until a device-code request succeeds. With every apps entry
    /// already set it only runs that check. With --recover --client-id ID [--key PEM_PATH] it
    /// finishes the first of those Apps, in that order, whose apps entry is not set, which exists
    /// without stored credentials or settings: checks the key with GET /app, reuses the stored
    /// entries or, for the sign-in App, asks for a new client secret, and writes the rest as
    /// creation does, then creates the Apps still missing. Exit 0 when done, 2 for a refusal
    /// before anything is created or changed, 1 after. `setup apps webhook` sets or checks each
    /// App's own webhook instead
    Apps(SetupAppsArgs),
    /// Print one App creation step's report, the same lines setup apps prints, for a tool that
    /// is not Rust: STEP and STATE are ids (STATE is done, waiting or one of the step's outcomes),
    /// and the options are the report's facts, none of them secret. Reads no stdin. Exit 0 with
    /// the report on stdout, 2 for an unknown step or state, a state the step does not have, or
    /// a missing fact the outcome needs
    AppReport(SetupAppReportArgs),
    /// Print, one per line, the fields a manifest invalid or permissions differ report lists,
    /// from the checks setup apps runs, for a tool that is not Rust: manifest MANIFEST gives the
    /// fields a loopback manifest is refused for, and differences MANIFEST the permissions and
    /// events that differ from the manifest's, reading the App record's permissions and events
    /// as JSON on stdin. Exit 0 with the fields, none when it passes, 3 when the record lists them
    /// in another shape, 2 for a manifest or record that is not JSON of the expected shape
    AppFields(SetupAppFieldsArgs),
    /// Choose the installation's ownership policy: show the rules of the config repository's
    /// default branch, and of a separate settings branch, read from their rulesets as the keeper
    /// (classic branch protection is not read), or ask for them where they cannot be read; ask
    /// changes, and bypass_by_owner under reviewed; show the config owners at the accepted state,
    /// or at the default branch's head when there is none; and only on yes record that head as
    /// the first accepted state, origin onboarding, and write installation.ownership into the
    /// settings file, every other line kept. Restart serve to use the policy. Exit 0 when
    /// written, 2 for a refusal before the first prompt, 1 for a decline or a failure after it
    Ownership(SetupOwnershipArgs),
}

/// The `setup ownership` options.
#[derive(Debug, Args)]
struct SetupOwnershipArgs {
    /// The plane's settings file, which gains installation.ownership
    #[arg(long, default_value = DEFAULT_CONFIG)]
    config: PathBuf,
}

/// The `setup apps` options: the sign-in, keeper and bee Apps' creation, or the `webhook`
/// subcommand.
#[derive(Debug, Args)]
#[command(args_conflicts_with_subcommands = true, subcommand_negates_reqs = true)]
struct SetupAppsArgs {
    #[command(subcommand)]
    action: Option<SetupAppsAction>,
    /// The plane's settings file, which gains apps.sign-in, apps.keeper and apps.bee
    #[arg(long, default_value = DEFAULT_CONFIG)]
    config: PathBuf,
    /// The installation's base name, such as mintswarm-acme, which the sign-in, keeper and bee
    /// App names are built from
    #[arg(long, value_name = "NAME", required = true, value_parser = NonEmptyStringValueParser::new())]
    base_name: Option<String>,
    /// The organisation that owns the Apps; without it, the signed-in person does
    #[arg(long, value_name = "ORG")]
    owner: Option<String>,
    /// Where the page that posts the manifest listens
    #[arg(long, value_name = "ADDR", default_value = setup_apps::DEFAULT_PAGE_LISTEN)]
    page_listen: SocketAddr,
    /// Finish the first App, in the order sign-in, keeper, bee, whose apps entry is not set and
    /// which exists on GitHub without stored credentials or settings, then create the rest
    #[arg(long, requires = "client_id")]
    recover: bool,
    /// With --recover: the App's client id, from its settings page
    #[arg(long, value_name = "ID", requires = "recover", value_parser = NonEmptyStringValueParser::new())]
    client_id: Option<String>,
    /// With --recover: a private key downloaded from the App's settings page; without it, the
    /// stored one is used
    #[arg(long, value_name = "PEM_PATH", requires = "recover")]
    key: Option<PathBuf>,
}

/// The `setup app-report` arguments: the step, the state and the report's facts.
#[derive(Debug, Args)]
struct SetupAppReportArgs {
    /// The step's id, such as manifest, conversion or bot-user
    step: String,
    /// done, waiting, or one of the step's outcome ids, such as spent
    state: String,
    /// The App's name
    #[arg(long, value_name = "NAME")]
    name: String,
    /// The organisation that owns the App
    #[arg(long, value_name = "ORG")]
    owner: Option<String>,
    /// GitHub's web address
    #[arg(long, value_name = "URL", default_value = mintswarm_github::app_creation::DEFAULT_WEB)]
    web: String,
    /// The App's id
    #[arg(long, value_name = "ID")]
    id: Option<u64>,
    /// GitHub's HTTP status
    #[arg(long, value_name = "STATUS")]
    status: Option<u16>,
    /// An item the report lists, such as a refused or differing field; repeatable
    #[arg(long = "field", value_name = "FIELD")]
    fields: Vec<String>,
    /// The page file
    #[arg(long, value_name = "PATH")]
    page_file: Option<String>,
    /// The page's address
    #[arg(long, value_name = "URL")]
    page_url: Option<String>,
    /// The command that runs the step again
    #[arg(long, value_name = "COMMAND")]
    rerun: Option<String>,
    /// The command that recovers the App
    #[arg(long, value_name = "COMMAND")]
    recover: Option<String>,
    /// The command that deletes what a failed run put in the key store
    #[arg(long, value_name = "COMMAND")]
    cleanup: Option<String>,
    /// Our own words for the cause of a local failure
    #[arg(long, value_name = "TEXT")]
    detail: Option<String>,
    /// The App is kept without a key or secrets: only its key-less config is stored
    #[arg(long)]
    keyless: bool,
}

/// The `setup app-fields` arguments.
#[derive(Debug, Args)]
struct SetupAppFieldsArgs {
    /// manifest or differences
    kind: AppFieldsKind,
    /// The manifest file
    manifest: PathBuf,
}

/// Which fields `setup app-fields` prints.
#[derive(Clone, Copy, Debug, ValueEnum)]
enum AppFieldsKind {
    /// The fields the manifest is refused for
    Manifest,
    /// The permissions and events that differ from the manifest's
    Differences,
}

/// The `setup apps` subcommands.
#[derive(Debug, Subcommand)]
enum SetupAppsAction {
    /// Set each App's own webhook, with the App's JWT signed from the key its apps entry names in
    /// the SecretStore: PATCH /app/hook/config with installation.webhook_url of its role and the
    /// webhook secret its apps entry names, never recreating the App, then print the one manual
    /// step, ticking Active in the App's settings, since GitHub's API cannot. It acts on --role,
    /// or on every role with an apps entry. With --check it only reads GET /app/hook/config and
    /// reports whether the URL matches, writing nothing. It prints no URL or secret. Exit 0 when
    /// every App was set or matches, 2 for a refusal before GitHub, 1 for a GitHub failure or a
    /// mismatch
    Webhook(SetupAppsWebhookArgs),
}

/// The `setup apps webhook` options.
#[derive(Debug, Args)]
struct SetupAppsWebhookArgs {
    /// The plane's settings file, only read
    #[arg(long, default_value = DEFAULT_CONFIG)]
    config: PathBuf,
    /// The one App to act on; without it, every role with an apps entry
    #[arg(long, value_enum)]
    role: Option<WebhookRole>,
    /// Only read each App's hook and compare its URL with installation.webhook_url
    #[arg(long)]
    check: bool,
}

/// An App role, by its `apps` key.
#[derive(Clone, Copy, Debug, ValueEnum)]
enum WebhookRole {
    /// The bee's App.
    Bee,
    /// The keeper's App.
    Keeper,
    /// The sign-in App, the envoy.
    #[value(name = "sign-in")]
    SignIn,
}

impl From<WebhookRole> for AppRole {
    fn from(role: WebhookRole) -> Self {
        match role {
            WebhookRole::Bee => Self::Bee,
            WebhookRole::Keeper => Self::Keeper,
            WebhookRole::SignIn => Self::SignIn,
        }
    }
}

/// The `secret` options.
#[derive(Debug, Args)]
struct SecretArgs {
    #[command(subcommand)]
    action: SecretAction,
}

/// The `secret` subcommands.
#[derive(Debug, Subcommand)]
enum SecretAction {
    /// Write a file's bytes, unchanged, as a new version of entry NAME in the SecretStore, opened
    /// from the settings' secret_store as serve opens it, in a transaction of its own, and print
    /// `set <name> version <uuid>`, never the value: exit 0 when written, 2 for a bad argument,
    /// unusable settings, a file that cannot be read or is empty, or a secret_store.key that
    /// cannot be read or is not the base64 of 32 bytes, all before the database is reached, 1
    /// for a database failure
    Set(SecretSetArgs),
}

/// The `secret set` options.
#[derive(Debug, Args)]
struct SecretSetArgs {
    /// The entry's name, such as the name an `apps` entry's private_key gives
    #[arg(value_name = "NAME", value_parser = NonEmptyStringValueParser::new())]
    name: String,
    /// The file whose bytes are the value, written unchanged
    #[arg(long, value_name = "PATH")]
    from_file: PathBuf,
    /// The plane's settings file, of which the database and secret_store are used
    #[arg(long, default_value = DEFAULT_CONFIG)]
    config: PathBuf,
}

/// The `approvals` options: planning arguments, or the `commands` subcommand.
#[derive(Debug, Args)]
#[command(args_conflicts_with_subcommands = true, subcommand_negates_reqs = true)]
#[command(group(ArgGroup::new("numbers").required(true).multiple(true).args(["issues", "pr"])))]
struct ApprovalsArgs {
    #[command(subcommand)]
    action: Option<ApprovalsAction>,
    /// The plane's settings file, whose database and projects are used
    #[arg(long, default_value = DEFAULT_CONFIG)]
    config: PathBuf,
    /// The repository the issues and pull requests are in, OWNER/NAME
    #[arg(long, value_name = "OWNER/NAME", required = true)]
    repo: Option<String>,
    /// A pull request the keeper evaluates, by number; may be repeated
    #[arg(long, value_name = "N")]
    pr: Vec<u64>,
    /// The issues whose approvals are judged, by number
    #[arg(value_name = "ISSUE")]
    issues: Vec<u64>,
}

/// The `approvals` subcommands.
#[derive(Debug, Subcommand)]
enum ApprovalsAction {
    /// Print the Commands section of an approval package of CONTEXT, rendered by the template
    /// `commands.md`: the default built in, or the edited one under
    /// `pipelines/templates/messages/` of --definitions, read now. An edited template that is
    /// missing gives the default; one that cannot be read, does not parse, does not render or
    /// drops or moves a line code reads back gives the default with one
    /// `mintswarm-server approvals: ` line on stderr. Reads nothing else: exit 0, or 2 for any
    /// other context or a default that does not render
    Commands(ApprovalsCommandsArgs),
}

/// The `approvals commands` options.
#[derive(Debug, Args)]
struct ApprovalsCommandsArgs {
    /// The package's context
    #[arg(value_enum)]
    context: PackageContext,
    /// A project's definitions directory, whose edited message templates are used
    #[arg(long, value_name = "DIR")]
    definitions: Option<PathBuf>,
}

/// An approval package's context.
#[derive(Debug, Clone, Copy, ValueEnum)]
enum PackageContext {
    /// A plan
    Plan,
    /// A design
    Design,
    /// A decomposition
    Decomposition,
}

/// The `state-sync` options.
#[derive(Debug, Args)]
struct StateSyncArgs {
    /// The plane's settings file, whose database and projects are used
    #[arg(long, default_value = DEFAULT_CONFIG)]
    config: PathBuf,
    /// The repository the issues are in, OWNER/NAME
    #[arg(long, value_name = "OWNER/NAME")]
    repo: String,
    /// The issues to evaluate, by number
    #[arg(required = true, value_name = "ISSUE")]
    issues: Vec<u64>,
}

/// The `tool` options.
#[derive(Debug, Args)]
struct ToolArgs {
    #[command(subcommand)]
    action: ToolAction,
}

/// The `tool` subcommands, each named after the plane job or built-in it runs.
#[derive(Debug, Subcommand)]
enum ToolAction {
    /// Run the file_tickets built-in for parent N as the keeper, with the config MSW_KEEPER_CONFIG
    /// names: file the children of the decomposition the approval record at --record-url binds,
    /// each with its type and labels, as a sub-issue of N, with the blocked-by links it names,
    /// append one link_changed plane fact per link added to the facts table of the database the
    /// plane's settings at --config name, and print a `ticket` line per child and
    /// `outcome: done` or `outcome: partial`, with no `fact` line. It takes --config, never
    /// --project-setup. Exit 0 for done, 3 for partial (run it again), 4 for done with a fact not
    /// recorded (the filing stands), 5 for partial with a fact not recorded (run it again, and
    /// report the lost facts), 1 for a parent that is neither a plan nor a design issue or
    /// a failure reaching GitHub before any write, 2 for a bad argument, a missing --config,
    /// settings, setup, config, artefact, record or decomposition, or a refusal before GitHub is
    /// reached
    FileTickets(FileTicketsArgs),
    /// Land pull request PR as the keeper, with the config MSW_KEEPER_CONFIG names, through the
    /// keeper's land operation: at the head --sha the maintainer approved, on its approval steer,
    /// or with --glossary a glossary PR on the source it cites, or with --judged N in the
    /// maintainer's place, under the judged landing policy of the config at --base, when the
    /// landing decision record (artefact N of --issue) and the pull request pass every check;
    /// only then are the answered threads resolved and the keeper's approving review, minted
    /// with pull_requests write and metadata read for that call alone, and the approval steer
    /// posted, and printed as `approved:`, `approved_at:`, `approved_by:` and `steer:` lines.
    /// Answered bot review threads are resolved first, every fact is read again right before the
    /// squash merge, and with --dry-run nothing is written. Exit 0 when merged or when a dry run
    /// passed, 1 when refused, when the merge call is refused or for a failure reaching GitHub,
    /// 2 for a bad argument, setup, keeper or bee config, a --base whose .mintswarm/config.yaml
    /// does not read, whose tracker.actions.merge.apps does not name the keeper or, with
    /// --judged, that gives no judged landing policy, or a refusal before GitHub is reached
    Land(LandArgs),
    /// Close issue N as the keeper, with the config MSW_KEEPER_CONFIG names and no bee config,
    /// on the keeper's Q&A record at --record-url, a keeper steer comment of --repo: as completed
    /// with --delivered-by PR, a pull request merged into the work branch --setup gives for
    /// --repo, or as not planned with --superseded-by M, another issue of --repo. A keyed keeper
    /// note citing the record and the pull request or issue is posted first, and `closed: #N as
    /// completed` or `closed: #N as not_planned` and `comment: URL` are printed; an issue already
    /// closed is left alone and printed as `already closed: #N (REASON)`. Exit 0 when closed or
    /// already closed, 1 for a refusal (one `refused:` line) or a failure reaching GitHub, 2 for
    /// a bad argument, setup or keeper config, or a refusal before GitHub is reached
    CloseIssue(CloseIssueArgs),
    /// Resolve the settled review threads of pull request PR as the keeper, with the config
    /// MSW_KEEPER_CONFIG names, before its approval is asked: each open thread of the bee whose
    /// finding an address round answered fixed, or that a later review round without findings
    /// accepted, gets a reply naming that round and is resolved, as `tool land` does it. A thread
    /// anyone but our own Apps commented in later is left open, and PR must be open, on a head
    /// branch `mintswarm/N-…` of the repository. A `resolved:` line is printed per thread
    /// resolved, and an `open:` line on stderr per thread still open. Exit 0 when no thread is
    /// open, 3 when another thread is open, 1 for a refused PR (one `refused:` line), or a failure
    /// reaching GitHub or answered by it, 2 for a bad argument, keeper or bee config, or a refusal
    /// before GitHub is reached
    SettleThreads(SettleThreadsArgs),
    /// Tag release TAG (vX.Y.Z or vX.Y.Z-PRE) as the keeper, with the config MSW_KEEPER_CONFIG
    /// names, on the keeper's Q&A record at --record-url, a keeper steer comment of --repo that
    /// records the maintainer's request: the annotated tag, its message the tag's name, on
    /// --commit, a commit of the work branch --setup gives for --repo whose root Cargo.toml has
    /// the workspace version TAG names. A tag that exists is refused. Only once every check holds
    /// are the tag object and its ref created, which starts the release workflow, and a keyed
    /// keeper note citing the record, the tag object and the commit posted on --issue; `tagged:
    /// TAG on SHA`, `tag: OBJECT` and `comment: URL` are printed. Exit 0 when tagged, 1 for a
    /// refusal (one `refused:` line), a failure reaching GitHub or a note that failed after the
    /// tag was made, 2 for a bad argument, setup or keeper config, or a refusal before GitHub is
    /// reached
    TagRelease(TagReleaseArgs),
}

/// The `tool tag-release` options.
#[derive(Debug, Args)]
struct TagReleaseArgs {
    /// The tag to create, vX.Y.Z or vX.Y.Z-PRE
    #[arg(value_name = "TAG")]
    tag: String,
    /// The commit to tag, a full commit id of the work branch
    #[arg(long, value_name = "SHA")]
    commit: String,
    /// The issue the keyed result note is posted on, such as the release's version issue
    #[arg(long, value_name = "N", value_parser = RangedU64ValueParser::<u64>::new().range(1..))]
    issue: u64,
    /// The repository to tag
    #[arg(long, value_name = "OWNER/NAME")]
    repo: String,
    /// The project setup file the repository's work branch is read from
    #[arg(long, value_name = "FILE")]
    setup: PathBuf,
    /// The keeper's Q&A record of the maintainer's request,
    /// https://github.com/OWNER/NAME/issues/M#issuecomment-ID or …/pull/M#issuecomment-ID
    #[arg(long, value_name = "URL")]
    record_url: String,
    #[command(flatten)]
    records: RecordArgs,
}

/// The `tool close-issue` options.
#[derive(Debug, Args)]
#[command(group(ArgGroup::new("closing").required(true).args(["delivered_by", "superseded_by"])))]
struct CloseIssueArgs {
    /// The issue to close
    #[arg(value_name = "N", value_parser = RangedU64ValueParser::<u64>::new().range(1..))]
    issue: u64,
    /// The repository the issue is in
    #[arg(long, value_name = "OWNER/NAME")]
    repo: String,
    /// The project setup file the repository's work branch is read from
    #[arg(long, value_name = "FILE")]
    setup: PathBuf,
    /// The keeper's Q&A record that decided the close,
    /// https://github.com/OWNER/NAME/issues/M#issuecomment-ID or …/pull/M#issuecomment-ID
    #[arg(long, value_name = "URL")]
    record_url: String,
    /// Close as completed: the merged pull request that delivered the issue
    #[arg(long, value_name = "PR", value_parser = RangedU64ValueParser::<u64>::new().range(1..))]
    delivered_by: Option<u64>,
    /// Close as not planned: the issue that replaced it
    #[arg(long, value_name = "N", value_parser = RangedU64ValueParser::<u64>::new().range(1..))]
    superseded_by: Option<u64>,
    #[command(flatten)]
    records: RecordArgs,
}

/// The `tool settle-threads` options.
#[derive(Debug, Args)]
struct SettleThreadsArgs {
    /// The pull request number
    #[arg(value_name = "PR", value_parser = RangedU64ValueParser::<u64>::new().range(1..))]
    pr: u64,
    /// The repository the pull request is in
    #[arg(long, value_name = "OWNER/NAME")]
    repo: String,
    /// The issue the pull request is for
    #[arg(long, value_name = "N", value_parser = RangedU64ValueParser::<u64>::new().range(1..))]
    issue: u64,
    /// An address artefact of the issue, by number, whose fixed findings' threads are resolved
    #[arg(long = "address-artefact", value_name = "N")]
    address_artefact: Vec<u64>,
    /// A review artefact of the issue, by number; the latest passing one accepts open disputes
    #[arg(long = "review-artefact", value_name = "N")]
    review_artefact: Vec<u64>,
    #[command(flatten)]
    records: RecordArgs,
}

/// The `tool file-tickets` options.
#[derive(Debug, Args)]
struct FileTicketsArgs {
    /// The repository the parent is in
    #[arg(long, value_name = "OWNER/NAME")]
    repo: String,
    /// The project setup file the project record is read from
    #[arg(long, value_name = "FILE")]
    setup: PathBuf,
    /// The settings commit the project config is read at, a full commit id
    #[arg(long, value_name = "COMMIT")]
    base: String,
    /// The approval record's URL, https://github.com/OWNER/NAME/issues/N#issuecomment-ID
    #[arg(long, value_name = "URL")]
    record_url: String,
    /// The decomposition artefact's number on N; needed when the record binds only its digest,
    /// and checked against its binding list otherwise
    #[arg(long, value_name = "NUMBER", value_parser = RangedU64ValueParser::<u64>::new().range(1..))]
    artefact: Option<u64>,
    /// The parent issue number
    #[arg(value_name = "N", value_parser = RangedU64ValueParser::<u64>::new().range(1..))]
    issue: u64,
    #[command(flatten)]
    records: RecordArgs,
}

/// The `tool land` options.
#[derive(Debug, Args)]
#[command(group(ArgGroup::new("subject").required(true).args(["issue", "glossary"])))]
struct LandArgs {
    /// The pull request number
    #[arg(value_name = "PR", value_parser = RangedU64ValueParser::<u64>::new().range(1..))]
    pr: u64,
    /// The repository the pull request is in
    #[arg(long, value_name = "OWNER/NAME")]
    repo: String,
    /// The project setup file the repository's work branch is read from
    #[arg(long, value_name = "FILE")]
    setup: PathBuf,
    /// The revision of the working directory's repository whose .mintswarm/config.yaml gives
    /// tracker.actions.merge.apps and, with --judged, the judged landing policy, such as
    /// origin/WORK, WORK being the work branch
    #[arg(long, value_name = "REF", allow_hyphen_values = true)]
    base: String,
    /// The head commit the maintainer approved, 40 lowercase hex characters
    #[arg(long, value_name = "SHA")]
    sha: String,
    /// The issue the pull request is for
    #[arg(long, value_name = "N", value_parser = RangedU64ValueParser::<u64>::new().range(1..))]
    issue: Option<u64>,
    /// An address artefact of the issue, by number, whose fixed findings' threads are resolved
    #[arg(long = "address-artefact", value_name = "N", requires = "issue")]
    address_artefact: Vec<u64>,
    /// A review artefact of the issue, by number; the latest passing one accepts open disputes
    #[arg(long = "review-artefact", value_name = "N", requires = "issue")]
    review_artefact: Vec<u64>,
    /// Land a glossary PR on its cited source, with no approval steer
    #[arg(long)]
    glossary: bool,
    /// Approve and land in the maintainer's place under the judged landing policy of the config
    /// at --base, on the landing decision record published as artefact N of --issue
    #[arg(
        long,
        value_name = "N",
        requires = "issue",
        conflicts_with = "glossary",
        value_parser = RangedU64ValueParser::<u64>::new().range(1..)
    )]
    judged: Option<u64>,
    /// Check everything, write nothing
    #[arg(long)]
    dry_run: bool,
    /// Seconds between reads of a pull request whose mergeability GitHub has not worked out
    #[arg(long, value_name = "SECONDS", default_value_t = 3.0)]
    retry_delay: f64,
    #[command(flatten)]
    records: RecordArgs,
}

/// The `login-tokens` options.
#[derive(Debug, Args)]
struct LoginTokensArgs {
    #[command(subcommand)]
    action: LoginTokensAction,
}

/// The `login-tokens` subcommands.
#[derive(Debug, Subcommand)]
enum LoginTokensAction {
    /// Create a static login token for a token provider of the settings and print it alone on
    /// stdout, once; only its SHA-256 is stored. Exit 0 with the token, 2 for a bad argument,
    /// settings that do not load or a provider that is not a token provider, 1 for a database
    /// failure or a name already taken
    Create(LoginTokensCreateArgs),
    /// Revoke the static login token NAME, which ends its sessions at their next request: exit 0
    /// when done, 2 for a bad argument or settings that do not load, 1 for a database failure or
    /// an unknown name
    Revoke(LoginTokensNameArgs),
    /// Remove the static login token NAME, which ends its sessions at their next request: exit 0
    /// when done, 2 for a bad argument or settings that do not load, 1 for a database failure or
    /// an unknown name
    Remove(LoginTokensNameArgs),
    /// Print each static login token's name, provider, creation, expiry and state, tab
    /// separated, never a token or a hash: exit 0 with them, 2 for a bad argument or settings
    /// that do not load, 1 for a database failure
    List(LoginTokensListArgs),
}

/// The `login-tokens create` options.
#[derive(Debug, Args)]
struct LoginTokensCreateArgs {
    /// The token provider the token signs in through, by its id in the settings
    #[arg(long, value_name = "ID")]
    provider: String,
    /// The token's name, unique across the installation
    #[arg(long, value_name = "NAME")]
    name: String,
    /// How many whole days the token lasts, from 1 to 36500
    #[arg(
        long,
        value_name = "DAYS",
        default_value_t = login_tokens::DEFAULT_EXPIRES_IN_DAYS,
        value_parser = RangedU64ValueParser::<u32>::new()
            .range(1..=u64::from(login_tokens::MAX_EXPIRES_IN_DAYS)),
    )]
    expires_in: u32,
    /// The plane's settings file, whose database and providers are used
    #[arg(long, default_value = DEFAULT_CONFIG)]
    config: PathBuf,
}

/// The `login-tokens revoke` and `login-tokens remove` options.
#[derive(Debug, Args)]
struct LoginTokensNameArgs {
    /// The token's name
    #[arg(value_name = "NAME")]
    name: String,
    /// The plane's settings file, whose database is used
    #[arg(long, default_value = DEFAULT_CONFIG)]
    config: PathBuf,
}

/// The `login-tokens list` options.
#[derive(Debug, Args)]
struct LoginTokensListArgs {
    /// The plane's settings file, whose database is used
    #[arg(long, default_value = DEFAULT_CONFIG)]
    config: PathBuf,
}

/// The `confirm` options.
#[derive(Debug, Args)]
struct ConfirmArgs {
    /// The one-time code `BeginHostConfirm` gave
    #[arg(value_name = "CODE", value_parser = NonEmptyStringValueParser::new())]
    code: String,
    /// The plane's settings file, whose database is used
    #[arg(long, default_value = DEFAULT_CONFIG)]
    config: PathBuf,
}

/// The `facts` options.
#[derive(Debug, Args)]
struct FactsArgs {
    #[command(subcommand)]
    action: FactsAction,
}

/// The `facts` subcommands.
#[derive(Debug, Subcommand)]
enum FactsAction {
    /// Load the fact journal's day files into the facts table, oldest day first and each day in
    /// line order, storing each exact copy once; print one line per skipped line and then the
    /// count of records stored, already there and skipped: exit 0 when imported, skipped lines
    /// included, 2 for no journal directory or settings that do not load, 1 for a journal that cannot be read or a
    /// database failure
    Import(FactsImportArgs),
}

/// The `facts import` options.
#[derive(Debug, Args)]
struct FactsImportArgs {
    /// The fact journal's directory, holding its `<YYYY-MM-DD>.jsonl` day files; when left out,
    /// `MINTSWARM_JOURNAL` when set and not empty, else `mintswarm-data/journal` under `HOME`, as
    /// the runner resolves it
    #[arg(long, value_name = "DIR")]
    journal: Option<PathBuf>,
    /// The plane's settings file, of which the database is used
    #[arg(long, default_value = DEFAULT_CONFIG)]
    config: PathBuf,
}

/// The `cla` options.
#[derive(Debug, Args)]
struct ClaArgs {
    #[command(subcommand)]
    action: ClaAction,
}

/// The `cla` subcommands.
#[derive(Debug, Subcommand)]
enum ClaAction {
    /// Print the signatures of the repository's project, or the commits of pull request PR, as
    /// JSON in the shapes `tool cla check` reads through --signatures and --commits: exit 0 with
    /// them, 2 for a bad argument or settings that do not load, 1 for anything else
    Rows(ClaRowsArgs),
    /// Record the signatures and commits a `tool cla check` output lists for pull request PR,
    /// keeping rows already there, and print the pull request's signatures with no evidence URL
    /// yet: exit 0 with them, 2 for a bad argument, an unusable --from file or settings that do
    /// not load, 1 for anything else
    Record(ClaRecordArgs),
    /// Set the evidence comment's URL on each signature of a `cla record` output that has none
    /// yet: exit 0 when done, 2 for a bad argument, an unusable --from file or settings that do
    /// not load, 1 for anything else
    MarkEvidence(ClaMarkEvidenceArgs),
}

/// The options every `cla` subcommand takes.
#[derive(Debug, Args)]
struct ClaCommon {
    /// The repository on GitHub, whose project the rows are of
    #[arg(long, value_name = "OWNER/NAME")]
    repo: String,
    /// The plane's settings file, of which the database is used
    #[arg(long, default_value = DEFAULT_CONFIG)]
    config: PathBuf,
}

/// The `cla rows` options.
#[derive(Debug, Args)]
struct ClaRowsArgs {
    #[command(flatten)]
    common: ClaCommon,
    /// The pull request number
    #[arg(value_name = "PR", value_parser = RangedU64ValueParser::<u64>::new().range(1..))]
    pr: u64,
    /// The rows to print
    #[arg(value_name = "ROWS", value_enum)]
    rows: RowsArg,
}

/// The `cla record` options.
#[derive(Debug, Args)]
struct ClaRecordArgs {
    #[command(flatten)]
    common: ClaCommon,
    /// The pull request number
    #[arg(value_name = "PR", value_parser = RangedU64ValueParser::<u64>::new().range(1..))]
    pr: u64,
    /// The file holding what `tool cla check` printed
    #[arg(long, value_name = "PATH")]
    from: PathBuf,
}

/// The `cla mark-evidence` options.
#[derive(Debug, Args)]
struct ClaMarkEvidenceArgs {
    #[command(flatten)]
    common: ClaCommon,
    /// The file holding the signatures to mark, as `cla record` printed them
    #[arg(long, value_name = "PATH")]
    from: PathBuf,
    /// The evidence comment's URL
    #[arg(long, value_name = "URL")]
    url: String,
}

/// The rows `cla rows` prints.
#[derive(Clone, Copy, Debug, ValueEnum)]
enum RowsArg {
    Signatures,
    Commits,
}

impl From<RowsArg> for cla::Rows {
    fn from(rows: RowsArg) -> Self {
        match rows {
            RowsArg::Signatures => Self::Signatures,
            RowsArg::Commits => Self::Commits,
        }
    }
}

/// The `reclassify` options.
#[derive(Debug, Args)]
struct ReclassifyArgs {
    #[command(subcommand)]
    action: ReclassifyAction,
}

/// The `reclassify` subcommands.
#[derive(Debug, Subcommand)]
enum ReclassifyAction {
    /// Set an implementation issue's type to the plan type when its analysis proposes a split,
    /// and post one comment marked reclassified, as the keeper; print the kind, state, comment
    /// and package lines, or `kind: implementation` when no split is proposed. Exit 0 when done
    /// or nothing is left to do, 2 for a bad argument, analysis, setup or mapping, an issue of
    /// another type, or a refusal before GitHub is reached, 1 for anything else
    Split(SplitArgs),
    /// Check that a parent is of the plan or the design type: exit 0 with a line on stdout when
    /// it is, 1 with the refusal on stderr when it is not, 2 for a bad argument, setup or mapping
    /// or a refusal before GitHub is reached, 1 for any other failure
    CheckParent(ReclassifyCommon),
}

/// The options both `reclassify` subcommands take.
#[derive(Debug, Args)]
struct ReclassifyCommon {
    /// The repository the issue is in, whose tracker's mapping gives the types
    #[arg(long, value_name = "OWNER/NAME")]
    repo: String,
    /// The project setup file the project record is read from
    #[arg(long, value_name = "FILE")]
    setup: PathBuf,
    /// The settings commit the tracker mapping is read at, a full commit id
    #[arg(long, value_name = "COMMIT")]
    base: String,
    /// The issue number
    #[arg(value_name = "N", value_parser = RangedU64ValueParser::<u64>::new().range(1..))]
    issue: u64,
    #[command(flatten)]
    records: RecordArgs,
}

/// The `reclassify split` options.
#[derive(Debug, Args)]
struct SplitArgs {
    #[command(flatten)]
    common: ReclassifyCommon,
    /// The published analysis, whose frontmatter's split is read
    #[arg(long, value_name = "FILE")]
    analysis: PathBuf,
    /// The analysis artefact's number on the issue, the third field of its binding line; the
    /// comment's link is rendered from the repository, the issue and this number
    #[arg(long, value_name = "N", value_parser = RangedU64ValueParser::<u64>::new().range(1..))]
    analysis_artefact: u64,
}

impl From<ReclassifyCommon> for reclassify::Common {
    fn from(args: ReclassifyCommon) -> Self {
        Self {
            repo: args.repo,
            setup: args.setup,
            base: args.base,
            issue: args.issue,
            records: args.records,
        }
    }
}

/// The `project` options.
#[derive(Debug, Args)]
struct ProjectArgs {
    #[command(subcommand)]
    action: ProjectAction,
}

/// The `project` subcommands.
#[derive(Debug, Subcommand)]
enum ProjectAction {
    /// The steps of a project's setup
    Setup(SetupArgs),
    /// A tracker's issue fields and field roles, with the operator's own token
    Fields(FieldsArgs),
}

/// The `project fields` options.
#[derive(Debug, Args)]
struct FieldsArgs {
    #[command(subcommand)]
    action: FieldsAction,
}

/// The `project fields` subcommands. Each prints one line per result on stdout and one line per
/// refusal on stderr, and exits 0 when everything passed, warnings included, 1 for an
/// error-level finding, a refusal from GitHub or a write or record that failed, and 2 for a
/// usage error or a refusal before anything is written (settings that do not load, an unknown
/// project or tracker, an unreadable token file, or a field-mode mapping on a user account,
/// which waits on #2518).
#[derive(Debug, Subcommand)]
enum FieldsAction {
    /// Create the issue fields, and the options, that the tracker's mapping names in field mode
    /// and its field account lacks, keeping every option a field holds; print `present`,
    /// `created` or `refused <status>` per field and option. Opens no database and writes no
    /// file: exit 0 when done, 1 when anything was refused, 2 when refused before any write
    Setup(FieldsSetupArgs),
    /// List the options of each field role of the tracker, compare them with its mapping and
    /// record `ok` or the findings in the plane's database; then check the settings location's
    /// CODEOWNERS, the ruleset code-owner review on its ref, the roles each tracker serves (with
    /// the keeper's key from the SecretStore) and whether it sits on a fork's work branch. Exit 0
    /// when everything passed, warnings included, 1 for any finding or error, 2 when refused
    /// before any write
    Check(FieldsSetupArgs),
    /// Print each field role's state, full_checked_at and active findings, from the plane's
    /// database: exit 0, 1 when the rows cannot be read, 2 when refused
    Status(FieldsStatusArgs),
}

/// The `project fields setup` and `check` options.
#[derive(Debug, Args)]
struct FieldsSetupArgs {
    /// The project, by its id in the settings' `projects`
    #[arg(value_name = "PROJECT")]
    project: String,
    /// The tracker, by its key in the project's record
    #[arg(long, value_name = "KEY")]
    tracker: String,
    /// The file holding the operator's GitHub token, trimmed of surrounding white space
    #[arg(long, value_name = "FILE", required = true)]
    token_file: PathBuf,
    /// The plane's settings file
    #[arg(long, value_name = "FILE", default_value = DEFAULT_CONFIG)]
    config: PathBuf,
    /// GitHub's REST API; the settings' `github.api` when not given
    #[arg(long, value_name = "URL")]
    github_api: Option<String>,
}

/// The `project fields status` options.
#[derive(Debug, Args)]
struct FieldsStatusArgs {
    /// The project, by its id in the settings' `projects`
    #[arg(value_name = "PROJECT")]
    project: String,
    /// The tracker, by its key in the project's record; every tracker of the project when not
    /// given
    #[arg(long, value_name = "KEY")]
    tracker: Option<String>,
    /// The plane's settings file
    #[arg(long, value_name = "FILE", default_value = DEFAULT_CONFIG)]
    config: PathBuf,
}

/// The `project setup` options.
#[derive(Debug, Args)]
struct SetupArgs {
    #[command(subcommand)]
    action: SetupAction,
}

/// The `project setup` steps.
#[derive(Debug, Subcommand)]
enum SetupAction {
    /// Fill in the setup file's settings location when it names none, and write the default
    /// repository-settings/<repo-key>.yaml for each code repository that has none under DIR,
    /// after reading each code repository's fork status with the operator's token. For a fork:
    /// a finding and a refusal when no tracker has the tracking role, the settings on the fork's
    /// settings branch, and advice for settings or definitions on its work branch. Every request
    /// is a GET. Exit 0 when done, 2 when refused before anything is written, 1 when a write
    /// fails
    Settings(SetupSettingsArgs),
    /// Create the memory store branch named by the setup file's `memories` as the bee, when it is
    /// missing, and its two rulesets as the envoy's signed-in user, after the device flow's sign-in
    /// and the envoy's installation checks; print the sign-in line, then the branch, the bee's
    /// installation id and each ruleset. Exit 0 when done, 2 when refused before anything is
    /// written (a setup or config error, a mint refused before GitHub is reached, the device flow
    /// refused, a missing envoy installation, administration write or repository, or a differing
    /// ruleset), 1 for any other failure
    Memories(SetupMemoriesArgs),
    /// Require mintswarm/landing from the keeper App and each of the repository's `required_ci`
    /// checks from github-actions on its work branch, through the ruleset mintswarm-landing made
    /// as the envoy's signed-in user. First the bootstrap check, with a keeper read token: each
    /// check must have a run by its App completed within the last seven days on a pull request
    /// into the work branch. Print a bootstrap line per check, the sign-in line, then the
    /// ruleset. Needs the plane's skipped poster running. Exit 0 when done, 2 when refused before
    /// anything is written (a setup or config error, an unknown repository, a mint refused before
    /// GitHub is reached, a failed bootstrap check, the device flow refused, a missing envoy
    /// installation, administration write or repository, or a differing ruleset), 1 for any
    /// other failure
    Landing(SetupLandingArgs),
}

/// The `project setup landing` options.
#[derive(Debug, Args)]
struct SetupLandingArgs {
    /// The project setup file the repository's entry is read from
    #[arg(long, value_name = "FILE")]
    setup: PathBuf,
    /// The repository whose work branch gets the ruleset, as its setup entry names it
    #[arg(long, value_name = "OWNER/NAME")]
    repo: String,
    /// GitHub's REST API
    #[arg(long, value_name = "URL", default_value = GITHUB_API)]
    github_api: String,
    /// GitHub's web host, which serves the device flow
    #[arg(long, value_name = "URL", default_value = GITHUB_WEB)]
    github_web: String,
}

/// The `project setup memories` options.
#[derive(Debug, Args)]
struct SetupMemoriesArgs {
    /// The project setup file `memories` is read from
    #[arg(long, value_name = "FILE")]
    setup: PathBuf,
    /// GitHub's REST API
    #[arg(long, value_name = "URL", default_value = GITHUB_API)]
    github_api: String,
    /// GitHub's web host, which serves the device flow
    #[arg(long, value_name = "URL", default_value = GITHUB_WEB)]
    github_web: String,
}

/// The `project setup settings` options.
#[derive(Debug, Args)]
struct SetupSettingsArgs {
    /// The project setup file, rewritten only to add `locations.settings`
    #[arg(long, value_name = "FILE")]
    setup: PathBuf,
    /// A checkout of the settings location, or an empty directory when it does not exist yet;
    /// it must exist, and the location's path is joined under it
    #[arg(long, value_name = "DIR")]
    dir: PathBuf,
    /// The project chose its main branch for its definitions: the settings location is the
    /// definitions location, instead of the settings branch
    #[arg(long)]
    definitions_on_main: bool,
    /// The file holding the operator's own token, which reads each code repository
    #[arg(long, value_name = "FILE")]
    token_file: PathBuf,
    /// GitHub's REST API
    #[arg(long, value_name = "URL", default_value = GITHUB_API)]
    github_api: String,
}

/// The default path of the plane's settings, in the current directory.
const DEFAULT_CONFIG: &str = "mintswarm.yaml";

/// The `serve` options.
#[derive(Debug, Args)]
struct ServeArgs {
    /// The plane's settings file
    #[arg(long, default_value = DEFAULT_CONFIG)]
    config: PathBuf,
    /// The API listener's address, which answers the Control API and the watch over gRPC, and
    /// the Control API and the watch's Subscribe over HTTP JSON at their annotated routes
    #[arg(long, default_value = "127.0.0.1:8788")]
    api_listen: SocketAddr,
    /// An origin whose web pages may call the API listener, such as http://localhost:5173; may
    /// be repeated. Pages of the listener's own origin always may, and those of any other origin
    /// are refused
    #[arg(long = "api-origin", value_name = "ORIGIN")]
    api_origins: Vec<AllowedOrigin>,
    /// A login of the plane's own, whose events are classed SELF; may be repeated
    #[arg(long = "self-login", value_name = "LOGIN")]
    self_logins: Vec<String>,
    /// How old the watch log's events may grow before they are pruned, as <n>s, <n>m, <n>h or
    /// <n>d
    #[arg(long, default_value = "7d", value_parser = parse_age)]
    retention_age: Duration,
    /// The most events the watch log keeps
    #[arg(long, default_value_t = 10_000)]
    retention_events: u64,
    #[command(flatten)]
    receiver: ReceiverArgs,
    /// The file each verified delivery is also appended to, as one JSON line, as webhooks does
    #[arg(long)]
    log: Option<PathBuf>,
    /// Refuse the start, before any migration runs, when a pending migration's code-floor
    /// header does not resolve to a merge commit on the plane source repository
    #[arg(long)]
    strict_code_floors: bool,
}

/// Reads `<n>s`, `<n>m`, `<n>h` or `<n>d`.
fn parse_age(text: &str) -> Result<Duration, String> {
    let refused = || format!("`{text}` is not <n>s, <n>m, <n>h or <n>d");
    let unit = text.chars().next_back().ok_or_else(refused)?;
    let count = &text[..text.len() - unit.len_utf8()];
    let seconds = match unit {
        's' => 1,
        'm' => 60,
        'h' => 3600,
        'd' => 86_400,
        _ => return Err(refused()),
    };
    let count: u64 = count.parse().map_err(|_| refused())?;
    count
        .checked_mul(seconds)
        .map(Duration::from_secs)
        .ok_or_else(refused)
}

/// The `migrate` options.
#[derive(Debug, Args)]
struct MigrateArgs {
    /// The plane's settings file, of which bare `migrate` uses `database`, `github.api` and
    /// `source_repository`, and `migrate down` uses `database`
    #[arg(long, default_value = DEFAULT_CONFIG)]
    config: PathBuf,
    /// With bare `migrate`, refuse the run, before any migration runs, when a pending
    /// migration's code-floor header does not resolve to a merge commit on the plane source
    /// repository
    #[arg(long)]
    strict_code_floors: bool,
    #[command(subcommand)]
    action: Option<MigrateAction>,
}

/// The `migrate` subcommands.
#[derive(Debug, Subcommand)]
enum MigrateAction {
    /// Create an empty migration named for the current UTC second, or the next free one, and
    /// print its path
    New {
        /// The migration's name: letters, digits and underscores
        name: String,
        /// The migration tree to create it in
        #[arg(long, default_value = "crates/core/migrations")]
        tree: PathBuf,
    },
    /// Revert the applied migrations above a version, newest first; the version stays applied
    Down {
        /// The version to revert to, which must be applied: YYYYMMDDhhmmss
        #[arg(long)]
        to: String,
    },
    /// Check the migration tree on disk against the tree at the merge base of a revision and
    /// HEAD, and print the new up files in the order they would be applied
    Check {
        /// The revision whose merge base with HEAD is the base, such as origin/master
        #[arg(long)]
        base: String,
        /// The migration tree to check
        #[arg(long, default_value = "crates/core/migrations")]
        tree: PathBuf,
    },
}

/// The `webhooks` options.
#[derive(Debug, Args)]
struct WebhooksArgs {
    /// The address to listen on, such as 127.0.0.1:8787
    #[arg(long)]
    listen: SocketAddr,
    /// The file each verified delivery is appended to, as one JSON line
    #[arg(long)]
    log: PathBuf,
    #[command(flatten)]
    receiver: ReceiverArgs,
}

/// The `check` options: at least one file, each checked by its own rule.
#[derive(Debug, Args)]
#[command(group(ArgGroup::new("files").required(true).multiple(true)))]
#[command(group(
    ArgGroup::new("generated")
        .args(["stage_result_schema", "frontmatter_schemas", "data_schemas", "openapi"])
        .multiple(true)
))]
struct CheckArgs {
    /// A repository config, whose state names the state rule must settle
    #[arg(long, value_name = "FILE", group = "files")]
    config: Option<PathBuf>,
    /// The keeper App's manifest, whose events must be the ones the keeper subscribes to
    #[arg(long, value_name = "FILE", group = "files")]
    keeper_manifest: Option<PathBuf>,
    /// The authentication doc, which must describe the `mintswarm.auth.v1` contract
    #[arg(long, value_name = "FILE", group = "files")]
    authentication: Option<PathBuf>,
    /// The metrics doc, whose journal line must be the OTLP codec's own
    #[arg(long, value_name = "FILE", group = "files")]
    metrics: Option<PathBuf>,
    /// The stage-result schema, which must be the one the descriptors generate
    #[arg(long, value_name = "FILE", group = "files")]
    stage_result_schema: Option<PathBuf>,
    /// The frontmatter schema directory, whose `<kind>.schema.json` files must be the ones the
    /// descriptors generate, and no others
    #[arg(long, value_name = "DIR", group = "files")]
    frontmatter_schemas: Option<PathBuf>,
    /// The data-shape schema directory, whose `<data_kind>.schema.json` files must be the ones
    /// the descriptors generate, and no others
    #[arg(long, value_name = "DIR", group = "files")]
    data_schemas: Option<PathBuf>,
    /// The Control API's OpenAPI directory, whose `mintswarm.control.v1.openapi.json` must be the
    /// document the descriptors generate, and which holds no other `*.json`
    #[arg(long, value_name = "DIR", group = "files")]
    openapi: Option<PathBuf>,
    /// A project setup file, each of whose code repositories must have its repository settings
    /// document once --config is loaded through the transitional split with the keeper pair from
    /// the --keeper-manifest name
    #[arg(
        long,
        value_name = "FILE",
        group = "files",
        requires_all = ["config", "keeper_manifest"]
    )]
    project_setup: Option<PathBuf>,
    /// Write the stage-result schema to its file, the frontmatter and data-shape schemas into
    /// their directories and the OpenAPI document into its directory, creating directories and
    /// removing stray `*.schema.json` and, in the OpenAPI directory, stray `*.json`, instead of
    /// checking them; checks nothing else
    #[arg(
        long,
        requires = "generated",
        conflicts_with_all = [
            "config",
            "keeper_manifest",
            "authentication",
            "metrics",
            "project_setup"
        ]
    )]
    write: bool,
}

/// The `token` options.
#[derive(Debug, Args)]
struct TokenArgs {
    /// The App to mint as: the bee (MSW_APP_CONFIG) or the keeper (MSW_KEEPER_CONFIG), which is
    /// refused the bee's config
    #[arg(long, value_enum)]
    role: RoleArg,
    /// The one repository the token is for
    #[arg(long, value_name = "OWNER/NAME")]
    repo: String,
    /// The permissions, as a JSON object of names to "read" or "write", such as
    /// '{"contents":"write","issues":"read"}'
    #[arg(long, value_name = "JSON")]
    permissions: String,
    #[command(flatten)]
    records: RecordArgs,
}

/// The `comment` options.
#[derive(Debug, Args)]
struct CommentArgs {
    /// The repository the issue or pull request is in
    #[arg(long, value_name = "OWNER/NAME")]
    repo: String,
    /// The issue or pull request number
    #[arg(long, value_name = "N", value_parser = RangedU64ValueParser::<u64>::new().range(1..))]
    issue: u64,
    /// The file holding the comment's body, UTF-8 and not blank
    #[arg(long, value_name = "PATH")]
    body_file: PathBuf,
    /// The marker line that opens the body, unless its first line already is it
    #[arg(long, value_enum)]
    marker: Option<MarkerArg>,
    /// Open the body with `<!-- mintswarm: KEY -->` and edit the keeper's comment carrying it in
    /// place, writing nothing when its body is equal, or post one when there is none
    #[arg(long, value_name = "KEY")]
    key: Option<String>,
    /// A keeper post on an external pull request: refuse a body holding a `<!-- mintswarm:`
    /// line other than the key's marker
    #[arg(long)]
    external: bool,
    #[command(flatten)]
    records: RecordArgs,
}

/// The `pr` options.
#[derive(Debug, Args)]
struct PrArgs {
    #[command(subcommand)]
    action: PrAction,
}

/// The `pr` subcommands.
#[derive(Debug, Subcommand)]
enum PrAction {
    /// Read a pull request's PR snapshot as the keeper, with the config MSW_KEEPER_CONFIG names,
    /// and print it as one JSON document: exit 0 with the snapshot, 2 for a bad argument or a
    /// refusal before GitHub is reached, 1 for anything else
    Snapshot(PrSnapshotArgs),
    /// Close a pull request as the keeper, with the config MSW_KEEPER_CONFIG names, and print
    /// nothing; one already closed stays closed. Exit 0 when done, 2 for a bad argument or a
    /// refusal before GitHub is reached, 1 for anything else
    Close(PrSnapshotArgs),
    /// Reopen a pull request as the keeper, with the config MSW_KEEPER_CONFIG names, and print
    /// nothing. Exit 0 when done, 3 when GitHub refuses the reopen, 2 for a bad argument or a
    /// refusal before GitHub is reached, 1 for anything else
    Reopen(PrSnapshotArgs),
}

/// The `workflow-runs` options.
#[derive(Debug, Args)]
struct WorkflowRunsArgs {
    #[command(subcommand)]
    action: WorkflowRunsAction,
}

/// The `workflow-runs` subcommands.
#[derive(Debug, Subcommand)]
enum WorkflowRunsAction {
    /// Approve the workflow runs that wait for approval on --head as the keeper, with the config
    /// MSW_KEEPER_CONFIG names, and print them as one workflow_runs JSON document, with an empty
    /// approved list when none waits. Exit 0 when done, 2 for a bad argument or a refusal before
    /// GitHub is reached, 1 for anything else
    Approve(WorkflowRunsApproveArgs),
}

/// The `workflow-runs approve` options.
#[derive(Debug, Args)]
struct WorkflowRunsApproveArgs {
    /// The repository the pull request is in
    #[arg(long, value_name = "OWNER/NAME")]
    repo: String,
    /// The pull request number
    #[arg(value_name = "PR", value_parser = RangedU64ValueParser::<u64>::new().range(1..))]
    pr: u64,
    /// The head whose waiting runs are approved, a full commit id
    #[arg(long, value_name = "COMMIT")]
    head: String,
    #[command(flatten)]
    records: RecordArgs,
}

/// The `review` options.
#[derive(Debug, Args)]
struct ReviewArgs {
    #[command(subcommand)]
    action: ReviewAction,
}

/// The `review` subcommands.
#[derive(Debug, Subcommand)]
enum ReviewAction {
    /// Post one review pinned to --head as the keeper, with the config MSW_KEEPER_CONFIG names:
    /// the report as its body, a line comment per line text whose finding's position is in the
    /// diff, REQUEST_CHANGES when a finding is at or above pipeline.clear (read at --base through
    /// --setup) and COMMENT otherwise, never APPROVE; before a COMMENT review the keeper's own
    /// earlier REQUEST_CHANGES reviews are dismissed. Print the event and the review's URL. Exit
    /// 0 when posted, 2 for a bad argument, an unusable file, setup or project config, a text
    /// holding a `<!-- mintswarm:` line, a line text for no finding, or a refusal before GitHub
    /// is reached, 1 for anything else
    Post(ReviewPostArgs),
}

/// The `review post` options.
#[derive(Debug, Args)]
struct ReviewPostArgs {
    /// The repository the pull request is in
    #[arg(long, value_name = "OWNER/NAME")]
    repo: String,
    /// The pull request number
    #[arg(value_name = "PR", value_parser = RangedU64ValueParser::<u64>::new().range(1..))]
    pr: u64,
    /// The judged head the review is pinned to, a full commit id
    #[arg(long, value_name = "COMMIT")]
    head: String,
    /// The base commit pipeline.clear is read at, a full commit id
    #[arg(long, value_name = "COMMIT")]
    base: String,
    /// The project setup file the project record is read from
    #[arg(long, value_name = "FILE")]
    setup: PathBuf,
    /// The review document whose frontmatter holds the findings
    #[arg(long, value_name = "FILE")]
    review: PathBuf,
    /// The report text, UTF-8
    #[arg(long, value_name = "FILE")]
    body_file: PathBuf,
    /// The line texts, a texts JSON document whose indexes name findings
    #[arg(long, value_name = "FILE")]
    lines: Option<PathBuf>,
    #[command(flatten)]
    records: RecordArgs,
}

/// The `pr snapshot` options.
#[derive(Debug, Args)]
struct PrSnapshotArgs {
    /// The repository the pull request is in
    #[arg(long, value_name = "OWNER/NAME")]
    repo: String,
    /// The pull request number
    #[arg(value_name = "PR", value_parser = RangedU64ValueParser::<u64>::new().range(1..))]
    pr: u64,
    #[command(flatten)]
    records: RecordArgs,
}

/// The `label` options.
#[derive(Debug, Args)]
struct LabelArgs {
    #[command(subcommand)]
    action: LabelAction,
}

/// The `label` subcommands.
#[derive(Debug, Subcommand)]
enum LabelAction {
    /// Add a label to an issue or a pull request as the keeper, with the config
    /// MSW_KEEPER_CONFIG names, and print nothing: a label the keeper added last is left, and
    /// one another sender added last is removed and added again. Exit 0 when done, 2 for a bad
    /// argument or a refusal before GitHub is reached, 1 for anything else
    Add(LabelItemArgs),
    /// Remove a label from an issue or a pull request as the keeper, with the config
    /// MSW_KEEPER_CONFIG names, and print nothing: an absent label writes nothing. Exit 0 when
    /// done, 2 for a bad argument or a refusal before GitHub is reached, 1 for anything else
    Remove(LabelItemArgs),
}

/// The `label add` and `label remove` options.
#[derive(Debug, Args)]
struct LabelItemArgs {
    /// The repository the issue or pull request is in
    #[arg(long, value_name = "OWNER/NAME")]
    repo: String,
    /// The issue or pull request number
    #[arg(value_name = "N", value_parser = RangedU64ValueParser::<u64>::new().range(1..))]
    item: u64,
    /// The label's name
    #[arg(value_name = "LABEL")]
    label: String,
    #[command(flatten)]
    records: RecordArgs,
}

/// The `check-run` options.
#[derive(Debug, Args)]
struct CheckRunArgs {
    /// The repository the pull request is in
    #[arg(long, value_name = "OWNER/NAME")]
    repo: String,
    /// The pull request number
    #[arg(value_name = "PR", value_parser = RangedU64ValueParser::<u64>::new().range(1..))]
    pr: u64,
    /// The check run's name
    #[arg(long, value_name = "NAME")]
    name: String,
    /// The state to set the run to
    #[arg(long, value_enum)]
    state: StateArg,
    /// A full commit id of the pull request: its head, or a commit the head descends from that
    /// its base does not contain; the head when left out
    #[arg(long, value_name = "SHA")]
    sha: Option<String>,
    /// The run's title, decoded, trimmed and put on one line; the state's title when left out
    #[arg(long, value_name = "TEXT")]
    title: Option<String>,
    /// The file holding the run's summary, UTF-8
    #[arg(long, value_name = "PATH")]
    summary_file: PathBuf,
    /// The file holding the run's text, UTF-8
    #[arg(long, value_name = "PATH")]
    text_file: Option<PathBuf>,
    /// The run's external id
    #[arg(long, value_name = "ID")]
    external_id: Option<String>,
    /// The run's details URL
    #[arg(long, value_name = "URL")]
    details_url: Option<String>,
    /// The file holding the run's annotations: a JSON list of objects with `path`, `start_line`,
    /// `end_line`, `level` (`notice`, `warning` or `failure`), an optional `title` and `message`
    #[arg(long, value_name = "PATH")]
    annotations_file: Option<PathBuf>,
    #[command(flatten)]
    records: RecordArgs,
}

/// The states `check-run` can set, in snake case.
#[derive(Clone, Copy, Debug, ValueEnum)]
#[value(rename_all = "snake_case")]
enum StateArg {
    InProgress,
    Success,
    Failure,
    ActionRequired,
    Neutral,
    Skipped,
}

impl From<StateArg> for CheckRunState {
    fn from(state: StateArg) -> Self {
        match state {
            StateArg::InProgress => Self::InProgress,
            StateArg::Success => Self::Success,
            StateArg::Failure => Self::Failure,
            StateArg::ActionRequired => Self::ActionRequired,
            StateArg::Neutral => Self::Neutral,
            StateArg::Skipped => Self::Skipped,
        }
    }
}

/// The `assign` and `release` options.
#[derive(Debug, Args)]
struct AssignArgs {
    /// The repository the issue is in
    #[arg(long, value_name = "OWNER/NAME")]
    repo: String,
    /// The issue number
    #[arg(value_name = "N", value_parser = RangedU64ValueParser::<u64>::new().range(1..))]
    issue: u64,
    /// Why the issue is assigned or released
    #[arg(value_name = "REASON", value_enum)]
    reason: ReasonArg,
    #[command(flatten)]
    records: RecordArgs,
}

/// The `assign` options: those `release` takes, and the base.
#[derive(Debug, Args)]
struct AssignBaseArgs {
    #[command(flatten)]
    issue: AssignArgs,
    /// The commit an unowned issue's root code owners are read at, a full commit id
    #[arg(long, value_name = "COMMIT")]
    base: Option<String>,
}

/// The `request-review` options.
#[derive(Debug, Args)]
struct RequestReviewArgs {
    /// The repository the pull request is in
    #[arg(long, value_name = "OWNER/NAME")]
    repo: String,
    /// The pull request number
    #[arg(value_name = "PR", value_parser = RangedU64ValueParser::<u64>::new().range(1..))]
    pr: u64,
    /// The commit CODEOWNERS is read at, a full commit id
    #[arg(long, value_name = "COMMIT")]
    base: String,
    #[command(flatten)]
    records: RecordArgs,
}

/// The markers `comment` can open a body with.
#[derive(Clone, Copy, Debug, ValueEnum)]
enum MarkerArg {
    Steer,
}

impl From<MarkerArg> for comment::Marker {
    fn from(marker: MarkerArg) -> Self {
        match marker {
            MarkerArg::Steer => Self::Steer,
        }
    }
}

/// The Apps a token can be minted as.
#[derive(Clone, Copy, Debug, ValueEnum)]
enum RoleArg {
    Bee,
    Keeper,
}

impl From<RoleArg> for Role {
    fn from(role: RoleArg) -> Self {
        match role {
            RoleArg::Bee => Self::Bee,
            RoleArg::Keeper => Self::Keeper,
        }
    }
}

/// The receiver's secret and bounds, shared by `serve` and `webhooks`.
#[derive(Debug, Args)]
struct ReceiverArgs {
    /// The variable holding the webhook secret; cannot be given with --key-store
    #[arg(long, default_value = DEFAULT_SECRET_ENV, conflicts_with = "key_store")]
    secret_env: String,
    /// Read the webhook secret from this key store instead of the variable
    #[arg(long, value_enum, requires_all = ["key_service", "key_account"])]
    key_store: Option<StoreArg>,
    /// The key store's service name for the secret
    #[arg(long, requires = "key_store")]
    key_service: Option<String>,
    /// The key store's account name for the secret
    #[arg(long, requires = "key_store")]
    key_account: Option<String>,
    /// The most requests read at once, each holding up to 25 MiB until its signature is
    /// checked; one more gets 429
    #[arg(long, default_value_t = DEFAULT_IN_FLIGHT, value_parser = RangedU64ValueParser::<usize>::new().range(1..))]
    max_in_flight: usize,
    /// The most verified deliveries waiting to be written; one more gets 429
    #[arg(long, default_value_t = DEFAULT_QUEUED, value_parser = RangedU64ValueParser::<usize>::new().range(1..))]
    max_queued: usize,
    /// The most seconds a request may take to arrive whole and be answered, which is GitHub's own
    /// delivery timeout by default; a slower one gets 408 and gives back its place. On a stop,
    /// `webhooks` waits up to twice this for the requests in progress; `serve` waits up to twice
    /// this for them, and up to twice this again plus 2 seconds to drain the queue and stop the
    /// API listener
    #[arg(long, value_name = "SECONDS", default_value_t = DEFAULT_READ_TIMEOUT.as_secs(), value_parser = RangedU64ValueParser::<u64>::new().range(1..))]
    read_timeout: u64,
}

/// The key stores `key-store.sh` writes to.
#[derive(Clone, Copy, Debug, ValueEnum)]
enum StoreArg {
    Keychain,
    SecretService,
    Pass,
    SystemdCreds,
    File,
}

impl From<StoreArg> for KeyStore {
    fn from(store: StoreArg) -> Self {
        match store {
            StoreArg::Keychain => Self::Keychain,
            StoreArg::SecretService => Self::SecretService,
            StoreArg::Pass => Self::Pass,
            StoreArg::SystemdCreds => Self::SystemdCreds,
            StoreArg::File => Self::File,
        }
    }
}

impl ReceiverArgs {
    fn limits(&self) -> Limits {
        Limits {
            in_flight: self.max_in_flight,
            queued: self.max_queued,
            read_timeout: Duration::from_secs(self.read_timeout),
        }
    }

    fn secret_source(&self) -> SecretSource {
        match (self.key_store, &self.key_service, &self.key_account) {
            (Some(store), Some(service), Some(account)) => SecretSource::KeyStore {
                store: store.into(),
                service: service.clone(),
                account: account.clone(),
            },
            _ => SecretSource::Env {
                var: self.secret_env.clone(),
            },
        }
    }
}

/// The catch-all error of the binary's top level.
#[derive(Debug, thiserror::Error)]
enum MainError {
    #[error("cannot start the runtime")]
    Runtime,
    #[error("cannot watch for SIGINT and SIGTERM")]
    Signals,
    #[error(transparent)]
    Secret(#[from] webhooks::SecretError),
    #[error(transparent)]
    Log(#[from] webhooks::LogError),
    #[error(transparent)]
    Serve(#[from] webhooks::ServeError),
    #[error("cannot read {}: {source}", path.display())]
    ReadConfig {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("cannot load {}: {source}", path.display())]
    Config {
        path: PathBuf,
        source: mintswarm_config::Error,
    },
    #[error(transparent)]
    Plane(#[from] serve::ServeError),
    #[error(transparent)]
    Database(#[from] plane::DatabaseConfigError),
    #[error("cannot build the plane source repository's reader")]
    SourceRepository(#[source] mintswarm_github::ClientError),
    #[error(transparent)]
    Migrate(#[from] migrations::ApplyError),
    #[error(transparent)]
    MigrateDown(#[from] migrations::DownError),
    #[error(transparent)]
    Retention(#[from] WatchError),
}

fn main() -> ExitCode {
    process_log::install();
    match Cli::parse().command {
        Command::StateSync(args) => run_state_sync(args),
        Command::Approvals(args) => run_approvals(args),
        Command::Secret(SecretArgs {
            action: SecretAction::Set(args),
        }) => run_secret_set(args),
        Command::Serve(args) => exit_code("serve", run_serve(&args)),
        Command::Setup(HostSetupArgs {
            action: HostSetupAction::Apps(args),
        }) => run_setup_apps(args),
        Command::Setup(HostSetupArgs {
            action: HostSetupAction::AppReport(args),
        }) => run_setup_app_report(args),
        Command::Setup(HostSetupArgs {
            action: HostSetupAction::AppFields(args),
        }) => run_setup_app_fields(args),
        Command::Setup(HostSetupArgs {
            action: HostSetupAction::Ownership(args),
        }) => run_setup_ownership(args),
        Command::Migrate(args) => run_migrate(args),
        Command::Webhooks(args) => exit_code("webhooks", run_webhooks(&args)),
        Command::Check(args) => run_check(args),
        Command::Token(args) => run_token(args),
        Command::Comment(args) => run_comment(args),
        Command::Pr(PrArgs { action }) => match action {
            PrAction::Snapshot(args) => run_pr_snapshot(args),
            PrAction::Close(args) => run_pr_state(pr::Action::Close, args),
            PrAction::Reopen(args) => run_pr_state(pr::Action::Reopen, args),
        },
        Command::Label(LabelArgs { action }) => run_label(action),
        Command::CheckRun(args) => run_check_run(args),
        Command::WorkflowRuns(WorkflowRunsArgs {
            action: WorkflowRunsAction::Approve(args),
        }) => run_workflow_runs_approve(args),
        Command::Review(ReviewArgs {
            action: ReviewAction::Post(args),
        }) => run_review_post(args),
        Command::Assign(args) => run_assign(assign::Action::Assign, args.issue, args.base),
        Command::Release(args) => run_assign(assign::Action::Release, args, None),
        Command::RequestReview(args) => run_request_review(args),
        Command::Project(ProjectArgs {
            action:
                ProjectAction::Setup(SetupArgs {
                    action: SetupAction::Settings(args),
                }),
        }) => run_project_setup_settings(args),
        Command::Project(ProjectArgs {
            action:
                ProjectAction::Setup(SetupArgs {
                    action: SetupAction::Memories(args),
                }),
        }) => run_project_setup_memories(args),
        Command::Project(ProjectArgs {
            action:
                ProjectAction::Setup(SetupArgs {
                    action: SetupAction::Landing(args),
                }),
        }) => run_project_setup_landing(args),
        Command::Project(ProjectArgs {
            action: ProjectAction::Fields(FieldsArgs { action }),
        }) => run_project_fields(action),
        Command::Reclassify(ReclassifyArgs { action }) => run_reclassify(action),
        Command::Cla(ClaArgs { action }) => run_cla(action),
        Command::Facts(FactsArgs {
            action: FactsAction::Import(args),
        }) => run_facts_import(args),
        Command::LoginTokens(LoginTokensArgs { action }) => run_login_tokens(action),
        Command::Confirm(args) => run_confirm(&args),
        Command::Tool(ToolArgs {
            action: ToolAction::FileTickets(args),
        }) => run_file_tickets(args),
        Command::Tool(ToolArgs {
            action: ToolAction::Land(args),
        }) => run_land(args),
        Command::Tool(ToolArgs {
            action: ToolAction::CloseIssue(args),
        }) => run_close_issue(args),
        Command::Tool(ToolArgs {
            action: ToolAction::SettleThreads(args),
        }) => run_settle_threads(args),
        Command::Tool(ToolArgs {
            action: ToolAction::TagRelease(args),
        }) => run_tag_release(args),
    }
}

/// Runs `project fields setup|check|status`: exit 0, 1 or 2 as the subcommands' help says.
fn run_project_fields(action: FieldsAction) -> ExitCode {
    let Ok(runtime) = runtime() else {
        eprintln!("mintswarm-server project fields: cannot start the runtime");
        return ExitCode::from(project_fields::REFUSED);
    };
    let setup_request = |args: FieldsSetupArgs| project_fields::Request {
        config: args.config,
        project: args.project,
        tracker: Some(args.tracker),
        token_file: Some(args.token_file),
        github_api: args.github_api,
    };
    let out = &mut std::io::stdout().lock();
    let err = &mut std::io::stderr();
    let code = match action {
        FieldsAction::Setup(args) => {
            runtime.block_on(project_fields::setup(&setup_request(args), out, err))
        }
        FieldsAction::Check(args) => runtime.block_on(project_fields::check(
            &setup_request(args),
            KeyStoreEnv::from_process(),
            out,
            err,
        )),
        FieldsAction::Status(args) => {
            let request = project_fields::Request {
                config: args.config,
                project: args.project,
                tracker: args.tracker,
                token_file: None,
                github_api: None,
            };
            runtime.block_on(project_fields::status(&request, out, err))
        }
    };
    ExitCode::from(code)
}

/// Runs `tool file-tickets` against GitHub's API with the process's environment, a real pause
/// and the store's default lock wait for the facts' append: exit 0 for done, 3 for partial, 4
/// for a fact not recorded and 5 for partial with a fact not recorded, with its lines on stdout, or one line on stderr and exit 2 or 1 as
/// the subcommand's help says.
fn run_file_tickets(args: FileTicketsArgs) -> ExitCode {
    let Ok(runtime) = runtime() else {
        eprintln!("mintswarm-server tool file-tickets: cannot start the runtime");
        return ExitCode::from(file_tickets::REFUSED);
    };
    let request = file_tickets::Request {
        repo: args.repo,
        setup: args.setup,
        base: args.base,
        issue: args.issue,
        record_url: args.record_url,
        artefact: args.artefact,
        records: args.records,
        fact_lock_wait: mintswarm_core::facts::DEFAULT_LOCK_WAIT,
    };
    let source = MintSource {
        api_base: GITHUB_API.to_owned(),
        retry: RetryPolicy::default(),
        tools: Tools::default(),
    };
    let code = runtime.block_on(file_tickets::run(
        &request,
        &source,
        |name| std::env::var_os(name),
        KeyStoreEnv::from_process(),
        tokio::time::sleep,
        &mut std::io::stdout().lock(),
        &mut std::io::stderr(),
    ));
    ExitCode::from(code)
}

/// Runs `tool close-issue` against GitHub's API with the process's environment: exit 0, 1 or 2
/// as the subcommand's help says.
fn run_close_issue(args: CloseIssueArgs) -> ExitCode {
    let Ok(runtime) = runtime() else {
        eprintln!("mintswarm-server tool close-issue: cannot start the runtime");
        return ExitCode::from(close_issue::REFUSED);
    };
    let request = close_issue::Request {
        issue: args.issue,
        repo: args.repo,
        setup: args.setup,
        record_url: args.record_url,
        delivered_by: args.delivered_by,
        superseded_by: args.superseded_by,
        records: args.records,
    };
    let source = MintSource {
        api_base: GITHUB_API.to_owned(),
        retry: RetryPolicy::default(),
        tools: Tools::default(),
    };
    let code = runtime.block_on(close_issue::run(
        &request,
        &source,
        |name| std::env::var_os(name),
        KeyStoreEnv::from_process(),
        &mut std::io::stdout().lock(),
        &mut std::io::stderr(),
    ));
    ExitCode::from(code)
}

/// Runs `tool tag-release` against GitHub's API with the process's environment: exit 0, 1 or 2
/// as the subcommand's help says.
fn run_tag_release(args: TagReleaseArgs) -> ExitCode {
    let Ok(runtime) = runtime() else {
        eprintln!("mintswarm-server tool tag-release: cannot start the runtime");
        return ExitCode::from(tag_release::REFUSED);
    };
    let request = tag_release::Request {
        tag: args.tag,
        commit: args.commit,
        issue: args.issue,
        repo: args.repo,
        setup: args.setup,
        record_url: args.record_url,
        records: args.records,
    };
    let source = MintSource {
        api_base: GITHUB_API.to_owned(),
        retry: RetryPolicy::default(),
        tools: Tools::default(),
    };
    let code = runtime.block_on(tag_release::run(
        &request,
        &source,
        |name| std::env::var_os(name),
        KeyStoreEnv::from_process(),
        &mut std::io::stdout().lock(),
        &mut std::io::stderr(),
    ));
    ExitCode::from(code)
}

/// Runs `tool settle-threads` against GitHub's API with the process's environment: exit 0, 1, 2 or
/// 3 as the subcommand's help says.
fn run_settle_threads(args: SettleThreadsArgs) -> ExitCode {
    let Ok(runtime) = runtime() else {
        eprintln!("mintswarm-server tool settle-threads: cannot start the runtime");
        return ExitCode::from(settle_threads::REFUSED);
    };
    let request = settle_threads::Request {
        pr: args.pr,
        repo: args.repo,
        issue: args.issue,
        address: args.address_artefact,
        review: args.review_artefact,
        records: args.records,
    };
    let source = MintSource {
        api_base: GITHUB_API.to_owned(),
        retry: RetryPolicy::default(),
        tools: Tools::default(),
    };
    let code = runtime.block_on(settle_threads::run(
        &request,
        &source,
        |name| std::env::var_os(name),
        KeyStoreEnv::from_process(),
        &mut std::io::stdout().lock(),
        &mut std::io::stderr(),
    ));
    ExitCode::from(code)
}

/// Runs a `cla` subcommand on the database of the settings at `--config`: exit 0 when done, with
/// its JSON on stdout for `rows` and `record`, or one line on stderr and exit 2 for a refusal
/// before the database is reached, 1 for anything else.
fn run_cla(action: ClaAction) -> ExitCode {
    let (config, request) = match action {
        ClaAction::Rows(args) => (
            args.common.config,
            cla::Request::Rows {
                repo: args.common.repo,
                pr: args.pr,
                rows: args.rows.into(),
            },
        ),
        ClaAction::Record(args) => (
            args.common.config,
            cla::Request::Record {
                repo: args.common.repo,
                pr: args.pr,
                from: args.from,
            },
        ),
        ClaAction::MarkEvidence(args) => (
            args.common.config,
            cla::Request::MarkEvidence {
                repo: args.common.repo,
                from: args.from,
                url: args.url,
            },
        ),
    };
    let name = request.name();
    let database = match load_config(&config)
        .and_then(|config| Ok(plane::database_config(&config.database)?))
    {
        Ok(database) => database,
        Err(error) => {
            eprintln!("mintswarm-server {name}: {error}");
            return ExitCode::from(cla::REFUSED);
        }
    };
    let Ok(runtime) = runtime() else {
        eprintln!("mintswarm-server {name}: cannot start the runtime");
        return ExitCode::from(cla::REFUSED);
    };
    let code = runtime.block_on(cla::run(
        &request,
        &database,
        &mut std::io::stdout().lock(),
        &mut std::io::stderr(),
    ));
    ExitCode::from(code)
}

/// Runs `facts import` on the database of the settings at `--config`: exit 0 when imported,
/// with its report on stdout, or one line on stderr and exit 2 for no journal directory, settings
/// that do not load or a runtime that cannot start, 1 for anything else.
fn run_facts_import(args: FactsImportArgs) -> ExitCode {
    let journal = match facts_import::journal_dir(
        args.journal.as_deref(),
        std::env::var_os(mintswarm_proto::otlp::journal::JOURNAL_ENV).as_deref(),
        std::env::var_os("HOME").as_deref(),
    ) {
        Ok(journal) => journal,
        Err(error) => {
            eprintln!("mintswarm-server facts import: {error}");
            return ExitCode::from(facts_import::REFUSED);
        }
    };
    let database = match load_config(&args.config)
        .and_then(|config| Ok(plane::database_config(&config.database)?))
    {
        Ok(database) => database,
        Err(error) => {
            eprintln!("mintswarm-server facts import: {error}");
            return ExitCode::from(facts_import::REFUSED);
        }
    };
    let Ok(runtime) = runtime() else {
        eprintln!("mintswarm-server facts import: cannot start the runtime");
        return ExitCode::from(facts_import::REFUSED);
    };
    let code = runtime.block_on(facts_import::run(
        &journal,
        &database,
        &mut std::io::stdout().lock(),
        &mut std::io::stderr(),
    ));
    ExitCode::from(code)
}

/// Runs `secret set` with the settings at `args.config` and the process's key-store
/// environment: exit 0, 1 or 2 as the subcommand's help says.
fn run_secret_set(args: SecretSetArgs) -> ExitCode {
    let loaded = load_config(&args.config).and_then(|config| {
        let database = plane::database_config(&config.database)?;
        Ok((config, database))
    });
    let (config, database) = match loaded {
        Ok(loaded) => loaded,
        Err(error) => {
            eprintln!("mintswarm-server secret set: {error}");
            return ExitCode::from(secret::REFUSED);
        }
    };
    let Ok(runtime) = runtime() else {
        eprintln!("mintswarm-server secret set: cannot start the runtime");
        return ExitCode::from(secret::FAILED);
    };
    let request = secret::SetRequest {
        name: SecretRef(args.name),
        from_file: args.from_file,
    };
    let code = runtime.block_on(secret::set(
        &request,
        &database,
        &config.secret_store,
        &Tools::default(),
        KeyStoreEnv::from_process(),
        &mut std::io::stdout().lock(),
        &mut std::io::stderr(),
    ));
    ExitCode::from(code)
}

/// Runs `setup apps` on the settings at `--config`, with stdin, stdout and stderr: exit 0 when
/// done, 2 for a refusal before anything is created, 1 after.
fn run_setup_apps(args: SetupAppsArgs) -> ExitCode {
    if let Some(SetupAppsAction::Webhook(args)) = args.action {
        return run_setup_apps_webhook(args);
    }
    // Required by clap whenever no subcommand is given.
    let Some(base_name) = args.base_name else {
        eprintln!("mintswarm-server setup apps: --base-name is required");
        return ExitCode::from(setup_apps::REFUSED);
    };
    let Ok(runtime) = runtime() else {
        eprintln!("mintswarm-server setup apps: cannot start the runtime");
        return ExitCode::from(setup_apps::REFUSED);
    };
    let recovery = args.recover.then(|| setup_apps::Recovery {
        client_id: args.client_id.unwrap_or_default(),
        key: args.key,
    });
    let request = setup_apps::Request {
        config: args.config,
        base_name,
        owner: args.owner,
        page_listen: args.page_listen,
        recovery,
    };
    let host = setup_apps::HostEnv {
        lookup: |name: &str| std::env::var_os(name),
        tools: &Tools::default(),
        env: KeyStoreEnv::from_process(),
    };
    let code = runtime.block_on(async {
        // Watched before the run starts, so a SIGINT or SIGTERM drops the run, and with it the
        // page file, instead of killing the process.
        let Ok(mut stop) = Stop::watch() else {
            eprintln!("mintswarm-server setup apps: cannot watch the signals; no App was created");
            return setup_apps::REFUSED;
        };
        setup_apps::run(
            &request,
            host,
            std::io::stdin(),
            &mut std::io::stdout(),
            &mut std::io::stderr(),
            stop.next(),
        )
        .await
    });
    // The stdin thread may still wait on a line; it ends with the process.
    runtime.shutdown_timeout(RUNTIME_STOP);
    ExitCode::from(code)
}

/// Runs `setup app-report`: the report on stdout and exit 0, or exit 2.
fn run_setup_app_report(args: SetupAppReportArgs) -> ExitCode {
    let mut facts = mintswarm_github::app_creation::Facts::new(args.name);
    facts.owner = args.owner;
    facts.web = args.web;
    facts.id = args.id;
    facts.status = args.status;
    facts.fields = args.fields;
    facts.page_file = args.page_file;
    facts.page_url = args.page_url;
    facts.rerun = args.rerun;
    facts.recover = args.recover;
    facts.cleanup = args.cleanup;
    facts.detail = args.detail;
    facts.keyless = args.keyless;
    let request = setup_apps::report::ReportRequest {
        step: args.step,
        state: args.state,
        facts,
    };
    ExitCode::from(setup_apps::report::run(
        &request,
        &mut std::io::stdout(),
        &mut std::io::stderr(),
    ))
}

/// Runs `setup app-fields`: the manifest from its file and, for differences, the App record
/// from stdin.
fn run_setup_app_fields(args: SetupAppFieldsArgs) -> ExitCode {
    let Ok(manifest) = std::fs::read_to_string(&args.manifest) else {
        eprintln!(
            "mintswarm-server setup app-fields: cannot read {}",
            args.manifest.display()
        );
        return ExitCode::from(setup_apps::REFUSED);
    };
    let (kind, record) = match args.kind {
        AppFieldsKind::Manifest => (setup_apps::report::FieldsKind::Manifest, String::new()),
        AppFieldsKind::Differences => {
            let mut record = String::new();
            if std::io::Read::read_to_string(&mut std::io::stdin(), &mut record).is_err() {
                eprintln!("mintswarm-server setup app-fields: cannot read the App record on stdin");
                return ExitCode::from(setup_apps::REFUSED);
            }
            (setup_apps::report::FieldsKind::Differences, record)
        }
    };
    ExitCode::from(setup_apps::report::fields(
        kind,
        &manifest,
        &record,
        &mut std::io::stdout(),
        &mut std::io::stderr(),
    ))
}

/// Runs `setup apps webhook` on the settings at `--config`, with stdout and stderr: exit 0 when
/// every App was set or matches, 2 for a refusal before GitHub, 1 for a GitHub failure or a
/// mismatch.
fn run_setup_apps_webhook(args: SetupAppsWebhookArgs) -> ExitCode {
    let Ok(runtime) = runtime() else {
        eprintln!("mintswarm-server setup apps webhook: cannot start the runtime");
        return ExitCode::from(setup_apps_webhook::REFUSED);
    };
    let request = setup_apps_webhook::Request {
        config: args.config,
        role: args.role.map(AppRole::from),
        check: args.check,
    };
    let code = runtime.block_on(setup_apps_webhook::run(
        &request,
        |name: &str| std::env::var_os(name),
        &Tools::default(),
        KeyStoreEnv::from_process(),
        &mut std::io::stdout(),
        &mut std::io::stderr(),
    ));
    ExitCode::from(code)
}

/// Runs `setup ownership` on the settings at `--config`, with stdin, stdout and stderr, waiting
/// at most 30 seconds for the keeper key's read: exit 0 when written, 2 for a refusal before the
/// first prompt, 1 for a decline or a failure after it.
fn run_setup_ownership(args: SetupOwnershipArgs) -> ExitCode {
    let Ok(runtime) = runtime() else {
        eprintln!("mintswarm-server setup ownership: cannot start the runtime");
        return ExitCode::from(setup_ownership::REFUSED);
    };
    let request = setup_ownership::Request {
        config: args.config,
        store_wait: Duration::from_secs(30),
    };
    let code = runtime.block_on(setup_ownership::run(
        &request,
        |name: &str| std::env::var_os(name),
        &mut std::io::stdin().lock(),
        &mut std::io::stdout().lock(),
        &mut std::io::stderr(),
    ));
    ExitCode::from(code)
}

/// Runs `confirm` on the database of the settings at `--config`: exit 0 when confirmed, or one
/// line on stderr and exit 2 for a refusal before the database is reached, 1 for anything else.
fn run_confirm(args: &ConfirmArgs) -> ExitCode {
    let loaded =
        load_config(&args.config).and_then(|config| Ok(plane::database_config(&config.database)?));
    let database = match loaded {
        Ok(database) => database,
        Err(error) => {
            eprintln!("mintswarm-server confirm: {error}");
            return ExitCode::from(confirm::REFUSED);
        }
    };
    let Ok(runtime) = runtime() else {
        eprintln!("mintswarm-server confirm: cannot start the runtime");
        return ExitCode::from(confirm::REFUSED);
    };
    let code = runtime.block_on(confirm::run(
        &args.code,
        &database,
        &SystemTime::now,
        &mut std::io::stdin().lock(),
        &mut std::io::stdout().lock(),
        &mut std::io::stderr(),
    ));
    ExitCode::from(code)
}

/// Runs a `login-tokens` subcommand on the database and the providers of the settings at
/// `--config`: exit 0 when done, with the token on stdout for `create` and the tokens for
/// `list`, or one line on stderr and exit 2 for a refusal before the database is reached, 1 for
/// anything else.
fn run_login_tokens(action: LoginTokensAction) -> ExitCode {
    let (config, request) = match action {
        LoginTokensAction::Create(args) => (
            args.config,
            login_tokens::Request::Create {
                provider: args.provider,
                name: args.name,
                expires_in_days: args.expires_in,
            },
        ),
        LoginTokensAction::Revoke(args) => (
            args.config,
            login_tokens::Request::Revoke { name: args.name },
        ),
        LoginTokensAction::Remove(args) => (
            args.config,
            login_tokens::Request::Remove { name: args.name },
        ),
        LoginTokensAction::List(args) => (args.config, login_tokens::Request::List),
    };
    let name = request.name();
    let loaded = load_config(&config).and_then(|config| {
        let database = plane::database_config(&config.database)?;
        Ok((config.providers, database))
    });
    let (providers, database) = match loaded {
        Ok(loaded) => loaded,
        Err(error) => {
            eprintln!("mintswarm-server {name}: {error}");
            return ExitCode::from(login_tokens::REFUSED);
        }
    };
    let Ok(runtime) = runtime() else {
        eprintln!("mintswarm-server {name}: cannot start the runtime");
        return ExitCode::from(login_tokens::REFUSED);
    };
    let code = runtime.block_on(login_tokens::run(
        &request,
        &providers,
        &database,
        &mut std::io::stdout().lock(),
        &mut std::io::stderr(),
    ));
    ExitCode::from(code)
}

/// Runs `state-sync` with the settings at `args.config`: exit 0, 1 or 2 as the subcommand's
/// help says.
fn run_state_sync(args: StateSyncArgs) -> ExitCode {
    let config = match load_config(&args.config) {
        Ok(config) => config,
        Err(error) => {
            eprintln!("mintswarm-server state-sync: {error}");
            return ExitCode::from(state_sync::REFUSED);
        }
    };
    let Ok(runtime) = runtime() else {
        eprintln!("mintswarm-server state-sync: cannot start the runtime");
        return ExitCode::from(state_sync::FAILED);
    };
    let code = runtime.block_on(state_sync::run_one_shot(
        &config,
        &args.repo,
        &args.issues,
        &mut std::io::stdout().lock(),
        &mut std::io::stderr(),
    ));
    ExitCode::from(code)
}

/// Runs `approvals` with the settings at `args.config`, or prints the Commands section for
/// `approvals commands`: exit 0, 1 or 2 as the subcommand's help says.
fn run_approvals(args: ApprovalsArgs) -> ExitCode {
    if let Some(ApprovalsAction::Commands(commands)) = args.action {
        let kind = match commands.context {
            PackageContext::Plan => PackageKind::Plan,
            PackageContext::Design => PackageKind::Design,
            PackageContext::Decomposition => PackageKind::Decomposition,
        };
        let messages = match &commands.definitions {
            Some(definitions) => Messages::read(definitions),
            None => Messages::builtin(),
        };
        let mut faults: Vec<String> = messages.faults().iter().map(ToString::to_string).collect();
        let section = match render::commands(&messages, kind) {
            Ok(section) => section,
            Err(fault) => {
                eprintln!(
                    "mintswarm-server approvals: the Commands section does not render: {fault}"
                );
                return ExitCode::from(state_sync::REFUSED);
            }
        };
        faults.extend(section.fault.iter().map(ToString::to_string));
        for fault in faults {
            eprintln!("mintswarm-server approvals: {fault}");
        }
        let mut stdout = std::io::stdout().lock();
        if stdout
            .write_all(section.text.as_bytes())
            .and_then(|()| stdout.flush())
            .is_err()
        {
            return ExitCode::from(state_sync::FAILED);
        }
        return ExitCode::SUCCESS;
    }
    let Some(repo) = args.repo else {
        eprintln!("mintswarm-server approvals: --repo is required");
        return ExitCode::from(state_sync::REFUSED);
    };
    let config = match load_config(&args.config) {
        Ok(config) => config,
        Err(error) => {
            eprintln!("mintswarm-server approvals: {error}");
            return ExitCode::from(state_sync::REFUSED);
        }
    };
    let Ok(runtime) = runtime() else {
        eprintln!("mintswarm-server approvals: cannot start the runtime");
        return ExitCode::from(state_sync::FAILED);
    };
    let code = runtime.block_on(state_sync::run_approvals(
        &config,
        &repo,
        &args.issues,
        &args.pr,
        &mut std::io::stdout().lock(),
        &mut std::io::stderr(),
    ));
    ExitCode::from(code)
}

/// Runs `tool land` against GitHub's API with the process's environment, in the current
/// directory: exit 0, 1 or 2 as the subcommand's help says.
fn run_land(args: LandArgs) -> ExitCode {
    let Ok(runtime) = runtime() else {
        eprintln!("mintswarm-server tool land: cannot start the runtime");
        return ExitCode::from(land::REFUSED);
    };
    let request = land::Request {
        pr: args.pr,
        repo: args.repo,
        setup: args.setup,
        base: args.base,
        sha: args.sha,
        issue: args.issue,
        address: args.address_artefact,
        review: args.review_artefact,
        glossary: args.glossary,
        judged: args.judged,
        dry_run: args.dry_run,
        retry_delay: args.retry_delay,
        work_dir: PathBuf::from("."),
        records: args.records,
    };
    let source = MintSource {
        api_base: GITHUB_API.to_owned(),
        retry: RetryPolicy::default(),
        tools: Tools::default(),
    };
    let code = runtime.block_on(land::run(
        &request,
        &source,
        |name| std::env::var_os(name),
        KeyStoreEnv::from_process(),
        &mut std::io::stdout().lock(),
        &mut std::io::stderr(),
    ));
    ExitCode::from(code)
}

/// Runs `reclassify split` or `reclassify check-parent` against GitHub's API with the
/// process's environment: exit 0 when done, with its lines on stdout, or one line on stderr and
/// exit 2 or 1 as the subcommand's help says.
fn run_reclassify(action: ReclassifyAction) -> ExitCode {
    let Ok(runtime) = runtime() else {
        eprintln!("mintswarm-server reclassify: cannot start the runtime");
        return ExitCode::from(reclassify::REFUSED);
    };
    let request = match action {
        ReclassifyAction::Split(args) => reclassify::Request::Split {
            common: args.common.into(),
            analysis: args.analysis,
            analysis_artefact: args.analysis_artefact,
        },
        ReclassifyAction::CheckParent(args) => reclassify::Request::CheckParent(args.into()),
    };
    let source = MintSource {
        api_base: GITHUB_API.to_owned(),
        retry: RetryPolicy::default(),
        tools: Tools::default(),
    };
    let code = runtime.block_on(reclassify::run(
        &request,
        &source,
        |name| std::env::var_os(name),
        KeyStoreEnv::from_process(),
        &mut std::io::stdout().lock(),
        &mut std::io::stderr(),
    ));
    ExitCode::from(code)
}

/// Runs `project setup settings` on the files given against the GitHub API given, with the
/// process's environment: exit 0 when done, 2 when refused before anything is written, 1 when a
/// write fails, each failure with one line on stderr.
fn run_project_setup_settings(args: SetupSettingsArgs) -> ExitCode {
    let Ok(runtime) = runtime() else {
        eprintln!("mintswarm-server project setup settings: cannot start the runtime");
        return ExitCode::from(setup::REFUSED);
    };
    let request = setup::Request {
        setup: args.setup,
        dir: args.dir,
        definitions_on_main: args.definitions_on_main,
        token_file: args.token_file,
    };
    let source = MintSource {
        api_base: args.github_api,
        retry: RetryPolicy::default(),
        tools: Tools::default(),
    };
    let code = runtime.block_on(setup::run(
        &request,
        &source,
        |name| std::env::var_os(name),
        KeyStoreEnv::from_process(),
        &mut std::io::stdout().lock(),
        &mut std::io::stderr(),
    ));
    ExitCode::from(code)
}

/// Runs `project setup memories` against the GitHub API and web host given, with the process's
/// environment: exit 0 when done, with its lines on stdout, or one line on stderr and exit 2 or 1
/// as the subcommand's help says.
fn run_project_setup_memories(args: SetupMemoriesArgs) -> ExitCode {
    let Ok(runtime) = runtime() else {
        eprintln!("mintswarm-server project setup memories: cannot start the runtime");
        return ExitCode::from(setup_memories::REFUSED);
    };
    let request = setup_memories::Request {
        setup: args.setup,
        web_base: args.github_web,
    };
    let source = MintSource {
        api_base: args.github_api,
        retry: RetryPolicy::default(),
        tools: Tools::default(),
    };
    let code = runtime.block_on(setup_memories::run(
        &request,
        &source,
        |name| std::env::var_os(name),
        KeyStoreEnv::from_process(),
        &mut std::io::stdout().lock(),
        &mut std::io::stderr(),
    ));
    ExitCode::from(code)
}

/// Runs `project setup landing` against the GitHub API and web host given, with the process's
/// environment and the system clock: exit 0 when done, with its lines on stdout, or one line on
/// stderr and exit 2 or 1 as the subcommand's help says.
fn run_project_setup_landing(args: SetupLandingArgs) -> ExitCode {
    let Ok(runtime) = runtime() else {
        eprintln!("mintswarm-server project setup landing: cannot start the runtime");
        return ExitCode::from(setup_landing::REFUSED);
    };
    let request = setup_landing::Request {
        setup: args.setup,
        repo: args.repo,
        web_base: args.github_web,
    };
    let source = MintSource {
        api_base: args.github_api,
        retry: RetryPolicy::default(),
        tools: Tools::default(),
    };
    let code = runtime.block_on(setup_landing::run(
        &request,
        &source,
        &Clock::system(),
        |name| std::env::var_os(name),
        KeyStoreEnv::from_process(),
        &mut std::io::stdout().lock(),
        &mut std::io::stderr(),
    ));
    ExitCode::from(code)
}

/// Runs `assign` or `release` against GitHub's API with the process's environment, `assign` with
/// `base`: exit 0 when done, with the logins assigned on stdout for `assign`, or one line on
/// stderr and exit 2 for a refusal before GitHub is reached, 1 for anything else.
fn run_assign(action: assign::Action, args: AssignArgs, base: Option<String>) -> ExitCode {
    let name = action.name();
    let Ok(runtime) = runtime() else {
        eprintln!("mintswarm-server {name}: cannot start the runtime");
        return ExitCode::from(assign::REFUSED);
    };
    let request = assign::Request {
        repo: args.repo,
        issue: args.issue,
        reason: args.reason.into(),
        base,
        records: args.records,
    };
    let source = MintSource {
        api_base: GITHUB_API.to_owned(),
        retry: RetryPolicy::default(),
        tools: Tools::default(),
    };
    let code = runtime.block_on(assign::run(
        action,
        &request,
        &source,
        |name| std::env::var_os(name),
        KeyStoreEnv::from_process(),
        &mut std::io::stdout().lock(),
        &mut std::io::stderr(),
    ));
    ExitCode::from(code)
}

/// Runs `request-review` against GitHub's API with the process's environment: exit 0 with the
/// logins requested on stdout, 3 with them and a last line on stderr when an approval group has
/// nobody to ask, or one line on stderr and exit 2 for a refusal before GitHub is reached, 1 for
/// anything else.
fn run_request_review(args: RequestReviewArgs) -> ExitCode {
    let Ok(runtime) = runtime() else {
        eprintln!("mintswarm-server request-review: cannot start the runtime");
        return ExitCode::from(request_review::REFUSED);
    };
    let request = request_review::Request {
        repo: args.repo,
        pr: args.pr,
        base: args.base,
        records: args.records,
    };
    let source = MintSource {
        api_base: GITHUB_API.to_owned(),
        retry: RetryPolicy::default(),
        tools: Tools::default(),
    };
    let code = runtime.block_on(request_review::run(
        &request,
        &source,
        |name| std::env::var_os(name),
        KeyStoreEnv::from_process(),
        &mut std::io::stdout().lock(),
        &mut std::io::stderr(),
    ));
    ExitCode::from(code)
}

/// Runs `comment` against GitHub's API with the process's environment: the comment's URL on
/// stdout and exit 0, or one line on stderr and exit 2 for a refusal before GitHub is reached, 1
/// for anything else.
fn run_comment(args: CommentArgs) -> ExitCode {
    let Ok(runtime) = runtime() else {
        eprintln!("mintswarm-server comment: cannot start the runtime");
        return ExitCode::from(comment::REFUSED);
    };
    let request = comment::Request {
        repo: args.repo,
        issue: args.issue,
        body_file: args.body_file,
        marker: args.marker.map(Into::into),
        key: args.key,
        external: args.external,
        records: args.records,
    };
    let source = MintSource {
        api_base: GITHUB_API.to_owned(),
        retry: RetryPolicy::default(),
        tools: Tools::default(),
    };
    let code = runtime.block_on(comment::run(
        &request,
        &source,
        |name| std::env::var_os(name),
        KeyStoreEnv::from_process(),
        &mut std::io::stdout().lock(),
        &mut std::io::stderr(),
    ));
    ExitCode::from(code)
}

/// The keeper's source on GitHub's API, with the default retry policy and tools.
fn keeper_source() -> MintSource {
    MintSource {
        api_base: GITHUB_API.to_owned(),
        retry: RetryPolicy::default(),
        tools: Tools::default(),
    }
}

/// Runs `pr snapshot` against GitHub's API with the process's environment: the snapshot on
/// stdout and exit 0, or one line on stderr and exit 2 for a refusal before GitHub is reached, 1
/// for anything else.
fn run_pr_snapshot(args: PrSnapshotArgs) -> ExitCode {
    let Ok(runtime) = runtime() else {
        eprintln!("mintswarm-server pr snapshot: cannot start the runtime");
        return ExitCode::from(pr::REFUSED);
    };
    let request = pr::Request {
        repo: args.repo,
        pr: args.pr,
        records: args.records,
    };
    let code = runtime.block_on(pr::run(
        &request,
        &keeper_source(),
        |name| std::env::var_os(name),
        KeyStoreEnv::from_process(),
        &mut std::io::stdout().lock(),
        &mut std::io::stderr(),
    ));
    ExitCode::from(code)
}

/// Runs `pr close` or `pr reopen` against GitHub's API with the process's environment: exit 0
/// when done, or one line on stderr and exit 3 for a refused reopen, 2 for a refusal before
/// GitHub is reached, 1 for anything else.
fn run_pr_state(action: pr::Action, args: PrSnapshotArgs) -> ExitCode {
    let Ok(runtime) = runtime() else {
        eprintln!(
            "mintswarm-server {}: cannot start the runtime",
            action.name()
        );
        return ExitCode::from(pr::REFUSED);
    };
    let request = pr::Request {
        repo: args.repo,
        pr: args.pr,
        records: args.records,
    };
    let code = runtime.block_on(pr::run_state(
        action,
        &request,
        &keeper_source(),
        |name| std::env::var_os(name),
        KeyStoreEnv::from_process(),
        &mut std::io::stderr(),
    ));
    ExitCode::from(code)
}

/// Runs `workflow-runs approve` against GitHub's API with the process's environment: the
/// approved runs on stdout and exit 0, or one line on stderr and exit 2 for a refusal before
/// GitHub is reached, 1 for anything else.
fn run_workflow_runs_approve(args: WorkflowRunsApproveArgs) -> ExitCode {
    let Ok(runtime) = runtime() else {
        eprintln!("mintswarm-server workflow-runs approve: cannot start the runtime");
        return ExitCode::from(workflow_runs::REFUSED);
    };
    let request = workflow_runs::Request {
        repo: args.repo,
        pr: args.pr,
        head: args.head,
        records: args.records,
    };
    let code = runtime.block_on(workflow_runs::run(
        &request,
        &keeper_source(),
        |name| std::env::var_os(name),
        KeyStoreEnv::from_process(),
        &mut std::io::stdout().lock(),
        &mut std::io::stderr(),
    ));
    ExitCode::from(code)
}

/// Runs `review post` against GitHub's API with the process's environment: the event and the
/// review's URL on stdout and exit 0, or one line on stderr and exit 2 or 1 as the subcommand's
/// help says.
fn run_review_post(args: ReviewPostArgs) -> ExitCode {
    let Ok(runtime) = runtime() else {
        eprintln!("mintswarm-server review post: cannot start the runtime");
        return ExitCode::from(review::REFUSED);
    };
    let request = review::Request {
        repo: args.repo,
        pr: args.pr,
        head: args.head,
        base: args.base,
        setup: args.setup,
        review: args.review,
        body_file: args.body_file,
        lines: args.lines,
        records: args.records,
    };
    let code = runtime.block_on(review::run(
        &request,
        &keeper_source(),
        |name| std::env::var_os(name),
        KeyStoreEnv::from_process(),
        &mut std::io::stdout().lock(),
        &mut std::io::stderr(),
    ));
    ExitCode::from(code)
}

/// Runs `label add` or `label remove` against GitHub's API with the process's environment: exit
/// 0 when done, or one line on stderr and exit 2 for a refusal before GitHub is reached, 1 for
/// anything else.
fn run_label(action: LabelAction) -> ExitCode {
    let (action, args) = match action {
        LabelAction::Add(args) => (label::Action::Add, args),
        LabelAction::Remove(args) => (label::Action::Remove, args),
    };
    let Ok(runtime) = runtime() else {
        eprintln!(
            "mintswarm-server {}: cannot start the runtime",
            action.name()
        );
        return ExitCode::from(label::REFUSED);
    };
    let request = label::Request {
        repo: args.repo,
        item: args.item,
        label: args.label,
        records: args.records,
    };
    let code = runtime.block_on(label::run(
        action,
        &request,
        &keeper_source(),
        |name| std::env::var_os(name),
        KeyStoreEnv::from_process(),
        &mut std::io::stderr(),
    ));
    ExitCode::from(code)
}

/// Runs `check-run` against GitHub's API with the process's environment: exit 0 when done, or
/// one line on stderr and exit 2 for a refusal before GitHub is reached, 1 for anything else.
fn run_check_run(args: CheckRunArgs) -> ExitCode {
    let Ok(runtime) = runtime() else {
        eprintln!("mintswarm-server check-run: cannot start the runtime");
        return ExitCode::from(check_run::REFUSED);
    };
    let request = check_run::Request {
        repo: args.repo,
        pr: args.pr,
        name: args.name,
        state: args.state.into(),
        sha: args.sha,
        title: args.title,
        summary_file: args.summary_file,
        text_file: args.text_file,
        external_id: args.external_id,
        details_url: args.details_url,
        annotations_file: args.annotations_file,
        records: args.records,
    };
    let code = runtime.block_on(check_run::run(
        &request,
        &keeper_source(),
        |name| std::env::var_os(name),
        KeyStoreEnv::from_process(),
        &mut std::io::stderr(),
    ));
    ExitCode::from(code)
}

/// Runs `token` against GitHub's API with the process's environment: the token alone on stdout
/// and exit 0, or one line on stderr and exit 2 for a refusal before GitHub is reached, 1 for a
/// failure while reaching it or answered by it, or for a token that cannot be written to stdout.
fn run_token(args: TokenArgs) -> ExitCode {
    let Ok(runtime) = runtime() else {
        eprintln!("mintswarm-server token: cannot start the runtime");
        return ExitCode::from(token::REFUSED);
    };
    let request = token::Request {
        role: args.role.into(),
        repo: args.repo,
        permissions: args.permissions,
        records: args.records,
    };
    let source = MintSource {
        api_base: GITHUB_API.to_owned(),
        retry: RetryPolicy::default(),
        tools: Tools::default(),
    };
    let code = runtime.block_on(token::run(
        &request,
        &source,
        |name| std::env::var_os(name),
        KeyStoreEnv::from_process(),
        &mut std::io::stdout().lock(),
        &mut std::io::stderr(),
    ));
    ExitCode::from(code)
}

/// The exit code of a `check` run whose input is unusable.
const UNUSABLE: u8 = 2;

/// Runs `check`: prints each finding on stdout and exits 1 when there is any, 0 when there is
/// none, and 2 with the reason on stderr when an input is unusable.
fn run_check(args: CheckArgs) -> ExitCode {
    let paths = check::Paths {
        config: args.config,
        keeper_manifest: args.keeper_manifest,
        authentication: args.authentication,
        metrics: args.metrics,
        stage_result_schema: args.stage_result_schema,
        frontmatter_schemas: args.frontmatter_schemas,
        data_schemas: args.data_schemas,
        openapi: args.openapi,
        project_setup: args.project_setup,
    };
    match check::run(&paths, args.write) {
        Ok(findings) if findings.is_empty() => ExitCode::SUCCESS,
        Ok(findings) => {
            for finding in &findings {
                println!("{finding}");
            }
            ExitCode::FAILURE
        }
        Err(error) => {
            eprintln!("mintswarm-server check: {error}");
            ExitCode::from(UNUSABLE)
        }
    }
}

/// Reads and loads the plane's settings at `path`, with the process's environment as the
/// overrides.
fn load_config(path: &std::path::Path) -> Result<PlaneConfig, MainError> {
    let text = std::fs::read_to_string(path).map_err(|source| MainError::ReadConfig {
        path: path.to_path_buf(),
        source,
    })?;
    load_plane_config(&text, |name| std::env::var_os(name)).map_err(|source| MainError::Config {
        path: path.to_path_buf(),
        source,
    })
}

/// A multi-threaded runtime with every driver on.
fn runtime() -> Result<tokio::runtime::Runtime, MainError> {
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|_| MainError::Runtime)
}

/// Loads the settings and runs the plane until SIGINT (Ctrl-C) or SIGTERM, or until it fails or
/// loses the leader lock. The signals are watched before it listens, so a stop always takes the
/// graceful path. The runtime then gets [`RUNTIME_STOP`] to end its blocking tasks.
fn run_serve(args: &ServeArgs) -> Result<(), MainError> {
    let retention = Retention::new(args.retention_age, args.retention_events)?;
    let settings = ServeSettings {
        api_listen: args.api_listen,
        api_origins: args.api_origins.clone(),
        retention,
        secret: args.receiver.secret_source(),
        limits: args.receiver.limits(),
        self_logins: args.self_logins.iter().cloned().map(Login).collect(),
        log: args.log.clone(),
        strict_code_floors: args.strict_code_floors,
    };
    let config = load_config(&args.config)?;
    let runtime = runtime()?;
    let result = runtime.block_on(async {
        let mut stop = Stop::watch()?;
        let stopped = async move {
            stop.next().await;
            eprintln!("mintswarm-server serve: stopping");
        };
        serve::run(config, settings, stopped).await?;
        Ok(())
    });
    // A delivery log writer stuck on the disk past the stop's bound must not hold the exit.
    runtime.shutdown_timeout(RUNTIME_STOP);
    result
}

/// How long `serve` waits for blocking tasks, such as a stalled delivery log writer, once it has
/// stopped.
const RUNTIME_STOP: Duration = Duration::from_secs(1);

/// Runs `migrate`: bare, it applies the embedded migrations to the database of the settings
/// and prints how many it applied; `down` reverts them to a version; `new` mints a migration
/// and prints its path; `check` checks the tree against a merge base.
fn run_migrate(args: MigrateArgs) -> ExitCode {
    let (name, tree) = match args.action {
        None => {
            return exit_code(
                "migrate",
                apply_migrations(&args.config, args.strict_code_floors),
            );
        }
        Some(MigrateAction::Down { to }) => {
            return exit_code("migrate down", revert_migrations(&args.config, &to));
        }
        Some(MigrateAction::Check { base, tree }) => return check_migrations(&tree, &base),
        Some(MigrateAction::New { name, tree }) => (name, tree),
    };
    let minted = match SystemTime::now().duration_since(UNIX_EPOCH) {
        Ok(now) => migrations::mint(&tree, &name, now.as_secs()).map_err(|error| error.to_string()),
        Err(_) => Err("the system clock is before 1970".to_owned()),
    };
    match minted {
        Ok(path) => {
            println!("{}", path.display());
            ExitCode::SUCCESS
        }
        Err(error) => {
            eprintln!("mintswarm-server migrate new: {error}");
            ExitCode::FAILURE
        }
    }
}

/// Runs `migrate check`: prints the new up files in the order they would be applied on stdout,
/// then each error, warning and notice and a summary line on stderr. Exits 0 when the branch is
/// accepted, 1 when it is refused, and 2 when it cannot be checked.
fn check_migrations(tree: &std::path::Path, base: &str) -> ExitCode {
    const PREFIX: &str = "mintswarm-server migrate check";
    let report = match mintswarm_server::migrate_check::run(tree, base) {
        Ok(report) => report,
        Err(error) => {
            eprintln!("{PREFIX}: {error}");
            return ExitCode::from(2);
        }
    };
    let check = &report.check;
    for file in &check.order {
        println!("{file}");
    }
    for error in &check.errors {
        eprintln!("error: {error}");
    }
    for warning in &check.warnings {
        eprintln!("warning: {warning}");
    }
    for notice in &check.notices {
        eprintln!("notice: {notice}");
    }
    eprintln!(
        "{PREFIX}: {} new migration(s) against merge base {}; {} error(s), {} warning(s), {} notice(s)",
        check.order.len(),
        report.merge_base,
        check.errors.len(),
        check.warnings.len(),
        check.notices.len()
    );
    if check.is_accepted() {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    }
}

/// Applies the embedded migrations to the database the settings at `config` name, recording
/// each pending file's code floor from the plane source repository, and refusing an unresolved
/// one when `strict` is set. The whole file must load, though only `database`, `github.api` and
/// `source_repository` are used.
fn apply_migrations(config: &std::path::Path, strict: bool) -> Result<(), MainError> {
    let config = load_config(config)?;
    let database = plane::database_config(&config.database)?;
    let floors = plane_source::code_floors(&config, strict)
        .map_err(MainError::SourceRepository)?
        .with_gate(mintswarm_server::build_commit());
    let outcome = runtime()?.block_on(plane::migrate(&database, &floors))?;
    println!("applied {} migration(s)", outcome.applied.len());
    Ok(())
}

/// Reverts the database the settings at `config` name to the version `to`, printing each down
/// file as it starts and then how many were reverted. The whole file must load, though only
/// `database` is used.
fn revert_migrations(config: &std::path::Path, to: &str) -> Result<(), MainError> {
    let config = load_config(config)?;
    let database = plane::database_config(&config.database)?;
    let outcome = runtime()?.block_on(plane::migrate_down(&database, to, |event| {
        if let migrations::DownEvent::Reverting { file } = event {
            println!("reverting {file}");
        }
    }))?;
    println!("reverted {} migration(s)", outcome.reverted.len());
    Ok(())
}

/// Reports a failed run of `subcommand` on stderr, and gives the exit code: 0 when it
/// succeeded, 1 otherwise.
fn exit_code(subcommand: &str, result: Result<(), MainError>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("mintswarm-server {subcommand}: {error}");
            ExitCode::FAILURE
        }
    }
}

/// Loads the secret and opens the log before binding, then serves until SIGINT (Ctrl-C) or
/// SIGTERM. A stop waits for the requests in progress until the stop deadline or a second
/// signal, drains the queue to the log, and says on stderr how it ended. When the log writer
/// failed, deliveries answered `202` may be lost, and the run fails with
/// [`webhooks::ServeError::Writer`] instead.
fn run_webhooks(args: &WebhooksArgs) -> Result<(), MainError> {
    runtime()?.block_on(async {
        let secret =
            webhooks::load_secret(&args.receiver.secret_source(), |var| std::env::var_os(var))
                .await?;
        let log = DeliveryLog::open(&args.log)?;
        let stop = Stop::watch()?;
        let listener = webhooks::bind(args.listen).await?;
        let addr = listener.local_addr().unwrap_or(args.listen);
        eprintln!(
            "mintswarm-server webhooks: listening on http://{addr}{PATH}, appending deliveries to {}",
            args.log.display()
        );
        let limits = args.receiver.limits();
        let deadline = limits.stop_deadline().as_secs();
        let (requested, forced) = stop.spawn(deadline);
        let (receiver, writer) = Receiver::start(secret, log, limits);
        let stopped = webhooks::serve(listener, receiver, writer, requested, forced).await?;
        eprintln!("{}", stopped_line(stopped, deadline));
        Ok(())
    })
}

/// The last stderr line of a stop whose queue was drained, after a stop deadline of `deadline`
/// seconds.
fn stopped_line(stopped: Stopped, deadline: u64) -> String {
    let how = match stopped {
        Stopped::Drained => "every request in progress was answered".to_owned(),
        Stopped::DeadlinePassed => format!(
            "the {deadline}-second stop deadline passed, and the requests still in progress were left unanswered"
        ),
        Stopped::Forced => {
            "a second signal came, and the requests still in progress were left unanswered"
                .to_owned()
        }
    };
    format!("mintswarm-server webhooks: stopped; {how}; every queued delivery was handled")
}

/// The signals that stop `webhooks`, `serve` or `setup apps`, watched before any of them listens,
/// so a stop always takes the subcommand's graceful path instead of killing it outright.
struct Stop {
    interrupt: Signal,
    terminate: Signal,
}

impl Stop {
    fn watch() -> Result<Self, MainError> {
        let watch = |kind| signal(kind).map_err(|_| MainError::Signals);
        Ok(Self {
            interrupt: watch(SignalKind::interrupt())?,
            terminate: watch(SignalKind::terminate())?,
        })
    }

    /// Resolves on the next SIGINT or SIGTERM.
    async fn next(&mut self) {
        tokio::select! {
            _ = self.interrupt.recv() => {}
            _ = self.terminate.recv() => {}
        }
    }

    /// Watches the signals on a task, and gives two futures: the first resolves on the first
    /// signal, the second on the one after it. A stop waits up to `deadline` seconds.
    fn spawn(
        mut self,
        deadline: u64,
    ) -> (
        impl Future<Output = ()> + Send + 'static,
        impl Future<Output = ()> + Send + 'static,
    ) {
        let (first_tx, first) = oneshot::channel::<()>();
        let (second_tx, second) = oneshot::channel::<()>();
        tokio::spawn(async move {
            self.next().await;
            eprintln!(
                "mintswarm-server webhooks: stopping; waiting up to {deadline} seconds for the requests in progress (a second Ctrl-C or SIGTERM stops waiting), then draining the queue"
            );
            let _ = first_tx.send(());
            self.next().await;
            eprintln!(
                "mintswarm-server webhooks: second signal; no longer waiting for the requests in progress, draining the queue"
            );
            let _ = second_tx.send(());
        });
        let requested = async move {
            // The task only ends early if the runtime is shutting down, which is a stop too.
            let _ = first.await;
        };
        let forced = async move {
            if second.await.is_err() {
                std::future::pending::<()>().await;
            }
        };
        (requested, forced)
    }
}

#[cfg(test)]
mod tests {
    use std::process::ExitCode;

    use super::{
        AppRole, Cli, Command, HostSetupAction, HostSetupArgs, MainError, SetupAppsAction,
        exit_code, login_tokens,
    };
    use clap::error::ErrorKind;
    use clap::{CommandFactory, Parser};
    use mintswarm_server::webhooks::ServeError;

    #[test]
    fn command_definition_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn setup_apps_keeps_its_flags_and_takes_webhook() {
        let parse = |args: &[&str]| {
            Cli::try_parse_from(
                ["mintswarm-server", "setup", "apps"]
                    .iter()
                    .chain(args)
                    .copied(),
            )
        };
        let apps = |cli: Cli| match cli.command {
            Command::Setup(HostSetupArgs {
                action: HostSetupAction::Apps(args),
            }) => args,
            other => panic!("not setup apps: {other:?}"),
        };
        let create = apps(parse(&["--base-name", "x"]).unwrap());
        assert!(create.action.is_none());
        assert_eq!(create.base_name.as_deref(), Some("x"));
        assert_eq!(
            parse(&[]).unwrap_err().kind(),
            ErrorKind::MissingRequiredArgument
        );

        let webhook = apps(parse(&["webhook", "--role", "keeper", "--check"]).unwrap());
        let Some(SetupAppsAction::Webhook(args)) = webhook.action else {
            panic!("not setup apps webhook: {webhook:?}");
        };
        assert!(args.check);
        assert_eq!(args.role.map(AppRole::from), Some(AppRole::Keeper));
        let sign_in = apps(parse(&["webhook", "--role", "sign-in"]).unwrap());
        let Some(SetupAppsAction::Webhook(args)) = sign_in.action else {
            panic!("not setup apps webhook: {sign_in:?}");
        };
        assert!(!args.check);
        assert_eq!(args.role.map(AppRole::from), Some(AppRole::SignIn));

        assert!(parse(&["webhook", "--base-name", "x"]).is_err());
        assert!(parse(&["--base-name", "x", "webhook"]).is_err());
        assert!(parse(&["webhook", "--role", "envoy"]).is_err());
    }

    #[test]
    fn login_tokens_create_takes_at_most_the_maximum_expiry() {
        let args = |days: &str| {
            Cli::try_parse_from([
                "mintswarm-server",
                "login-tokens",
                "create",
                "--provider",
                "token",
                "--name",
                "ci",
                "--expires-in",
                days,
            ])
        };
        assert!(args("36500").is_ok());
        let refused = args("36501").expect_err("past the maximum is refused");
        assert_eq!(refused.kind(), ErrorKind::ValueValidation);
        assert_eq!(refused.exit_code(), i32::from(login_tokens::REFUSED));
    }

    #[test]
    fn a_failed_log_writer_fails_the_run() {
        let failed = MainError::Serve(ServeError::Writer {
            reason: "it panicked",
        });
        assert_eq!(exit_code("webhooks", Err(failed)), ExitCode::FAILURE);
        assert_eq!(exit_code("webhooks", Ok(())), ExitCode::SUCCESS);
    }
}
