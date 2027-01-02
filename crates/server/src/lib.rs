//! The mintswarm control-plane server. [`serve`] runs the control plane under its leader lock
//! with its health routes, the webhook receiver and the API listener, and [`webhooks`] is the
//! receiver for the GitHub Apps' webhooks, which the `webhooks` subcommand drains to a log
//! file, one JSON line per delivery. [`auth_edge`] is the HTTP edge's `/auth/` routes, which
//! `serve` answers beside the receiver. [`check`] holds the live checks of the plane's own files,
//! which the `check` subcommand runs on the files given as arguments, and [`control_api`] is the
//! Control API's identity and OpenAPI document. [`token`] mints an
//! installation token for one repository as the bee or the keeper, which the `token` subcommand
//! prints alone on stdout. [`comment`] posts a body from a file as one comment as the keeper,
//! which the `comment` subcommand does, printing the comment's URL. [`assign`] assigns an
//! issue to its owner, or releases the plane's assignments, as the keeper, which the `assign`
//! and `release` subcommands do; they and [`comment`] resolve their repository against the
//! project records [`records`] loads from `--config` or `--project-setup`. [`request_review`] requests a pull request's review from a
//! covering set of its code owners, as the keeper, which the `request-review` subcommand does.
//! [`pr`] reads a pull request's PR snapshot, [`label`] adds a
//! label with the re-add rule or removes one, and [`check_run`] sets a check run on a pull
//! request's head or a commit of it, each as the keeper, which the `pr snapshot`, `label add|remove` and
//! `check-run` subcommands do; [`pr`] also closes and reopens a pull request, which `pr
//! close|reopen` do. [`workflow_runs`] approves a pull request's workflow runs that wait on a
//! head, and [`review`] posts one review by the keeper's posting rule, as the keeper, which the
//! `workflow-runs approve` and `review post` subcommands do. [`reclassify`] re-types a split implementation issue as a plan,
//! and checks that a parent is a plan or a design issue, as the keeper, which the `reclassify
//! split` and `reclassify check-parent` subcommands do. [`project_fields`] creates a tracker's
//! missing issue fields and options, checks its field roles and its settings location, and
//! prints its field roles' states, with the operator's own token, which the `project fields
//! setup|check|status` subcommands do. [`setup`] fills in a project setup file's settings location
//! and writes the default repository settings documents, after reading each code repository's
//! fork status with the operator's token, which the `project setup settings` subcommand does;
//! [`setup_fork`] gives its finding for a fork when no tracker has the tracking role, the fork
//! whose settings branch it proposes, and its advice on a fork's work branch. [`setup_memories`] creates the memory store branch as the bee
//! and its two rulesets as the envoy's signed-in user, which the `project setup memories`
//! subcommand does, and [`setup_landing`] requires `mintswarm/landing` and the always-run CI
//! checks on a repository's work branch through a ruleset made as that user, which the `project
//! setup landing` subcommand does. [`setup_apps`] creates the installation's sign-in, keeper and
//! bee Apps through GitHub's manifest flow, stores their secrets in the SecretStore and writes
//! their references into the plane's settings, which the `setup apps` subcommand does, with a
//! report for each creation step and `--recover` for an App left without stored credentials or
//! settings; `setup app-report` prints one such report for the dogfood script.
//! [`setup_apps_webhook`] sets or checks each App's own webhook URL and secret, which the `setup
//! apps webhook` subcommand does, and [`setup_ownership`] shows a
//! branch's rules and the config owners, then writes `installation.ownership` and records the
//! first accepted state once the host operator types `yes`, which the `setup ownership`
//! subcommand does. [`cla`] moves the plane's CLA records between its database and the files
//! `tool cla check` reads and prints, which the `cla rows`, `cla record` and `cla mark-evidence`
//! subcommands do. [`login_tokens`] creates, revokes, removes and lists the static login tokens
//! of the plane's token login providers, which the `login-tokens create|revoke|remove|list`
//! subcommands do, and [`confirm`] uses a host confirmation's one-time code to open its session's
//! admin window for its purpose, once the host operator types `yes`, which the `confirm`
//! subcommand does. [`secret`] loads a file's bytes, such as an App's private key, into the
//! SecretStore as a new version of one entry, which the `secret set` subcommand does.
//! [`migrate_check`] checks the migration tree on disk against the tree at a merge base read
//! through git, which the `migrate check` subcommand does.
//! [`facts_import`] loads the fact journal's day files into the plane's facts table, which the
//! `facts import` subcommand does. [`tool`]
//! runs the plane's jobs and built-ins for one subject, as the keeper
//! where they write: `tool file-tickets` files an approved decomposition's children, `tool
//! land`, through [`land`], lands a pull request through the keeper's land operation, `tool
//! close-issue` closes an issue a merged pull request delivered or another issue replaced, `tool
//! settle-threads` resolves a pull request's settled review threads before approval is asked, and
//! `tool tag-release` tags a release on a commit of the work branch.
//! Every subcommand writes the warnings raised while it runs to stderr, through
//! [`mintswarm_domain::process_log`]. [`build_commit`] checks the build commit the binary was
//! built from, which [`BUILD_COMMIT`] holds and [`VERSION`], the version output, shows.

pub mod assign;
pub mod auth_edge;
pub mod build_commit;
pub mod check;
pub mod check_run;
pub mod cla;
pub mod comment;
pub mod confirm;
pub mod control_api;
pub mod facts_import;
pub mod label;
pub mod land;
pub mod login_tokens;
pub mod migrate_check;
pub mod pr;
pub mod project_fields;
pub mod reclassify;
pub mod records;
pub mod request_review;
pub mod review;
pub mod secret;
pub mod serve;
pub mod setup;
pub mod setup_apps;
pub mod setup_apps_webhook;
mod setup_envoy;
pub mod setup_fork;
pub mod setup_landing;
pub mod setup_memories;
pub mod setup_ownership;
pub mod state_sync;
pub mod token;
pub mod tool;
pub mod webhooks;
pub mod workflow_runs;

/// The build commit: the full commit id this binary was built from, given to the build in
/// `MINTSWARM_BUILD_COMMIT` and checked by `build.rs`, or `None` for a build without one. The
/// descent gate reads it.
pub const BUILD_COMMIT: Option<&str> = {
    let commit = env!("MINTSWARM_BUILD_COMMIT");
    if commit.is_empty() {
        None
    } else {
        Some(commit)
    }
};

/// [`BUILD_COMMIT`] as the commit id the descent gate checks, `None` for a build without one.
pub fn build_commit() -> Option<mintswarm_domain::ids::RevId> {
    BUILD_COMMIT.map(|commit| mintswarm_domain::ids::RevId(commit.to_owned()))
}

/// The version output: the package version, followed by the build commit in brackets when there
/// is one, as [`build_commit::version_line`] makes it.
pub const VERSION: &str = env!("MINTSWARM_SERVER_VERSION");
