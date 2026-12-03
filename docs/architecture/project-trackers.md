# The project's trackers

A project's work lives on its trackers. Each tracker has a role, tracking or source, and names the tracker mapping it uses: a factory setting that maps mintswarm's kinds, components, lifecycle states, verdicts, short title and fields onto what the tracker offers. This document describes the roles and targets, the mapping documents, the lifecycle states fixed in code, and where and how the settings documents are read. The design is in [#900](https://github.com/mintswarm/mintswarm/issues/900), §5 and §6, on top of [#892](https://github.com/mintswarm/mintswarm/issues/892), §5; the project record that lists the trackers is described in [The project record](projects.md).

## Where it lives

- [`crates/config/src/documents.rs`](../../crates/config/src/documents.rs): `MappingDocument`, the typed mapping document.
- [`crates/config/src/homes.rs`](../../crates/config/src/homes.rs): the home table, with the mapping document kind (`DocumentKind::Mapping`, `Scope::Mapping`), its key prefix, and `RECORD_HOMES`, the keys homed in the project record.
- [`crates/config/src/project_config.rs`](../../crates/config/src/project_config.rs): `load_project_config` and `load_tracker_mapping`, which read the mappings at the settings location.
- [`crates/config/src/state.rs`](../../crates/config/src/state.rs): the state section of a mapping, `StateSection`.
- [`crates/domain/src/ids.rs`](../../crates/domain/src/ids.rs): `MappingName` and `TrackerKey`; [`crates/domain/src/project.rs`](../../crates/domain/src/project.rs): `Tracker` and `TrackerRole`; [`crates/domain/src/projection.rs`](../../crates/domain/src/projection.rs): `LifecycleState`; [`crates/domain/src/role.rs`](../../crates/domain/src/role.rs): `ReadPoint`.

## Roles and targets

Every tracker in the project record has one of two roles:

- **`tracking`**: mintswarm tracks the project's work on it. It writes lifecycle states and verdicts, files children and decisions, posts packages and records, and reads the hand-over label. A tracking tracker needs a mapping that covers kinds and state.
- **`source`**: a tracker mintswarm reads but never writes, links included. Its items become work only through a tracking item that refers to them, and its content is data, never a decision or a steer.

A source tracker names a **target**, the tracker key of the tracking tracker its work goes to; a tracking tracker names none. Every project has at least one tracking tracker, and its decision tracker is one of them. The project record checks these rules (see [Invariants](projects.md#invariants)). Probing each tracker against its mapping and its App's permissions in setup and `check` is planned.

## The mapping document

A mapping is kept at the settings location as `mappings/<mapping-name>.yaml`, keyed by its mapping name. Each tracker names the mapping it uses, `default` in the setup file when it names none. Trackers that name one mapping share it, as the repositories of one GitHub organisation share its issue types and fields. A tracker that differs names another mapping and never overrides one.

Its sections sit at its root, and all of them are optional, so a mapping with no sections loads and maps nothing:

- `kinds`: how an issue's kind is read, from issue types or labels;
- `components`: how an issue's components are read, from labels or a field;
- `state`: where an issue's lifecycle state is kept, and the option name and issue status of each state;
- `plan_verdict` and `decomp_verdict`: where the plan and decomposition assessments' bands are kept;
- `short_title`: where an item's short title is kept;
- `fields`: the field mappings per role.

Fields and options are named, never given by id; resolving names to the ids of an account is planned.

A mapping holds nothing else: `kind`, `ingest` and `actions` are refused naming their homes, as below, and any other key as an unknown key. The tracker's kind is part of the project record: `kind` in a mapping is refused as a key whose home is the project record. Intake trust and the action table stay in `settings.yaml`, as `tracker.ingest` and `tracker.actions`: `ingest` or `actions` in a mapping is refused, naming `settings.yaml` and the key as it is written there. A mapping section set in `settings.yaml`, at its root or under `tracker`, is refused, naming `mappings/<mapping-name>.yaml` and the section's key.

`state` takes either of two forms, never both in one block:

- the flat form, `options`: a list of every option, each with a name and an optional issue status, listing the ten lifecycle states by their own names;
- the state-section form, `states` and `extra`: `states` maps a lifecycle state to the option name it writes and the issue status it sets, and a state it does not list writes an option of its own name and leaves the status alone; `extra` lists further options, which mintswarm accepts and reads but never writes.

Both forms take the location keys `source`, `field`, `label` and `status`. A block holding `options` beside `states` or `extra` is refused as holding both forms.

A tracker that names a mapping the settings location holds no document for is refused, naming the tracker and the mapping. When several trackers name it, the error names the first in the record's order.

## Lifecycle states

The lifecycle states are mintswarm's, fixed in code as `LifecycleState`, never listed by settings. There are ten, in lifecycle order: `none`, `queued`, `blocked`, `planning`, `awaiting approval`, `implementing`, `in review`, `awaiting merge`, `escalated` and `done`. A mapping only maps each to an option name and an issue status. `plan approved`, which the approval write still sets, is not a lifecycle state: a mapping lists it as an `extra` option.

## The settings location

The settings documents, the mappings among them, are read at the project's settings location (see [The record](projects.md#the-record)). By default it is the settings branch. A project may instead choose its main branch for its factory definitions and keep its settings there, also when that branch is its work branch. Settings on a work branch are discouraged, never refused: a fork's work branch would carry them upstream with every pull request. Advising against it in setup and `check` is planned. This project keeps its definitions and settings on its work branch, `master`.

## Reading

A load reads the settings location at one commit:

- `load_project_config` reads every document of the project at the pinned commits of its two locations. It reads each mapping name the record's trackers name once, at the settings commit, however many trackers name it, and gives each tracker's mapping by its tracker key.
- `load_tracker_mapping` reads one tracker's mapping alone at a given settings commit, through the same checks.

The caller resolves a `ReadPoint` to the settings commit: the location's head, or the commit the read point pins.

Until mintswarm's own files move, a settings commit that holds no `settings.yaml` but holds `config.yaml` is read from `config.yaml` instead. Its `tracker:` block's mapping keys, `kinds`, `components`, `state`, `plan_verdict`, `decomp_verdict`, `short_title` and `fields`, become the mapping `default`, and its `tracker.kind` goes to no document. Both entry points follow this one rule, whatever `mappings/` holds at that commit, so they give one mapping at one commit. It applies only to a project with one repository and one tracker, and a tracker that names a mapping other than `default` is refused as a missing mapping.

Moving this project's `tracker:` block out of `config.yaml`, the `trust.yaml` and actions documents, and readers in the runner and the plane are planned.
