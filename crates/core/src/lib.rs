//! The mintswarm control plane's library: the store, scheduler, ingest, event log and tracker
//! adapters that the server binary wires together, and the plane's start under its leader lock.
//! [`projects`] routes a repository to the project that names it and reconciles the projects of
//! `mintswarm.yaml` into the database.
//! [`keeper_client`] is the keeper's client for the tools that act as the keeper: comments posted
//! once, files read at a commit through the tracker, and the tracker a decomposition's children
//! are filed on. [`file_tickets`] is the plane's built-in `file_tickets`, which files an approved
//! decomposition's children as the keeper. [`reclassify`] re-types a split
//! implementation issue as a plan, and checks a parent's type, as the keeper. [`github_status`] stores the GitHub
//! component states the status poll reads, and the outages it finds. [`job_log`] is the job log:
//! the append-only log of job events, sequenced across the whole log, deduplicated on the
//! runner's outbox position, notified on `msw_job_log` and folded into summaries after 90 days.
//! [`facts`] is the plane's facts table: the append-only store of the facts it is given, one
//! row per exact copy of a record, in commit order, kept apart from the job log.
//! Its [`FactsServiceImpl`](facts::FactsServiceImpl) serves the fact feed,
//! `mintswarm.facts.v1.FactsService`, over it. [`telemetry_sink`] is the plane's store of the
//! runners' `Telemetry` samples, each runner's kept for a 15-minute window, its latest always,
//! until the runner has sent nothing for the expiry.
//! [`totals`] is the plane's running totals: each instance's counters and fixed-bucket
//! histograms in memory, flushed to a shared table under its `service.instance.id` and start
//! time, and every live instance's series read back, with expiry.
//! [`assigner`] runs the assigner pass on every instance, and [`runner_link`] answers a runner's
//! `Hello`, `Claim` and `Heartbeat` from the job queue and stores an observer's events and blobs
//! through the job log and the blob store. [`runner_service`] holds the plane's
//! `RunnerService`: the relaxed development service `serve` hosts behind its
//! `development_runner` setting, and the credential handler that mints bee tokens narrowed to an
//! intention. [`registry`] keeps the registered runners, their
//! registration tokens, their revocation and their capability history. [`pins`] pins a work
//! item's commits and reads its definitions and settings at them through the hosting
//! integration. [`field_maps`] keeps each field role's drift state, reads a role at its read
//! point, checks every field read and write passively and falls back to the role's default.
//! [`cla`] stores the CLA signatures found on a project's pull requests and the time each of
//! their commits was first seen. [`priority`] holds the `priority_changed` event and the effective
//! level's encoding in `jobs.priority`. [`observe`] holds the Control API's project, item and
//! pull reads, served from the work-item DAG's lock-free reads, and [`control`] its
//! `ControlService`, a console session's directive writes over the job queue's locked writes and
//! the `actions` table. [`intake`] holds its `IntakeService`, the ticket drafts a client writes
//! and checks, and submits to be filed as the keeper in the project's tracker repository, and the
//! private `api_write` the rules the writes of `ControlService`, `IntakeService` and
//! `AttentionService` share. [`runs`] holds the pipeline engine's state tables, its runs, frames,
//! counters, revisions, resources, limits, ownership and pending events, written under the job
//! queue's lock with every write of a run fenced by its ownership epoch, and the Control API's
//! review log read over its revisions. [`reply`] settles a work item's question sets from one
//! person's reply in one locked transaction, with the message it carries and the person's drafts.
//! [`attention`] holds the Control API's `AttentionService`: the attention list and an item's
//! attention, read lock-free over the open interaction jobs, and the responses, drafts and
//! permission answers, served over the reply and item rules stores' locked writes.
//! [`warnings`] reads the
//! open warnings, the field drift and GitHub outages the Control API lists.
//! [`action_endpoints`] is the action endpoint table: for each `ActionKind` of §12, the
//! `permissions()` function its endpoint needs, the least role it is offered to, whether the
//! endpoint accepts a user token (R11), and whether a person is ever offered it.
//! [`accepted_states`] keeps each project's accepted ownership states of its default branch and
//! settings location up to date on pushes, with drift, and gives their config owners.
//! [`availability`] decides each action's availability for a caller on an item, a pull request
//! or a repository, with its fallback URLs, CODEOWNERS ownership at accepted states, the envoy's
//! grants cache and the per-request loader. [`admin_window`] holds the admin window's rules for actions: the
//! endpoint admin rows, an action's purpose, the confirm hook and the window step an admin
//! action performs under the session's row lock. [`admin_check`] is the admin check: whether a
//! session may perform a plane administration action on a repository, as an installation or
//! repository administrator or a bootstrap operator, after recomputing the accepted states.
//! [`user_writes`] makes the GitHub writes a person starts with their user token, keeping a user
//! action record of each, and [`echo_links`] links each webhook echo of those writes to its
//! record before ingest appends it.
//! [`ext`] holds the extension traits, `Tenancy`, `AuthProvider` and `SecretStore`, with their
//! self-hosted implementations: one tenant, and the encrypted, versioned SecretStore in
//! Postgres, written in the caller's transaction. [`auth_store`] keeps
//! the plane's auth records, identities, sessions, GitHub links, static login tokens and the
//! rest, in that transaction too. [`auth_service`] holds the plane's `AuthService`: the login
//! providers it serves, the token login provider among them, the login and session RPCs, and the
//! session check every guarded handler calls first. [`app_keys`] reads the bee's and the
//! keeper's private keys from the SecretStore entries `apps` names, and builds their token
//! clients from them. [`probe`] is the project probe: the check of one project's record and
//! locations through the hosting reads before work starts, every failure reported per check,
//! with a serves report per tracker. [`trust_permissions`] is intake trust's collaborator
//! permission cache: a person's permission on a project's tracker, read with the tracker's
//! installation token and kept for 15 minutes.
//! [`field_ids`] is the field-id cache: the ids of a tracker mapping's field-mode fields,
//! resolved from their names per field account and kept per settings commit.
//! [`plane_source`] builds the plane source repository's merge commit and ancestry reader from
//! the plane's settings alone, with its own token or none.

pub mod accepted_states;
pub mod action_endpoints;
pub mod admin_check;
pub mod admin_window;
mod api_write;
pub mod app_keys;
pub mod approvals;
pub mod assigner;
pub mod attention;
pub mod auth_service;
pub mod auth_store;
pub mod availability;
pub mod blob;
pub mod cla;
pub mod control;
pub mod echo_links;
#[cfg_attr(
    not(all(test, feature = "pg-tests")),
    expect(dead_code, reason = "only tests call the writer until #1253 lands")
)]
mod engine_writer;
pub mod executor;
pub mod ext;
pub mod facts;
pub mod field_ids;
pub mod field_maps;
pub mod file_tickets;
pub mod github_status;
pub mod intake;
pub mod item_dag;
pub mod job_log;
pub mod keeper;
pub mod keeper_client;
mod limited;
pub mod migrations;
pub mod mint;
pub mod observe;
pub mod permissions;
pub mod pins;
pub mod plane;
pub mod plane_source;
pub mod priority;
pub mod probe;
pub mod projects;
pub mod queue;
pub mod reclassify;
pub mod registry;
pub mod reply;
pub mod runner_link;
pub mod runner_service;
pub mod runs;
pub mod state_sync;
pub mod store;
pub mod telemetry_sink;
pub mod testing;
pub mod totals;
pub mod tracker;
pub mod trust_permissions;
pub mod user_writes;
pub mod warnings;
pub mod watch;
