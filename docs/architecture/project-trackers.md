# The project's trackers

A project's work lives on its trackers. Each tracker has a role, tracking or source, and names the tracker mapping it uses: a factory setting that maps mintswarm's kinds, components, lifecycle states, verdicts, short title and fields onto what the tracker offers. This document describes the roles and targets, the mapping documents, the lifecycle states fixed in code, intake trust in `trust.yaml`, the two actions documents, and where and how the settings documents are read. The design is in [#900](https://github.com/mintswarm/mintswarm/issues/900), §5 to §8, on top of [#892](https://github.com/mintswarm/mintswarm/issues/892), §5; the project record that lists the trackers is described in [The project record](projects.md).

## Where it lives

- [`crates/config/src/documents.rs`](../../crates/config/src/documents.rs): `MappingDocument`, the typed mapping document, and `TrustDocument` and `RepositorySettingsDocument`, the typed `trust.yaml` and repository settings documents.
- [`crates/config/src/homes.rs`](../../crates/config/src/homes.rs): the home table, with the mapping, trust and repository settings document kinds (`DocumentKind::Mapping`, `DocumentKind::Trust`, `DocumentKind::RepositorySettings`), their key prefix, `RECORD_HOMES`, the keys homed in the project record, and `split`, which takes the slug-to-role pairs.
- [`crates/config/src/trust.rs`](../../crates/config/src/trust.rs): `IntakeTrust` and `TrustPermission`, the permission rule, `Action::home`, and `RoleActionTable`, the actions naming App roles, beside the legacy `Trust` and `ActionTable`.
- [`crates/config/src/project_config.rs`](../../crates/config/src/project_config.rs): `load_project_config`, `load_tracker_mapping` and `read_project_settings`, which read the mappings, `trust.yaml` and the repository settings documents at the settings location, and `read_component_names`, which reads the component names at the definitions location.
- [`crates/config/src/app_roles.rs`](../../crates/config/src/app_roles.rs): `role_installation`, which resolves an App role for a code repository, `unresolved_roles`, which returns the App roles the actions name that resolve to nothing, and `missing_repository_settings`, which returns the code repositories that have no repository settings document.
- [`crates/config/src/mapping.rs`](../../crates/config/src/mapping.rs): `TrackerMapping`, the typed mapping sections: the state in either form as one `StateSettings`, the short title, the verdicts and the fields with each field's mode.
- [`crates/server/src/setup.rs`](../../crates/server/src/setup.rs): `mintswarm-server project setup settings`, the setup step that proposes the settings location and writes the default repository settings documents.
- `RepoView`, in `project_config.rs`: each code repository's view of the loaded config.
- [`crates/runner/src/exec/git/location.rs`](../../crates/runner/src/exec/git/location.rs): `GitLocationReader`, the runner's location reader over its git store, and [`crates/runner/src/tool/field.rs`](../../crates/runner/src/tool/field.rs): `tool field`, which reads its tracker's mapping through it, and [`crates/runner/src/tool/pr_labels.rs`](../../crates/runner/src/tool/pr_labels.rs): `tool pr-labels`, which reads its tracker's mapping through the repository view.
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

- `kinds`: how an issue's kind is read, from issue types or labels. Beside the work kinds it takes two optional entries, `goal` and `idea`, named like the work kinds, by issue type or label, and held beside them. A goal is a milestone-tracking issue that is not work, and using goals as targets and in the UI is planned; an idea is not work either. The two entries are never consulted when an issue's work kind is resolved, so `file-tickets`, `reclassify` and `tool corpus sync` never see them. Without a `goal` entry a project has no goals, and a Goal-typed issue maps to no kind, like any other unmapped type;
- `components`: how an issue's components are read, from labels or a field;
- `state`: where an issue's lifecycle state is kept, and the option name and issue status of each state;
- `plan_verdict` and `decomp_verdict`: where the plan and decomposition assessments' bands are kept;
- `short_title`: where an item's short title is kept;
- `fields`: the field mappings per role.

Fields and options are named, never given by id; the plane resolves a field's name to its id on the tracker's field account and caches it (see [Field ids](#field-ids)).

A mapping holds nothing else: `kind`, `ingest` and `actions` are refused naming their homes, as below, and any other key as an unknown key. The tracker's kind is part of the project record: `kind` in a mapping is refused as a key whose home is the project record. Intake trust is in `trust.yaml` and the actions in `settings.yaml` and the repository settings documents (see [Intake trust](#intake-trust) and [Actions](#actions)): `ingest` or `actions` in a mapping is refused, naming that document and the key as it is written there. A mapping section set in `settings.yaml`, at its root or under `tracker`, is refused, naming `mappings/<mapping-name>.yaml` and the section's key.

`state` takes either of two forms, never both in one block:

- the flat form, `options`: a list of every option, each with a name and an optional issue status, listing the ten lifecycle states by their own names;
- the state-section form, `states` and `extra`: `states` maps a lifecycle state to the option name it writes and the issue status it sets, and a state it does not list writes an option of its own name and leaves the status alone; `extra` lists further options, which mintswarm accepts and reads but never writes.

Both forms take the location keys `source`, `field`, `label` and `status`. A block holding `options` beside `states` or `extra` is refused as holding both forms.

A tracker that names a mapping the settings location holds no document for is refused, naming the tracker and the mapping. When several trackers name it, the error names the first in the record's order.

## Field ids

The plane keeps the ids of the fields its mappings name in its `field_ids` table, the field-id cache (`mintswarm_core::field_ids`):

- **The key.** An entry is keyed, within a project, by the tracker's host, its field account and the field's name, and holds the id and the settings commit of the mapping it was resolved for. The trackers of one account that name one mapping share one entry per field. A project's deletion deletes its entries.
- **The field account.** It is the tracker's `field_account` in the project record, or else the owner of its locator, in ASCII lower case.
- **Which names.** Only the mapping's field-mode names are resolved: those of its `state`, `plan_verdict`, `decomp_verdict` and `short_title`, its `components` block when its `source` is `field`, and its `fields` roles. A labels-mode source asks for nothing and gets no entry.
- **Resolution.** A lookup serves the names stored at its settings commit and resolves every other name in one call, with one token minted from the tracker's installation with the field client's permissions. A name is read from the field values of an issue on the tracker, the one the caller names or else the tracker's highest admitted item, then from the field account's organisation listing. An installation token is usually refused that listing, and a refusal falls through.
- **Unresolved.** A name neither read gives, or a tracker that names no installation, is reported unresolved and logged, naming the project, the tracker and the field, and nothing is stored for it. Setting the field on one issue of the tracker lets the next lookup resolve it.
- **Invalidation.** A lookup at another settings commit of the mapping resolves the name again and replaces its entry. A write refused for an unknown id, one whose error calls for resolving the id again (`field_missing`, `field_recreated` or `write_rejected`), drops the entry through `FieldIdCache::forget_on` while it still holds that id, so the next lookup resolves it.

`FieldIdCache::ids` is the lookup by tracker and settings commit that job binding ([#1181](https://github.com/mintswarm/mintswarm/issues/1181)) calls. Building the cache in `serve` and binding the plane's field writers to it are planned with it.

## Lifecycle states

The lifecycle states are mintswarm's, fixed in code as `LifecycleState`, never listed by settings. There are ten, in lifecycle order: `none`, `queued`, `blocked`, `planning`, `awaiting approval`, `implementing`, `in review`, `awaiting merge`, `escalated` and `done`. A mapping only maps each to an option name and an issue status. `plan approved`, which the approval write still sets, is not a lifecycle state: a mapping lists it as an `extra` option.

## Intake trust

Intake trust says which issues are trusted to enter work: those that carry a trusted label that a trusted actor set. Who wrote the issue does not count. A trusted actor is a person the settings trust, or one of mintswarm's own Apps, the keeper and the bee, whose logins come from their App configs and are never listed. So an issue that either App files with the label is trusted, with no approval. Intake trust is kept at the settings location in `trust.yaml`, a document only the maintainers own, as `ingest`:

- `trusted.labels`: the trusted labels, `mintswarm` in this project. With none, nothing is trusted;
- `trusted.permission`: the least permission on the tracker that the person who set the label needs: `write`, `maintain` or `admin`, `write` when absent, and `none` to turn the permission rule off; any other value is refused;
- `trusted.authors`: an explicit list of logins which, when not empty, replaces the permission rule.

A person is trusted when a non-empty `authors` lists them, whatever their permission. With `authors` empty, a person whose permission is at or above `permission` is trusted, one below it is not, and one whose permission is unknown is not; `none` trusts no person. A `match` key in `ingest` is accepted and not read.

**The permission cache.** The plane caches a person's permission on a tracker in its `trust_permissions` table, keyed by project, tracker key and lower-cased login, and read on a miss with the tracker's installation token (`mintswarm_core::trust_permissions`): an entry is fresh for 15 minutes, a 404 is stored as no access, a failed read is stored as nothing and gives an unknown permission, and a changed or removed tracker drops its entries. The plane's intake reading it is planned ([#2462](https://github.com/mintswarm/mintswarm/issues/2462)).

**The setter.** Who set a label comes from the issue's label events on the tracker, the latest one for that label:

- When it added the label, its actor is the setter.
- The setter is unknown when the latest event removed the label, names no actor, or is missing, and when a later event does not name its label, since that event may be about this one. An unknown setter is never trusted.
- An App is told from a person by its account type, so a person named like an App's slug is not that App. An event a person made through an App has the person as its actor.

**Several trusted labels.** One trusted label with a trusted setter is enough, whoever set the others.

**Making an issue trusted.** A trusted actor sets the label. A label that is already there, set by someone else, must be removed and set again, since setting a label an issue carries changes nothing.

**The text.** A job works from an issue's title and body only while they are accepted text: a trusted actor took them in by setting the trusted label, or wrote them, and no one who is not a trusted actor edited them since. `Trust::accepts` in `crates/config/src/trust.rs` is the rule:

- **The starting point** is the newest event by which a trusted actor set a trusted label the issue still carries, found as the setter is. An issue entering work always needs one. The parent whose text a job is given starts there too, and, when it has none, at its creation, when a trusted actor wrote it.
- **The edits that count.** Every title change and every body edit after the starting point must be a trusted actor's, not only the last one: a trusted edit after one that does not count does not take the text in. After a creation, every edit is after it. An editor the tracker does not name, such as a deleted account, is not a trusted actor.
- **The same second.** Times are whole seconds, so an edit made in the second of the starting event counts as after it, and a title change listed after the label event in the timeline does too. A body edit comes from another list, so its time alone places it.
- **Write access is not enough.** A person who may steer by write access is not a trusted actor unless the intake trust lists them, so their edit of a title or body does not count.
- **A history that trails.** A history that does not account for the text, read twice, gives no answer, which stops the job as a failed read does, unless every known body edit precedes the starting point.
- **An event the tracker does not show.** Newer than a trusted label event, it may be the label's, so that label is no starting point. For a parent judged from its creation, such an event may be a title change that no later read shows, so the text is refused with `issue-text-not-accepted` and the same remedy as an edit: setting a trusted label again starts after it.
- **The reach.** The rule covers the issue and its parent. The decision sections of further ancestors, and the titles and bodies the [tracker corpus](tracker-corpus.md) serves, are trusted by who wrote the item, not by this rule.
- **Whose list judges it.** The intake trust at the work branch's tip judges a new job's issue and parent, and a refresh of the issue; the intake trust at the job's base judges the parent's text in the ancestor decisions (`tool ancestor-decisions`, [Reading](#reading)), which at landing is the merge base.
- **The refusal and its remedy.** An edit that does not count holds the job with `issue-text-not-accepted`, naming the issue, the editor and the time; an event the tracker does not show holds it with the same refusal, naming the issue and the remedy. A trusted actor reads the text as it stands, then removes the trusted label and sets it again, or sets one on a parent that has none, to take the text in. The plane withdraws admission only after a grace period, so the two steps belong close together. Labelling a parent lets it into work too.
- **Where it is judged.** The plane's admission judges the label alone. The text is judged where it is handed to a job: `tool intake-trust` and `tool ancestor-decisions` hand over only the text they judged.

**Renaming a label.** Events are matched by the label's name. If the tracker shows an event under the label's present name, renaming another label to a trusted one trusts every issue on which a trusted actor had set that other label; if it shows the old name, renaming a trusted label makes each of its setters unknown until the label is removed and set again. The same can follow from deleting a label. Whoever may rename or delete labels on the tracker can therefore change which issues are trusted.

Labels and logins are compared ASCII case-insensitively. `trust.yaml` is optional: without it, or without its `ingest`, nothing is trusted.

## Actions

Each decision action is trusted to people and, for `merge` alone, to an App. The actions split between two documents at the settings location, each action in one:

- `settings.yaml` `actions` holds the project's approvals: `approve_plan`, `approve_design` and `approve_decomposition`;
- `repository-settings/<repo-key>.yaml`, one per code repository and keyed by its repo key, holds `actions` with `approve_pr` and `merge`, which act on that repository. It is apart from the repository file `repositories/<repo-key>.yaml`, a factory definition, and actions are never read from the repository file: `actions` there is refused, naming the repository settings document or `settings.yaml`.

A row names `people` and `apps`, both required. `people` is `issue_owner`, `codeowners` or `none`, as each row allows; `issue_owner` admits the issue's owner with write access, or, on an unowned issue, any person with write access, never a bot. `apps` lists App roles, never deployment slugs: `merge` may name only `keeper`, and every other row names none. The `merge` row may also hold `required_checks`, optional and empty when absent: the names of the keeper checks, check runs by its Apps, that must be `success` for a merge when they are on the head; a listed check with no run on the head does not block the merge. The merge guard skips the keeper's check suites and its other check runs, and the landing facts leave out those check runs. No other row may hold `required_checks`. An action in the wrong document is refused, naming the document it belongs in; in a block that holds actions of both, the first misplaced row in key order, the order of the action names, is named, whatever order the block is written in. A row that is absent trusts no one, and so does an absent repository settings document.

An App role named in a row resolves for a code repository to the project's installation of that role on the repository's host whose account is the repository's owner, compared in ASCII lower case. An installation without a role resolves nothing. `unresolved_roles` walks every row of `settings.yaml` and of each repository settings document, and returns one entry per action, code repository and role that resolves to nothing. Actions that were split from `config.yaml` with an App slug that no pair maps are an error, never read as naming no role.

## The settings location

The settings documents, the mappings among them, are read at the project's settings location (see [The record](projects.md#the-record)). By default it is the settings branch. A project may instead choose its main branch for its factory definitions and keep its settings there, also when that branch is its work branch. Settings on a work branch are discouraged, never refused: a fork's work branch would carry them upstream with every pull request. Advising against it in setup and `check` is planned. This project keeps its definitions and settings on its work branch, `master`. The ceiling is read from `ceiling.yaml` at the definitions location, and the permission grants have their home at `permissions/<agent>/<capability>/<name>.yaml` at the settings location, both under `.mintswarm` on `master` for this project ([Permissions](permissions.md#homes)). Only the policy build reads the grants ([Permissions](permissions.md#the-pinned-policy)).

Setup proposes the settings location in a project setup file that names none, with `mintswarm-server project setup settings`: the settings branch, `mintswarm-settings`, at the root of the definitions repository, or the definitions location when the project chose its main branch for its definitions. It never refuses a work branch. It writes a default `repository-settings/<repo-key>.yaml` for each code repository that has none, with `approve_pr` trusted to the code owners and `merge` to the keeper, and never overwrites one. It sends no request and commits nothing. Requiring a repository settings document for each code repository in record validation is planned.

## Reading

A load reads the settings location at one commit:

- `load_project_config` reads every document of the project at the pinned commits of its two locations. It reads each mapping name the record's trackers name once, at the settings commit, however many trackers name it, and gives each tracker's mapping by its tracker key.
- `load_tracker_mapping` reads one tracker's mapping alone at a given settings commit, through the same checks.
- `read_project_settings` reads `settings.yaml`, the mappings, `trust.yaml` and the repository settings documents at one settings commit by the same shape rule, and reads no path outside the settings location. It gives the intake trust, the project and repository actions and the de-admission grace, `pipeline.deadmission_grace_seconds`. It applies the settings-alone checks only, the home, intake trust, actions, mapping section and grace checks, and leaves the component and union checks, which need the definitions, to `load_project_config`: a settings commit it accepts may still fail a pinned load.
- `read_component_names` reads the component names the repository files declare at one definitions commit, from the repository documents or `config.yaml`, refusing a name two files declare, and reads no settings path.

`load_project_config` builds on the same read and check stages as `read_project_settings` and `read_component_names`, so the shape rule, the split of `config.yaml` and every check stay in one place.

Once its checks pass, `load_project_config` gives each code repository a view, `RepoView`: the union of the definitions, repository and settings documents it checked, with the mapping of the repository's tracker merged under `tracker` and `tracker.kind` taken from the record, as one repository config, with the sources of the documents it came from. The repository's tracker is the first whose kind and locator are the repository's host and locator, else the decision tracker. A mapping whose `state` is in the state-section form leaves its `state` out of the view, since the repository config takes the flat form only; `TrackerMapping` reads it in either form. Intake trust and the actions are not in the view: they are read from `trust.yaml` and the actions blocks, which name App roles.

The caller resolves a `ReadPoint` to the settings commit: the location's head, or the commit the read point pins. The plane's field-role reads do so through the [field map state](field-maps.md#read-points), which also tracks each role's entry and its drift. `mintswarm-server tool file-tickets`, the plane's `file_tickets` built-in for one parent, reads the project config at its `--base` commit through the keeper's base-ref reader: the `tracker.kinds` and `tracker.components` of its `--repo` repository's view, and the trusted labels of the intake trust, which every child it files carries. `mintswarm-server reclassify split|check-parent` reads the `kinds` of the mapping of the project's tracker on its `--repo`, for the plan, design and implementation issue types, at its `--base` commit through `load_tracker_mapping`, over the keeper's base-ref reader, which serves only that repository.

Until mintswarm's own files move, a settings commit that holds no `settings.yaml` but holds `config.yaml` is read from `config.yaml` instead. Its `tracker:` block's mapping keys, `kinds`, `components`, `state`, `plan_verdict`, `decomp_verdict`, `short_title` and `fields`, become the mapping `default`, its `tracker.ingest` becomes `trust.yaml`'s `ingest`, and its `tracker.kind` goes to no document. `load_project_config`, `load_tracker_mapping` and `read_project_settings` follow this one rule, whatever `mappings/` holds at that commit, so all three give one mapping at one commit. All three apply it only to a project with one repository and one tracker, and a tracker that names a mapping other than `default` is refused as a missing mapping; `tool corpus sync`, below, reads by it whatever the number of trackers.

`tracker.actions` in `config.yaml` keeps its own check, with App slugs, and is checked so before it is split. Its rows then go to their actions' documents, each App slug mapped to its role through slug-to-role pairs the caller passes. With pairs, a slug no pair maps is refused, naming it. Without pairs, actions that name a slug are left unmapped: the load succeeds, and reading the project's or a repository's actions fails naming the slug.

The plane's admission read is the trust loop's: on each instance it reads each project's settings location at the head of its ref through `read_project_settings`, with the plane's slug-to-role pairs, over the keeper's installation on that location's repository, and reads no path outside it. From that one settings commit it takes the trusted labels and authors of the intake trust, leaving out the permission rule until the plane's intake reads the permission cache, the de-admission grace, the `kinds` of the mapping of each tracking tracker, and the `state`, `short_title` and `components` label pattern of the mapping of the admission tracker, the tracker of the project's first code repository by the rule above, else the decision tracker. Reconcile classifies an item by the `kinds` of the mapping of the tracking tracker its repository is, and an item whose repository is on no tracking tracker gets no kind, so it is never admitted. It caches them by commit, reads the head again every 5 minutes and on a stored push to the location's repository and ref, and reads the settings only at a new head. The component names are read apart, once, at the head of the definitions location's ref through `read_component_names`, and admission records the settings commit in `judged_with`, never the definitions commit.

`mintswarm-server check --project-setup` loads its `--config` file through the transitional split, with the keeper pair from the `--keeper-manifest` App name, and reports each code repository of the project setup with no repository settings document; the `plane-check` gate runs it on this repository's own files.

The runner's built mapping readers are `tool field`, `tool pr-labels`, `tool issue file` and `tool corpus sync`. `tool field` reads the mapping of the project's tracker on its `--repo` at the `--base` commit, `tool pr-labels` reads `tracker.components` from the checkout repository's view at its `--base` commit, and `tool issue file` reads `tracker.kinds` from the mapping of the project's tracker on its `--repo` and `tracker.components` from the checkout repository's view, both at its `--base` commit, all through the git location reader, which serves only the in-tree locations of the checkout's repository. The runner's built intake-trust readers are `tool intake-trust`, which judges one issue's label and text, and its parent's text when asked, with the labels and authors of the project config's intake trust at its `--base` commit, read through the same reader, and leaves out the permission rule, as the plane does until its intake reads the permission cache, `tool ancestor-decisions`, which reads the trusted authors of that intake trust and judges the parent's text by its labels and authors, and `tool corpus sync`. `tool corpus sync` reads `tracker.kinds` and `tracker.ingest.trusted.authors` from `config.yaml` at the head of the settings location's branch through the GitHub repository reads, by the interim rule above alone, whatever the number of trackers in the project setup: it reads no `settings.yaml`, mapping or `trust.yaml`. The one `tracker.kinds` of `config.yaml` types the items of every synced tracker, and a tracker's named mapping plays no part in the corpus. It looks up an author's permission per tracker, on that tracker's own repository, a 404 being none, and caches it for 24 hours in the [tracker corpus](tracker-corpus.md), except on a source tracker without an installation, which is judged by `author_association` with no permission read. They pass no slug-to-role pairs and read no actions. Moving this project's `tracker:` block out of `config.yaml`, the permission lookup of the plane's intake, the readers of actions in the plane and the runner, the runner's assignment path for mappings, field modes and ids ([#1182](https://github.com/mintswarm/mintswarm/issues/1182)), the plane's mapping readers but those that are built (the field-role reads, the admission read, `reclassify` and `tool file-tickets`), and requiring a repository settings document per repository are planned.
