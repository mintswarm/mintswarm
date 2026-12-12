# Approvals

How the control plane judges an approval given on the tracker, binds every artefact the approval covers, and records it. The code is `crates/core/src/approvals/` (judge, write, evaluate) over the renderers and readers of `crates/rules` (`command`, `render/decision`, `output`).

`serve` builds each project's `Evaluator` and `StateSync` with approvals off, for state-sync alone ([state-sync.md](state-sync.md)): neither calls `with_approvals`, so no delivery is reduced for approvals and no approvals cause is evaluated.

## The binding list

An approval package, for a plan, a design or a decomposition, opens with its marker line and its digest line (`Plan sha256: <hex>`, and the same for the other kinds). Its third line opens a hidden block, the binding list, with one line per artefact the approval covers: its kind, the sha256 of its canonical bytes and its artefact number on the issue.

```
<!-- mintswarm: bindings
plan <sha256> <number>
analysis <sha256> <number>
decision <sha256> <number>
-->
```

`command::bindings` reads the list. A package whose list is missing or does not read cannot be approved.

The record of an approval repeats the package's list, unchanged, on the line right after its own digest line. `render::decision::bound` reads a record back: `Bound::Listed` with its entries, or `Bound::DigestOnly` for an old record, one posted before records carried a list, which binds only its digest line's kind and sha256. A list that sits anywhere else, in a note or a fenced block, binds nothing.

## Canonical bytes and the blob table

An artefact's canonical form is `output::canonical` of its text: CRs before each LF removed, trailing CRs and LFs dropped, one LF appended. Every sha256 in a list is the sha256 of the canonical form's UTF-8 bytes, so an artefact served with CRLF line endings or without its final newline binds the same digest.

The canonical bytes of each bound artefact are kept in the plane's blob store, the `mintswarm.blobs` table (`sha256`, `content`, `stored_at`), under their sha256 (`crates/core/src/blob.rs`). The store refuses bytes that do not hash to the claimed digest, and a put of bytes already stored leaves the row as it was.

## The evaluation order

The judge (`approvals::judge`) is pure and reads no artefact. Each `approve` or `reject` a person posts is judged by ordered checks, the first that fails being the refusal:

- checks 1 to 10, from the sender and the issue's state to the current package and the command's target;
- check 11: an `approve` needs the current package to carry a binding list that reads (`NoBindingList`, `BadBindingList`); a `reject` approves nothing and needs no list;
- check 12, applied after judging and before anything is written: each listed artefact's canonical bytes still hash to its entry (`Bytes`).

On the command path, a fresh approval runs:

1. `write::check_and_store`: each listed artefact is read by its number, put in canonical form and its sha256 compared with the entry's. Only when every one matches is each canonical body put into the blob store;
2. the `+1` reaction on the command comment;
3. the record, the commit point, with the answer marker `<!-- mintswarm: answer ID -->` and the repeated binding list;
4. `msw-state` set to the decision's target, and the issue status repaired;
5. the plane's own assignments released;
6. for a plan package with a Mode line, the shadow record's maintainer line and the maintainer's decision in the `decision` artefact.

A rejection skips step 1.

On the label path, a `plan approved` label set by a person is judged by checks 1 to 4, 6, 7 and 11, then runs the same check and store. When it passes, the record has no answer marker and an empty note. When it fails, the label is set back with the reason.

## Answered and retried outcomes

`check_and_store` ends in one of three outcomes:

- stored: every entry matched and every body is in the blob store; the effects go on;
- refused, which is lasting: a sha256 that differs, a listed number with no artefact on the issue (a read that fails as not found), or a put the store refuses. The command is answered with a refusal naming the entry, or the label set back, and nothing else is written. The session posts a new package;
- failed, which may clear: any other read failure, or a store failure. Nothing is written on the tracker. The approvals line of the evaluation carries `retry: true`, the `evaluate` job fails its attempt, and the queue tries it again under `pipeline.retries` ("Retries and re-open" in [job-queue.md](job-queue.md)).

## The decision artefact

Each round's package binds its own `decision` artefact, the one published with that round's package, so its bytes are checked and stored as they stood when the package was posted. Once the record is posted, step 6 edits that artefact to add the maintainer's decision: it is located by the number in the record's `decision` entry, never by the Mode line's link, and it is not checked again, since step 1 checked it. A retried step 6 reads the number from the record and reads the artefact once, for the edit. The plan artefact is never edited.

An old record, with only a digest line and no `decision` entry, writes no decision artefact.

## The tool

`mintswarm-runner tool approval-record` prints the keeper's record exactly as the plane posts it, with the same `decision::record`. It is given the current package's body, the ruling, the approver and the time and, for an approval, reads every listed artefact on the issue and checks its canonical sha256, as check 12 does; it stores nothing. A changed or missing artefact exits 1 and prints nothing.

