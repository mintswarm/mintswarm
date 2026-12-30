# Field maps

The plane keeps a drift state for each field role of each tracker of a project. It reads a role's mapping at the role's read point, checks every read and write of the role's field passively, reports drift only inside mintswarm, and runs a drifted scope on the role's default. This document describes the `field_maps` table, the read points, the passive checks and their findings, fallback, clearing, and how the store writes. The design is [#299](https://github.com/mintswarm/mintswarm/issues/299), §4.3 to §4.5; the mappings themselves are described in [The project's trackers](project-trackers.md#the-mapping-document).

## Where it lives

- [`crates/core/src/field_maps.rs`](../../crates/core/src/field_maps.rs): the model, the pure evaluator `evaluate`, `pass_check`, `covering` and `scope_of`, the operator check's `operator_findings` and `fail_check`, the canonical entry and its sha256, `PinnedLocations`, `resolve` and `resolve_head`, which resolves any role at the head of the settings location, the wrappers `read_role`, `read_role_observed` and `observe_write`, `read_resolved_observed`, which reads under a mapping the caller resolved once and gives the `FieldRead` the tracker answered, and the `OperatorWarnings` sink with `TracingWarnings`.
- [`crates/core/src/field_maps/postgres.rs`](../../crates/core/src/field_maps/postgres.rs): `PgFieldMaps`, the store in Postgres, with every SQL text it sends in `field_maps/sql.rs`.
- The table comes from the migration `crates/core/migrations/mintswarm/migrations/20261204153634_field_maps.up.sql`.
- [`crates/core/tests/field_maps.rs`](../../crates/core/tests/field_maps.rs): the evaluator's tests; [`crates/core/tests/field_maps_pg.rs`](../../crates/core/tests/field_maps_pg.rs): the Postgres tests, and [`crates/core/src/field_maps/postgres/unanswered_test.rs`](../../crates/core/src/field_maps/postgres/unanswered_test.rs) those of the answer limit and of the transactions that roll back.

Priority's reads ([#323](https://github.com/mintswarm/mintswarm/issues/323)) are a live consumer: each pass of the `priority_read` job resolves the `priority` role once and reads every due issue through `read_resolved_observed`, so all of them are checked and recorded under one sha256, and stores the `FieldRead` each read gave so a changed mapping re-resolves it with no tracker request ([Priority reads](job-queue.md#priority-reads)). The size writes and read-back ([#314](https://github.com/mintswarm/mintswarm/issues/314)) and the admission reads are planned consumers. The operator's admin commands, `project fields setup`, `check` and `status` ([#313](https://github.com/mintswarm/mintswarm/issues/313), [the server's README](../../crates/server/README.md#a-trackers-issue-fields-and-field-roles-project-fields)), are a consumer too: `check` lists each field role's options with the operator's token and records the result, `PgFieldMaps::check_passed` for a pass and `PgFieldMaps::check_failed` for findings, and `status` prints the rows.

## The table

One `field_maps` row per (`project_id`, `tracker_key`, `role`):

- `config_sha256`: the sha256 of the canonical form of the role's `fields.<role>` entry in the tracker's mapping, its JSON with every object's keys sorted, so a change elsewhere in the mapping does not touch it;
- `config_source`: what the project record decided about where the entry is read when it was last read: the settings location's repository and path and the mapping name the tracker names;
- `config_commit` and `config_at`: the settings commit the row was last moved to, and the time of the read that last moved the row to its current commit and source: the pin time for a `PinnedBase` role, the clock reading for a `WorkHead` one. A later read at the same commit and source does not move it;
- `options`: each option name with the last option id a read observed;
- `drift`: the drift entries reported under `config_sha256`, as a JSON array;
- `state`: `unverified`, `ok` or `drifted`;
- `checked_at`: when a read or write last checked the role; `full_checked_at`: when an operator check last passed;
- `revision`: raised on every change of `drift`, `state`, `options` or the config columns, never by a `checked_at` stamp alone;
- `checked_revision`: the revision the last operator check wrote, passing or failing, null before any.

The only foreign key is to `projects`, `ON DELETE CASCADE`. Reconcile replaces a `project_trackers` row whenever it changes ([projects.md](projects.md)), so a reference to it would wipe the state, and arm its reports again, on an unrelated change. The rows of a tracker key removed from a project stay, never read again, until the project goes.

## Read points

A role's read point is fixed in code ([`ReadPoint`](../../crates/domain/src/role.rs)). `resolve` reads the role's entry there through `load_tracker_mapping`:

- **`PinnedBase`**, as `size`: at the work item's pinned settings commit, through `PinnedLocations`, a location reader over the item's settings rows in `job_config` and the blob store. A path at the pinned commit maps to its row's sha256 and the sha256 to its bytes, with no host call. A path pinning did not read reads as absent, and so do one it read and found missing and one that has only a definitions row; a tracker or mapping the project record gained after the pin is therefore refused, and the reading is unresolved. A row whose blob is missing is a resolve error. The read point's time is the item's `pinned_at`.
- **`WorkHead`**, as `priority`: at the head of the settings location. The plane's clock is read first, then the head. When the row's `config_commit` is that head and its `config_source` is what the project record decides now, the entry comes from the blob store under the row's `config_sha256`, so a tracker the record points at another mapping, or no longer names, is read again at the same head; a row that tracks the role as off at that head and source gives no reading at once, and no blob or mapping file is read. Otherwise it is read through the hosting integration, and its canonical bytes, exactly the bytes hashed, are put in the blob store. The read point's time is that clock reading.

An absent or `off` entry gives no reading, but is tracked as a mapping of its own, as the next section describes.

## Tracking the config

The row is read without a lock; for a `PinnedBase` item the same statement reads its `pinned_at`. Then, by the sha-then-age rules:

- **Under the row's sha256**, a read is observed whatever its age. A read of another commit or source, at either read point, moves `config_commit`, `config_source` and `config_at` forward when its time is no older than `config_at`, and keeps the drift.
- **Under another sha256, no older than `config_at`**, the row is reset silently: `unverified`, no drift and no options, with no event and no warning. The read is then observed against the new row.
- **Under another sha256, older than `config_at`**, the read comes from a stale mapping. It is evaluated for that read alone and does not write the row, so a stale mapping never resets it. `observe_write` still sends the field write to the tracker; only its result is not recorded.
- **With no row**, the row is inserted.

`PgFieldMaps::track_config` makes each of these writes in one upsert that checks the age again under the row's lock.

**A role that is off.** Before `resolve` returns no reading for an absent or `off` entry, it tracks the read under one fixed sha256, that of the canonical JSON text `"off"`, with the read's commit, source and time. A mapped entry is a JSON object, so its sha256 is always a different one. The rules above then give:

| Case | Result |
| --- | --- |
| An off read no older than `config_at`, row under another sha256 | The row is reset under the off sha256, which closes its drift. |
| An off read older than `config_at`, row under another sha256 | Nothing is written. |
| An off read, row under the off sha256 | The commit, source and time move forward when the commit or source differs and the read is no older. Otherwise nothing is written. |
| An off read with no row | Nothing is written, since there is no drift to close. |
| A mapped read older than `config_at`, row under the off sha256 | The read is stale and records nothing, so it does not reopen the drift. |
| A mapped read no older than `config_at`, row under the off sha256 | The row is reset under the new sha256, and drift is reported afresh. |

The write does not depend on active drift: otherwise nothing would record that the role is off, and an older pin could open drift afterwards. A failed write makes `resolve` fail, as one for a mapped entry does.

**Known exceptions.** The rules trust that a later time means a newer mapping. In these cases the row does not follow the newest mapping for a while; they are accepted.

| Case | What happens | What ends it |
| --- | --- | --- |
| **No row yet.** The first off read wrote nothing. | An older pin that still maps the role inserts the row, and its drift opens. | The next off read no older than `config_at`. |
| **A rewound branch, role off.** The role is off at a commit, mapped at a later one, and off again because the settings branch went back. | The second off read is at the row's commit, so `config_at` stays at the first. A read pinned at the mapped commit resets the row and may open drift. | The next off read no older than `config_at`, such as one pinned after the rewind. |
| **A rewound branch, role mapped.** The role is mapped at a commit, off at a later one, and mapped again because the settings branch went back. | `config_at` stays at the first mapped read in the same way. An off read pinned at the later commit resets the row and closes live drift. | The next mapped read no older than `config_at`, such as one pinned after the rewind. It resets the row again, and drift it finds is reported as new. |
| **Pin times out of order.** An item's settings head is read before its `pinned_at` is stamped, so of two items pinned at about the same time, the one with the older commit can get the later time. | The older mapping counts as the newer one. If it maps a role that is now off, it can reopen drift; if it has the role off, it can close live drift. Reads from the other item are then ignored as older. | The first read of the newer mapping whose pin time is no older than the late pin's. Reopened drift also closes when a check clears it. |

Two more notes follow from the same rules:

- A rewind between two different mappings of a `PinnedBase` role behaves as the two rewind cases above do, and ends the same way.
- Two `WorkHead` reads that overlap a settings change can store the older head with the later time. The next read corrects it.

## Passive checks

Every read and write through `read_role` and `observe_write` is checked by `evaluate`. A `FieldError::Field` result is a finding; so is a read whose value the map does not name (`option_unmapped`), whose option id a read recorded under another mapped name (`option_renamed`), or that holds a labels conflict. A transport or `Exhausted` error is no finding and records nothing.

The current adapters return a value the map does not name as `Err(OptionUnmapped)`, with no name and no id, so a renamed option shows passively as a nameless `option_unmapped`. `option_renamed` is found by the operator check, or by an adapter that returns the value it saw.

## Findings and fallback

A passive check's finding is reported once per `config_sha256`: one `field_map_drift` event in the [job log](job-log.md#subjects), with the job that read or wrote as its subject and a body naming the tracker key, role, finding, option, issue and `config_sha256`, and one operator warning through the `OperatorWarnings` sink, which in the plane is a warning in [the plane's log](metrics.md#the-planes-log), after the commit. No tracker issue or comment is written about drift. An operator check's findings go to the command's output, with no `field_map_drift` event and no operator warning.

A mapping finding is identified by its finding and option; `labels_conflict` by its issue. Each `drift` entry holds `finding`, `option`, `issue`, `issues`, `since_revision`, `reported_at`, `opened_at` and `cleared_at`, its times in whole microseconds since the Unix epoch. `reported_at` is when the entry was first reported, and `opened_at` when it was added or last came back; an entry stored without `opened_at` reads as opened at its `reported_at`. A cleared entry stays listed, with `cleared_at`, as the marker that it was reported; when its finding comes back under the same sha256 it is revived silently, with a new `since_revision` and a new `opened_at`. `drift` is so bounded by the (finding, option) pairs and the conflicting issues, and resets with the sha256.

The Control API's `ListWarnings` lists the open entries, those with no `cleared_at`, of the trackers the project still has, as [The open warnings](control-api.md#the-open-warnings) describes.

The scope a finding puts in fallback, where the consumer uses the map's default (§4.3):

| Finding | Scope |
| --- | --- |
| `field_missing`, `field_recreated` | the whole role |
| `option_missing`, `option_renamed`, named `option_unmapped` | that option, for reads |
| nameless `option_unmapped` | the issues it lists |
| `write_rejected`, `option_missing` | that option, for writes |
| `labels_conflict` | that issue |

The nameless `option_unmapped` lists each issue it holds a fallback for, with the revision it was added at. An issue leaves the list when it next reads cleanly, and the entry clears when the list empties, on any operator check, passing or failing, or on a config change. `PgFieldMaps::scope` gives the scope that covers a read of an option on an issue.

`state` is `drifted` while any mapping finding is active, and returns to `unverified` when the last one clears; only a passing operator check sets `ok`, and a failing one sets `drifted` and `checked_revision`. `labels_conflict` never changes `state`.

## Clearing

- A successful read or write of the field clears the whole-role findings; reads in a whole-role fallback still call the tracker, and a failed one gives the default with source `default`.
- A successful read or write of an option clears that option's findings.
- An issue that reads cleanly leaves the nameless entries and clears its `labels_conflict`.
- A passing operator check clears every mapping finding, sets `ok`, `full_checked_at` and `options`, and sets `checked_revision` to the raised revision; a config change resets the row.
- A failing operator check, `PgFieldMaps::check_failed`, records its findings, adding them or reviving them with a new `since_revision`, and clears every active mapping finding they do not hold, nameless entries included, since a full listing replaces what passive reads could not name; `labels_conflict` stays. It writes the listed names' ids to `options` and keeps the recorded id of every mapped name the listing misses, so a rename found once is found again by the next check. It sets `drifted`, raises the revision, sets `checked_revision` to it and `checked_at`, and leaves `full_checked_at` alone.

Two rules order an observation against newer state. `read_role` and `observe_write` read the row's revision once, without a lock, before they call the tracker, and the observation is judged against that revision read:

- **The ordering rule.** A success clears an entry, or an issue's place in one, only when its `since_revision` is at or below the revision read. Anything added or revived after that read may have been found by a tracker call that answered after this one, so it stays.
- **The check rule.** An observation whose revision read is below `checked_revision` read it before the last operator check committed, so its tracker call may have overlapped the check, and it records nothing.

## Writes and locks

- A clean observation, one that changes nothing but `checked_at`, takes one transaction with one conditional update that stamps `checked_at` only while `revision` and `config_sha256` are those read, and leaves `revision` alone, so concurrent clean reads do not defeat each other. When it matches nothing, a locked write has happened since the read, and the observation records nothing more.
- Any other observation takes one READ COMMITTED transaction: it sets the lock wait, reads `statement_timestamp()` once, locks the row `FOR UPDATE`, records nothing under another sha256 or for a revision read below `checked_revision`, evaluates against the locked row, updates it when anything changed, and appends its events last, as the job log's [`append_in` contract](job-log.md#the-append_in-contract) asks.
- `track_config`, `check_passed` and `check_failed` are short transactions of their own.

A transaction that writes nothing to keep rolls back and returns its connection to the pool: the locked path when the row is gone, under another sha256, or the observation records or changes nothing; a conditional update that matched nothing; a `track_config` that wrote nothing; and a `check_passed` or `check_failed` that finds the row gone or under another sha256.

Every write runs in a [`LimitedTx`](job-queue.md#the-postgres-store), which sets the transaction's `lock_timeout` to `FIELD_MAPS_LOCK_WAIT`, one second unless `PgFieldMaps::with_lock_wait` sets another, which in the locked path also bounds the job log's head lock. A timeout is a recording failure, `PgFieldMapsError::Lock` from `check_passed`, `check_failed` and `track_config`.

Each answer, of a statement and of the commit, is waited for no longer than the lock wait and the queue's [answer margin](job-queue.md#the-postgres-store), 21 s by default, where a silent server once kept the call waiting for ever. A missing answer is `PgFieldMapsError::Unanswered`, and the connection is closed. A commit that got no answer may have happened (`PgFieldMapsError::may_have_committed()`): an observation whose commit got none gives `Recorded::Unconfirmed`, with no finding reported and no operator warning raised, since what it wrote may be recorded or not: on the locked path the row change and its `field_map_drift` events, on the clean path the `checked_at` stamp. It is not a failure that recorded nothing. The only clock is Postgres's `statement_timestamp()`; the times a locked transaction stores, `config_at` aside, are its one reading bound back as a parameter.

## Readings never block

`read_role` and `observe_write` always give a reading:

- `Unset`, `Mapped` with the option, or `Fallback` with the default, its source (`default`, or `unreadable` when what was read could not be used) and the finding;
- `LastGood` after a transport error, the caller's last good value, recorded as unreadable; the default with no finding when the caller has none;
- `Unresolved` when the mapping cannot be resolved: a host error at the head, a blob or pins error, an item without pins, or a refused tracker. It carries the caller's last good value, as unreadable; without one no value is known, and the consumer treats the read as an unset field until the mapping resolves. No role-level default exists outside the mapping, so none is invented.

A recording failure gives the reading evaluated against the unlocked row. Both failures are warnings in [the plane's log](metrics.md#the-planes-log) and record nothing. A read of the row waits no longer than the answer limit above, 21 s by default, before it is a recording failure; an observation whose commit got no answer gives the same reading as `Recorded::Unconfirmed`, with a warning of its own that it may be recorded. Nothing is written to the tracker when the mapping cannot be resolved.

Only the operator's admin commands, in `crates/server/src/project_fields`, list a field's options. No other plane code names the `FieldCatalogue` trait, `field_options` or `label_options`, or imports `mintswarm_domain::field::*`, and a scan in each crate's own tests checks it: `crates/core/tests/field_maps.rs` over `crates/core/src`, and `crates/server/tests/field_catalogue.rs` over `crates/server/src`, which exempts that module only. Resolving a field's id by its name stays in the tracker adapter.
