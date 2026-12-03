# The project record

A project is what the plane serves: one or more code repositories, the trackers its work lives on, the hosting App installations they use, where its factory definitions and settings are kept, its memory store and its decision tracker. This document describes the record, the tables that keep it, how `mintswarm.yaml` is reconciled into them, and how an event's repository is routed to its project. The design is in [#892](https://github.com/mintswarm/mintswarm/issues/892), §4.

## Where it lives

- [`crates/domain/src/project.rs`](../../crates/domain/src/project.rs): `ProjectRecord`, built only by `ProjectRecord::new`, which checks the record's invariants, and its parts: `CodeRepository`, `Tracker`, `Installation`, `Location`, `MemoryStore`, `Owner` and `ProjectMode`.
- [`crates/config/src/plane.rs`](../../crates/config/src/plane.rs): the `projects:` entries of `mintswarm.yaml`, each parsed straight into a `ProjectRecord`. The entry's keys are listed in [`crates/server/README.md`](../../crates/server/README.md#the-settings).
- [`crates/core/src/projects.rs`](../../crates/core/src/projects.rs): `ProjectRoutes`, the map from a repository to its project, and [`projects/reconcile.rs`](../../crates/core/src/projects/reconcile.rs), the reconcile of the records into the tables.
- The tables come from the migration `crates/core/migrations/mintswarm/migrations/20261205000000_project_record.up.sql`, on top of `projects` from `20261128000000_projects`.
- [`crates/core/src/testing/project.rs`](../../crates/core/src/testing/project.rs): valid records for tests.

## The record

- **Identity.** A project id, unique in the plane, a display name, the id by default, and an optional owner, a person or an organisation by GitHub numeric id.
- **Mode.** `observed`, `owned` or `released`. It is not a key of `mintswarm.yaml`: a record from the file is `observed`, and the stored mode is never changed by a reconcile.
- **Weight.** The project's share of the work, positive.
- **Code repositories,** keyed by a repo key unique in the project, each with its host, its `owner/name`, an optional installation and its work branch. A project may have none.
- **Trackers,** keyed by a tracker key unique in the project, each with its kind, its locator (`owner/name` on GitHub), its role, `tracking` or `source`, its mapping name, and an optional field account and installation. At least one has the tracking role.
- **Installations,** each a host, an installation id and the account the App is installed on. Every installation id the record names elsewhere is one of them.
- **Locations.** The factory definitions and the factory settings, each a repository, a ref and a path, and the memory store, a backend, a repository and a branch. A location's repository may be any repository, not only a code repository.
- **Decision tracker,** the tracker every Decision issue is filed on, one with the tracking role.

## The tables

All are in the `mintswarm` schema. Hosts, kinds and roles are stored by their names, such as `github`.

- **`projects`** holds one row per project: `project_id`, `name`, `owner_kind` and `owner_id` (both set or both null), `mode` (`observed` by default), `weight`, `decision_tracker` and `row_version`. Its earlier `repo`, `host` and `installation_id` columns are kept nullable and empty: the interim narrowing rule refuses dropping a column an applied migration created, so they go once migration floors exist. `jobs` and `item_dag_nodes` reference `projects`.
- **`installations`** holds one row per installation, keyed by `(host, installation_id)`, with its `account`. It is plane-wide: several projects may name one installation.
- **`project_repositories`** holds a project's code repositories, keyed by `(project_id, repo_key)`, with `host`, `repository`, `installation_id` and `work_branch`. A unique index on `(host, lower(repository))` keeps a repository to one project. `work_branch` is null only on a row carried over from the earlier columns.
- **`project_trackers`** holds a project's trackers, keyed by `(project_id, tracker_key)`, with `kind`, `locator`, `field_account`, `installation_id`, `role` and `mapping`. A unique index on `(kind, lower(locator))` keeps a tracker to one project.
- **`project_locations`** holds a project's `definitions`, `settings` and `memories` rows, keyed by `(project_id, kind)`, with `host`, `repository`, `installation_id` and `ref`. A location row has a `path` and no `backend`; the memory store's has a `backend` and no `path`, and its `ref` is its branch.

The child tables reference `projects` with `ON DELETE CASCADE`.

The up migration carries each earlier `projects` row into one `project_repositories` row keyed `<owner>--<name>`. The down migration fills the earlier columns from each project's first repository by repo key, and fails for a project with no repository or whose first repository names no installation.

## Reconcile

At start the leader reconciles the records of `mintswarm.yaml` with `projects::reconcile`, in one transaction, after the migrations:

1. It refuses, before writing anything, two records that name one repository in any role, a record that names a repository a stored project outside the file names, in any role, and two records that give one installation two accounts. Each error names both projects.
2. It upserts `installations` by host and id; a stored account takes the file's.
3. A project without a row is inserted as `observed`. A stored project's name, owner, weight and decision tracker are updated only when they differ; its mode is left.
4. Each project's repositories by repo key, trackers by tracker key and locations by kind are compared with the stored rows. Rows that are gone or changed are deleted for every project first, then the new and changed rows are written, so a repository may move between keys or projects in one run.
5. A stored project's `row_version` rises by one when anything of it changed. A second run on the same file writes nothing.

Projects the file no longer names are left as they are, and keep their repositories.

## Routing

`ProjectRoutes` maps every repository a project names, by host and `owner/name` folded to ASCII lower case, to the project: its code repositories, its trackers' locators, its definitions and settings locations and its memory store. One project may name a repository in several roles; two projects naming one repository give `SharedRepository`, which names the repository and both projects.

The routes are built from the records on every instance, leader or standby, before `serve` binds, and they are the one place an event's repository maps to its project:

- **Ingest** resolves each delivery's repository before it is stored. A delivery from a repository no project names is dropped and reported; one that names no repository, such as `ping`, is stored.
- **Senders.** `ProjectSenders` keeps each project's trusted authors by project id and classes a sender by the project its event's repository routes to.
- **Trust.** Each project's trust loop reads `.mintswarm/config.yaml` at the head of its first code repository's work branch, and sets the project's senders and admission settings by project id. A project with no code repository has no trust loop.