- With `--answer ID` the record answers command comment ID, and carries its answer marker; without it the record answers no command, as for an approval given outside the tracker.
- The note is the command's own: with `--command PATH`, the command comment's body, the tool takes the note the plane reads from it, and the command must be the ruling's. `--note TEXT` gives the note itself.

The session's `msw-record-approval` skill posts the tool's output as the keeper.

## The keeper's merge

A factory pull request is approved by a GitHub review, never by a comment. `keeper::merge` (`crates/core/src/keeper/merge.rs`) runs on a pull request evaluation, over the facts the caller read, and decides with `keeper::checks::evaluate`. It works in this order:

1. Each `Approve` comment by a person gets one hint reply, keyed `<!-- mintswarm: answer <comment id> -->`, linking the pull request's files page, where the review is given. It is posted once, a merged pull request included, and no merge follows from it.
2. A merged pull request is the completion pass: when a keeper merge-ready record names its head, its assignees are released, and its head branch is read once, with no retry, since the merge is older than the run (step 8). Nothing else is posted.
3. A pull request that is not merge-ready gets a merge refusal only when an approval is in play: it is open and has an `APPROVED` review. Nothing is minted.
4. A merge-ready pull request is read again, waiting while GitHub works out whether it is mergeable. A head other than the evaluated one is refused with `HeadNotApproved`. Otherwise every fact `evaluate` judges is read again: the linked issue and its `msw-state`, the reviews, the review threads, the requested reviewers, the approval groups (the CODEOWNERS file at the base branch's current tip, over the changed files), each approver's role on the repository, and the check runs, the check suites and the statuses at the head. Only the base config is kept from the caller (the repository, the base branch, `tracker.ingest`, and the `approve_pr` and `merge` rows), with the empty `same_shape`. `evaluate` then runs again on those fresh facts. A failing guard, a pull request field that changed, or a base tip other than the one the caller read the CODEOWNERS file at (`ChangedDuringChecks`), is refused, and no record, token or merge follows. The keeper bypasses the ruleset, so GitHub does not check its merge again.
5. The merge-ready record, `<!-- mintswarm: merge ready -->`, names the head on its `Head:` line, the approving reviews and the checks guard 5 judges. It is posted once per head, so a run after a crash between the record and the merge posts no second one.
6. One merge token is minted for the call, the squash merge is pinned to the head and titled `<title> (#N)`, and the token is dropped. A moved head is refused with `HeadNotApproved` and a merge GitHub refuses with `NotMergeable`. A failure that may have landed is answered by the read-back, never by a second merge.
7. The read-back: merged at the recorded head releases the pull request's assignees; merged at another head is reported and releases nothing.
8. The head branch is read back, each read with the keeper's read-only repository token (`contents` and `metadata` read). While it still reads it is read again up to 5 times, the retry delay apart, as GitHub deletes it shortly after the merge, and is then reported `kept`. A read that finds nothing is `deleted` only when the base branch then reads and a second head read still finds nothing: a missing branch and a read the credential cannot make answer alike, so a refused read is never taken for a deletion. Any other failed read is `unknown`. The merge stands whatever is found; the same read follows `tool land`'s merges, which print it as a `head_branch:` line.

The merge token is an installation token of the keeper App with `Permissions::merge` only, scoped to the one repository (`GitHubTracker::merge_token`, through `keeper::land::TrackerToken`). Every other write uses the narrower decision-write token.

A merge refusal, `<!-- mintswarm: merge refused <head sha> -->`, lists each reason as its `Reason::summary`. It is posted once per head and reason set: it is skipped only when the keeper's latest refusal at that head already has the same body, so a reason set that comes back after another one is posted again.

The outcome maps onto the job table's `ReviewPr` wait:

| Outcome | Events |
| --- | --- |
| merged | `PrApproved`, then `Merged` (`MergedHeadMatches`) |
| merged at another head | `PrApproved`, then `Merged` (`MergedHeadDiffers`), escalated as `MergedHeadMismatch` |
| head moved after the record | `PrApproved`, then `HeadMoved`, back to `ReviewPr` |
| refused after the record | `PrApproved`, then `MergeRefused`, escalated |
| refused before the record, or not ready | none; the next evaluation decides |

Each run also gives one JSON line, `evaluator: keeper-merge`, whose `head_branch` is `deleted`, `kept` or `unknown` for a merged outcome and `null` for any other.

## Planned

Switching approvals on in `mintswarm-server`, and running the keeper's merge on pull request evaluations, are planned ([#570](https://github.com/mintswarm/mintswarm/issues/570)).
