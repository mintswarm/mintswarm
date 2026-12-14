# The project record

A project is what the plane serves: one or more code repositories, the trackers its work lives on, the hosting App installations they use, where its factory definitions and settings are kept, its memory store and its decision tracker. This document describes the record, the tables that keep it, how `mintswarm.yaml` is reconciled into them, and how an event's repository is routed to its project. The design is in [#892](https://github.com/mintswarm/mintswarm/issues/892), §4, with the trackers' targets and mappings and the App roles in [#900](https://github.com/mintswarm/mintswarm/issues/900), §5. The trackers' roles, their mapping documents and where those are read are described in [The project's trackers](project-trackers.md).

## Where it lives

- [`crates/domain/src/project.rs`](../../crates/domain/src/project.rs): `ProjectRecord`, built only by `ProjectRecord::new` or `ProjectDraft::into_record`; `ProjectDraft`, which checks every invariant of the record except the required settings location; and their parts: `CodeRepository`, `Tracker`, `Installation`, `AppRole`, `Location`, `MemoryStore`, `Owner` and `ProjectMode`. `MappingName` and `TrackerKey` are in [`ids.rs`](../../crates/domain/src/ids.rs).
- [`crates/config/src/plane.rs`](../../crates/config/src/plane.rs): the `projects:` entries of `mintswarm.yaml`, each parsed straight into a `ProjectRecord` and its priority settings, `priority_scores`, `priority_knee` and `phase2_guard`, which go into `PlaneConfig.priority` and not the record, and order its claims as [the claim order](job-queue.md#claim-order) describes. The entry's keys are listed in [`crates/server/README.md`](../../crates/server/README.md#the-settings).
- [`crates/config/src/setup.rs`](../../crates/config/src/setup.rs): the project setup file, parsed into a `ProjectDraft` (see [The setup file](#the-setup-file)).
- [`crates/core/src/projects.rs`](../../crates/core/src/projects.rs): `ProjectRoutes`, the map from a repository to its project, and [`projects/reconcile.rs`](../../crates/core/src/projects/reconcile.rs), the reconcile of the records into the tables.
- The tables come from the migration `crates/core/migrations/mintswarm/migrations/20261203193607_plane.up.sql`.
- [`crates/core/src/testing/project.rs`](../../crates/core/src/testing/project.rs): valid records for tests.
- [`crates/server/src/setup_memories.rs`](../../crates/server/src/setup_memories.rs): `mintswarm-server project setup memories`, which creates the store branch as the bee and the two rulesets as the envoy user.
- [`crates/server/src/setup_landing.rs`](../../crates/server/src/setup_landing.rs): `mintswarm-server project setup landing`, which requires `mintswarm/landing` and the `required_ci` checks on a work branch through a ruleset made as the envoy user.
- [`crates/core/src/pins.rs`](../../crates/core/src/pins.rs): the [pins](#pins) of a work item, with the `pin` handler in [`executor/pin.rs`](../../crates/core/src/executor/pin.rs).

## The record

- **Identity.** A project id, unique in the plane, a display name, the id by default, and an optional owner, a person or an organisation by GitHub numeric id.
- **Mode.** `observed`, `owned` or `released`. It is not a key of `mintswarm.yaml`: a record from the file is `observed`, and the stored mode is never changed by a reconcile.
- **Weight.** The project's share of the work, positive.
- **Code repositories,** keyed by a repo key unique in the project, each with its host, its `owner/name`, an optional installation and its work branch. A project may have none.
- **Trackers,** keyed by a tracker key unique in the project, each with its kind, its locator (`owner/name` on GitHub), its role, `tracking` or `source`, the name of the tracker mapping it uses, a `MappingName` under the same one-path-component rule as a tracker key, its target, and an optional field account and installation. A source tracker's target is the tracker key of the tracking tracker it sends its work to; a tracking tracker has none. At least one tracker has the tracking role.
- **Installations,** each a host, an installation id, the account the App is installed on and an optional App role, `bee`, `keeper` or `sign-in`, by which settings name the App. Every installation id the record names elsewhere is one of them. An installation without a role resolves no App role, so it is trusted for no App action.
- **Locations.** The factory definitions and the factory settings, each a repository, a ref and a path, and the memory store, a backend, a repository and a branch. A location's repository may be any repository, not only a code repository. The setup step `mintswarm-server project setup memories` creates the memory store's branch as the bee, as an orphan branch, and the two rulesets that protect it as the envoy's signed-in user: `mintswarm-memory-store`, which only the keeper bypasses, by merging a PR, and `mintswarm-memory-change-branches`, which keeps `mintswarm-memory-change/*` to the bee.
- **Decision tracker,** the tracker every Decision issue is filed on, one with the tracking role.

The role is optional on installations for now, and making it required is planned (`role-required`). Once [#911](https://github.com/mintswarm/mintswarm/issues/911) lands and the plane resolves roles to the installed Apps, an installation of `mintswarm.yaml` needs `role` added to stay trusted for App actions such as the keeper's merge.

### Invariants

`ProjectDraft::new` checks these, in this order, and the first that fails is the error: no two repositories share a repo key; no two trackers share a tracker key; no two repositories share a host and locator, and no two trackers a kind and locator, compared in ASCII lower case; there is a tracker, and one has the tracking role; the decision tracker is a tracker and not a source tracker; then, tracker by tracker, a source tracker names a target (`SourceWithoutTarget`), a tracking tracker names none (`TargetOnTracking`), and the target is a tracker of the project (`UnknownTarget`) and not a source tracker (`TargetIsSource`); every installation id named is among the installations for its host; no two installations share a host and id; no two installations on one host and account, compared in ASCII lower case, hold the same App role (`DuplicateRoleInstallation`), installations without a role never counting; the weight is positive; each location's ref and the memory branch are valid branch names; and each location's path is relative. The settings location takes part in these checks when it is named. `ProjectRecord::new` runs the draft's checks and then refuses a draft without a settings location with `SettingsLocationMissing`, which names `locations.settings`.

### The setup file

The project setup file, `.mintswarm/dogfood/project-setup.yaml` while mintswarm is dogfooded, stands in for a project's record and has two readers, `load_project_setup` and `.mintswarm/dogfood/project-setup.py`, held to one case table. Its repository entries take `required_ci`, optional: the names of the CI checks github-actions posts on every pull request into the repository's work branch, which the keeper's merge guard requires ([Approvals](approvals.md#the-keepers-merge)). When the key is absent the names are `[gates]`, the default `DEFAULT_REQUIRED_CI` in `crates/domain/src/setup.rs` defines, and `required_ci: []` means that no particular CI check is required. The repository entries of `mintswarm.yaml` take the same key, with the same rules. Its tracker entries take `role` (`tracking` when absent), `mapping` (`default` when absent) and `target`. It may omit `locations.settings`, which the setup step `mintswarm-server project setup settings` fills in, and it then loads as a `ProjectDraft` that makes no record.

The setup step `mintswarm-server project setup landing` creates the ruleset `mintswarm-landing` on `refs/heads/<work_branch>` of one repository, as the envoy's signed-in user, with the keeper App as its one bypass actor, in pull-request mode. It requires `mintswarm/landing` from the keeper App and exactly the repository's `required_ci` names, each tied to the `app.id` of the github-actions run the bootstrap check found for it, so that only checks that run on every pull request are required and no App id is a constant. The bootstrap check comes first, before any sign-in or write: with a keeper read token, each of those checks must have a run by its App completed within the last seven days on a pull request into the work branch, since GitHub offers a check tied to an App only once that App has posted it recently. The step exits 0 when done, 2 when refused before anything is written, a failed bootstrap check among the refusals, and 1 for any other failure ([the full list](../../crates/server/README.md#requiring-the-landing-check-on-the-work-branch)). It needs the plane's skipped poster running ([Approvals](approvals.md#the-keeper-module)), or every person's pull request into the work branch stays pending, and does not prove that it is.

## The tables

All are in the `mintswarm` schema. Hosts, kinds and roles are stored by their names, such as `github`.

- **`projects`** holds one row per project: `project_id`, `name`, `owner_kind` and `owner_id` (both set or both null), `mode` (`observed` by default), `weight`, `decision_tracker` and `row_version`. Its legacy `repo`, `host` and `installation_id` columns are nullable and empty, and nothing writes them: they go once migration floors exist. `jobs` and `item_dag_nodes` reference `projects`.
- **`installations`** holds one row per installation, keyed by `(host, installation_id)`, with its `account` and its `role`, null when none is given and otherwise `bee`, `keeper` or `sign-in` by a CHECK. It is plane-wide: several projects may name one installation.
- **`project_repositories`** holds a project's code repositories, keyed by `(project_id, repo_key)`, with `host`, `repository`, `installation_id`, `work_branch` and `required_ci`. A unique index on `(host, lower(repository))` keeps a repository to one project. `work_branch` is nullable, though reconcile always writes one. `required_ci` is a nullable `text[]`: NULL when the record's repository lists no required CI checks, which reads as the default, and an empty array for `required_ci: []`.
- **`project_trackers`** holds a project's trackers, keyed by `(project_id, tracker_key)`, with `kind`, `locator`, `field_account`, `installation_id`, `role`, `mapping` and `target_tracker_key`, null on a tracking tracker. The target is plain text, neither a foreign key nor checked against the role: the record checks it. A unique index on `(kind, lower(locator))` keeps a tracker to one project.
- **`project_locations`** holds a project's `definitions`, `settings` and `memories` rows, keyed by `(project_id, kind)`, with `host`, `repository`, `installation_id` and `ref`. A location row has a `path` and no `backend`; the memory store's has a `backend` and no `path`, and its `ref` is its branch.

The child tables reference `projects` with `ON DELETE CASCADE`.

The up migration creates the tables, with the legacy `repo`, `host` and `installation_id` columns of `projects` nullable and empty. The down migration drops every table.

`project_trackers.target_tracker_key` and `installations.role` are both nullable: a tracking tracker has no target, and an installation without a role resolves no App role.

## Reconcile

At start the leader reconciles the records of `mintswarm.yaml` with `projects::reconcile`, in one transaction, after the migrations:

1. It refuses, before writing anything, two records that name one repository in any role, a record that names a repository a stored project outside the file names, in any role, two records that give one installation two accounts, and two that give it two App roles, a role given in one and absent in the other counting as two (`InstallationRole`). Each error names both projects.
2. It upserts `installations` by host and id; a stored account and role take the file's, and the row is written only when the account differs or the role is distinct, null compared as a value.
3. A project without a row is inserted as `observed`. A stored project's name, owner, weight and decision tracker are updated only when they differ; its mode is left.
4. Each project's repositories by repo key, trackers by tracker key, with their targets, and locations by kind are compared with the stored rows. Rows that are gone or changed are deleted for every project first, then the new and changed rows are written, so a repository may move between keys or projects in one run.
5. A stored project's `row_version` rises by one when anything of it changed. A second run on the same file writes nothing.

Projects the file no longer names are left as they are, and keep their repositories.

## Routing

`ProjectRoutes` maps every repository a project names, by host and `owner/name` folded to ASCII lower case, to the project: its code repositories, its trackers' locators, its definitions and settings locations and its memory store. One project may name a repository in several roles; two projects naming one repository give `SharedRepository`, which names the repository and both projects.

The routes are built from the records on every instance, leader or standby, before `serve` binds, and they are the one place an event's repository maps to its project:

- **Ingest** resolves each delivery's repository before it is stored. A delivery from a repository no project names is dropped and reported; one that names no repository, such as `ping`, is stored.
- **Senders.** `ProjectSenders` keeps each project's trusted authors by project id and classes a sender by the project its event's repository routes to.
- **Trust.** Each project's trust loop reads `.mintswarm/config.yaml` at the head of its first code repository's work branch, and sets the project's senders and admission settings by project id. A project with no code repository has no trust loop. `serve` does not start when it serves a project with a code repository and cannot load the keeper App, whose key it reads once at start and holds in memory only; with no such project it starts without the keeper.

## Pins

A work item's pins are the commits every job of it reads at, taken by its entry job `pin` before `prepare` runs ([#892](https://github.com/mintswarm/mintswarm/issues/892), §5.4). `pin_item` in `crates/core/src/pins.rs` takes them outside any lock, through a `PinHost`, the hosting reads of any repository the record names (`GitHubPinHost` as the keeper App on GitHub):

- **A base per code repository,** the head of its work branch.
- **The definitions and settings commits.** A location in tree (`ProjectRecord::in_tree`: in a code repository, on its work branch) takes that repository's base; a location out of tree takes the head of its ref at the moment of pinning.
- **The reads.** `load_project_config` reads the definitions and settings at those commits, with the stage files `stages/<stage>.md` (`STAGE_FILES` in `crates/config`) beside the single files, and `trust.yaml` and each code repository's `repository-settings/<repo-key>.yaml` at the settings commit, each optional. It is given no App slug pairs, so actions a `config.yaml` split names by slug stay unmapped in the pinned config.
- **Blobs and rows.** Every distinct file read is put into the blob store, and each document read gives one `job_config` row with its location, document name, path, commit and sha256; an optional document or file absent at its commit, `trust.yaml`, a repository settings document, a single file or a stage file, gets a row with a null sha256 under the path read, which `ProjectConfig::trust_document`, `ProjectConfig::repository_settings_documents` and `SingleFile.path` keep. Documents split from one `config.yaml` share its path and sha256 and stay apart by name.
- **The program.** The pin lists the definitions location at the definitions commit, through `PinHost::list_files`, which on GitHub reads only the location's own subtree (`git/trees`, walked one path segment at a time and then read recursively), so the size of the code repository around it plays no part. It selects the document set with `document_set` (the `.yaml` files under `pipelines/`), parses each document, and compiles them with no packs against `LoadContext::from_config` of the pinned config, so a `$setting` reference resolves against the settings commit ([Pipelines](pipelines.md#the-check-tool)). It compiles twice: first with a placeholder sha256 for every listed file it has not read, then, after reading the project files the first program's manifest references, with their sha256s, so it reads only the pipeline documents and the files the program references, and an unreferenced file under the location is never read. The program's canonical bytes are put into the blob store under their sha256, which `work_item_pins.program_sha256` records (`ItemPins::program`); with no pipeline document it is null. The pipeline documents themselves get no rows and no blobs.

`PgPins::insert` writes the pins (`work_item_pins`), the bases (`work_item_bases`) and the rows (`job_config`) in one locked transaction, only when the item has none, so the first writer wins and config pushed to any location afterwards changes nothing. They are deleted with the work item. `PgPins::get` reads them back.

A failed pin holds the item `queued` with nothing written, with its class logged as a `pin_failed` job-log event (see [The plane executor](job-queue.md#the-plane-executor)):

- **Refused.** Pipeline definitions that do not compile, or a pipeline document that is not UTF-8 YAML, is `pipeline_invalid`, and a pipeline document with a non-empty `imports` sequence is `pipeline_imports`, since imported packs are not fetched yet ([#1255](https://github.com/mintswarm/mintswarm/issues/1255)). The event's body lists the errors. Either refuses the `pin` job, by [the never-retry class](job-queue.md#retries): it is never retried or re-opened and raises no escalation. The job stays and blocks `prepare` until a person cancels or deletes it, the item stays `queued`, and nothing re-pins it after a definitions fix.
- **Retried.** Every other cause is retried as before: a rate limit or a transport error after the host's wait, and a permanent failure, such as a missing required document, an inaccessible repository, an unknown project, a pipeline document or a referenced file above GitHub's 1 MB inline limit or a truncated subtree listing (`read_too_large`), five minutes later. An exhausted `pin` job is re-opened, never escalated.

All pins move together, and only through `PgPins::repin`, which replaces every pin, base and row of the item and the program sha256 in one locked transaction. The stale-plan check at plan approval that calls it is planned.
