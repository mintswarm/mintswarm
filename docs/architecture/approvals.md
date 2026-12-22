# Approvals

How the control plane judges an approval given on the tracker, binds every artefact the approval covers, and records it, and how its keeper merges the factory pull requests a person approved. The code is `crates/core/src/approvals/` (judge, write, evaluate) and `crates/core/src/keeper/` (evaluate, rerequest, merge, pipeline_pull, skipped) over the renderers and readers of `crates/rules` (`command`, `render/decision`, `output`).

Both modules live in `serve`: it builds each project's `Evaluator` with `with_approvals()` and `with_keeper(<work branch>, <bee logins>)`, and its `StateSync` with `with_approvals()`, so every delivery is reduced for approvals and the keeper beside state-sync ([state-sync.md](state-sync.md)), and the number's one `evaluate` job runs the approvals evaluation on an issue's approvals cause and the keeper's evaluation on a pull request's cause.

## The approvals module

- **Triggers.** A delivery that may hold or change a decision (`approvals::trigger::reduce`): a comment created or edited on the issue, its close or reopen, and the `plan approved` label added or removed, in labels mode; a newly posted approval package by the plane itself opens the wait. The sweep, at `serve`'s start and on each of its runs, plans the evaluation, with the approvals cause beside the sweep cause, of every open trusted issue that is `awaiting approval` or `plan approved` or was updated since the last sweep's listing ([item-dag.md](item-dag.md#the-sweeps-rules)), so a command posted while `serve` was down is judged when it starts. The one-shot `mintswarm-server approvals --repo <owner/name> <issue>…` plans the same pair for each issue it names, a `reconcile` job and the `evaluate` job it blocks, for a running `serve` to run.
- **Effects.** For each command a person posts and for a `plan approved` label, in the order of "The evaluation order" below: the `+1` reaction on the command, the keeper's approval or rejection record, the answer to a refused command, a `help` or a near miss (`<!-- mintswarm: answer ID -->`), or the label set back with its reason, `msw-state` set and the issue status repaired, the plane's own assignments released, and, for a plan package with a Mode line, the shadow record's maintainer line and the maintainer's decision in the `decision` artefact. A late decision, a command posted while the issue was `awaiting approval` and judged after `msw-state` moved on, writes its reaction, its record and, for a plan, the shadow line and the decision artefact, but no value, status or release, so nothing a later stage set is undone. The session records the facts of each record (`docs/architecture/metrics.md`, "Who records what").
- **Closed issues.** A closed issue is skipped once it is read, on every cause, the sweep's and its own close included: nothing past the issue is read, no command is judged, and no value, status, record, answer, set-back, assignment, release or artefact is written, so a recorded decision is not completed and its status is not repaired. Its line's `outcome` is `skipped`, with the detail `the issue is closed`. A reopened issue is evaluated as any open one is.
- **Identity.** Every write is the keeper App's, with its token of the tracker's write set, the union of the permissions of the clients that token serves: the decision-write set (`issues` and `pull_requests` write, `metadata` read) with `checks` and `statuses` read. A command counts only from the issue's owner with write access, or, on an unowned issue, from any person with write access, never a bot. The owner is the issue's author when a person filed it, or else the author of its nearest person-filed ancestor; an issue with neither is unowned. The wait on an unowned issue is assigned to its root code owners: the individual logins of the last CODEOWNERS rule whose pattern covers every path (`*`, `**` or `/**`), read at the work branch head, teams, e-mail owners and bots left out. A command the plane answered only with the no-owner refusal is judged again, and answered only if it now passes. The plane's own logins, the bee's among them, are never trusted for an approval, and a command one of them posts is judged as a bot's.

## The keeper module

- **Pipeline pull requests.** `keeper::pipeline_pull::is_pipeline_pull` is the one rule for a pull request a mintswarm pipeline lands: its head branch is under `mintswarm/` (the slash included) and its author is the bee, compared with each bee login with or without `[bot]`, ignoring case. The bee logins are the bot logins of the bee configs `serve` loads at start (`bee_configs`). The engine replaces the rule once it derives pipeline pull requests from the compiled program, and the success post (`keeper::landing_success`, "The keeper's merge" and "The land operation" below) reuses it.
- **Triggers.** A delivery about a pull request: `opened`, `reopened`, a retarget (`edited` whose payload has `changes.base`, which the normaliser marks with the `base_changed` detail; any other edit plans nothing), a review submitted, a review dismissed, whoever sent it (GitHub names the pusher, often the bee, as the sender of a dismissal a push caused), a review comment, a review thread resolved or reopened, whoever did it, the plane's own Apps included (the bee resolves most threads, and the evaluation writes to none), a conversation comment, a push (`synchronize`), `ready_for_review`, the hold label, and a completed check suite for each pull request it names. Every sweep, at `serve`'s start, hourly and after a delivery that may have been lost, plans the pull request cause for every open pull request. The one-shot `mintswarm-server approvals --repo <owner/name> --pr <n>…` plans each named pull request's `evaluate` job alone.
- **Effects.** `keeper::evaluate` reads the pull request once, and skips one that is gone. With bee logins loaded, a pull request that is not a pipeline pull request goes to the skipped poster (below), and nothing else is read. Otherwise one whose head names no issue is skipped; when it is an open, non-draft pipeline pull request, the "Review again" rule below runs first, on its own reads of the reviews, the requested reviewers and the role of each person with a dismissed review who is not requested now. Only a linked pull request waits for its mergeability to settle, reading again only while it is unknown, then reads every fact through `keeper::merge::read`, runs the "Review again" rule, and runs `keeper::merge`, whose checks count a person just requested again as requested: the `Approve` hints, a merge refusal by a person's approval, the merge-ready record, `mintswarm/landing` set to `success` on a pipeline pull request's head right before the squash merge, the squash merge, the check set back when the merge lands nothing, the release of the pull request's assignees and the head branch's fate, `head_branch` and `landing_check` in its JSON line ("The keeper's merge" below). A failed read is retried by the queue, except a read of the "Review again" rule; a head the merge cannot record is not.
- **Review again.** `keeper::rerequest` asks a person whose approval was dismissed to review again, once for each dismissal, whatever pushed the commit. It covers an open, non-draft pipeline pull request, and each person with write access, never a bot, whose deciding review is `DISMISSED` and whose review is not requested now. It reads the pull request's timeline only when there is such a person, and asks them when the timeline shows that review dismissed from `approved` with nothing later that answers it: a request of their review, or their own approval or change request, which the timeline can show although the reviews, read before it, do not. Timeline order decides, so a person who removed the request is not asked again for the same dismissal, and a dismissal the timeline does not show yet waits for the next evaluation. The request comes first, one person a call, and then one comment, `<!-- mintswarm: review again <review id> -->` with the dismissed review's id, which names the approved commit and the commit whose push dismissed the approval, if one did. A failure neither stops the merge checks nor asks for a retry: a failed request is made again at the next evaluation, with no comment before it succeeds, and a failed comment is not posted later. When anything was tried, the evaluation's JSON line has `review_again`, one entry for each person with `login`, `review`, `outcome` (`requested`, `comment_failed` or `failed`) and `detail`; a failed read gives one `failed` entry with no login.
- **The skipped poster.** `keeper::skipped::post` keeps a ruleset that requires `mintswarm/landing` from holding people's, glossary and fork pull requests pending for ever. On an open pull request whose base is the work branch, it reads the head's check runs first. A `mintswarm/landing` run by a keeper App, the keeper's own slug or one `tracker.actions.merge.apps` lists, is `kept` unchanged, so a judged landing is never painted over. Otherwise it posts `mintswarm/landing` at `skipped` on the head commit itself, titled `Skipped`, with a one-line summary saying no mintswarm pipeline lands the pull request: the commit is not compared with the pull request, so a fork's head takes it as any other. A pull request that is not open, or into another branch, is `skipped` with no write. Drafts are posted too. A failed check read or a post that may clear is `failed` and retried; a post GitHub refuses for good (403, 404 or 422) is `failed` and not retried. Each outcome is one JSON line, `evaluator: keeper-skipped`, with `pr`, `head`, `outcome` (`posted`, `kept`, `skipped` or `failed`) and `detail`. With no bee config loaded the poster is off and posts nothing, failing closed, and `serve` reports `skipped_poster_off` for each project it loads. It covers the repository the keeper evaluates, against its work branch; other code repositories and projects without `tracker.state` get no posts.
- **Identity.** The keeper App: the token of the tracker's write set, which holds the decision-write set, for its comments and releases, a check-run token (`checks` write, `metadata` read, the one repository) minted for each skipped post and each success post, which the success post's rollback reuses, a review request token (`ReviewWrites::permissions()`: `pull_requests` write, `metadata` read, the one repository) minted for each repeated review request, whose comment uses the write-set token as the keeper's other comments do, and one merge token per merge (`Permissions::merge` only, the one repository), minted for that call and dropped after it, through `keeper::land::MergeTokens`.

## The cut-over: `approvals.since`

`approvals.since` in the plane's config, a UTC time `YYYY-MM-DDTHH:MM:SSZ`, is when the plane took approvals over from the session. The approvals evaluation and the keeper's hints judge only the comments created at or after it, and leave every earlier command unanswered, so a command the session's era already handled is never answered twice; the plane's own comments always count. Absent, every comment counts. It is plane-wide: a project onboarded later has no earlier commands to skip.

## Glossary pull requests

A glossary pull request carries no approval of its own: its source is the approval. It stays with `mintswarm-server tool land --glossary`, run by the session once its checks are green. Its `mintswarm-glossary/` head is not a pipeline pull request, so the keeper's skipped poster marks it `mintswarm/landing` `skipped`, and the keeper module never lands it. The land operation in glossary mode makes no success post, so its `skipped` stays as it is. A person's comment or review on one takes it out of that workflow, and the session proposes it again (`.mintswarm/dogfood/github/README.md`, Session procedure, step 18).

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
- check 5 reads the `msw-state` value at the command's time. While the value is `awaiting approval` it passes. Otherwise the evaluation reads the value's history from the tracker timeline, only when a person's `approve` or `reject` is still to answer: the `msw-state:` label events in labels mode, and the issue field's added, changed and removed events in field mode. The command passes when the history places it inside `awaiting approval`, both before its second and after every change in that second. A history that does not end at the current value is not trusted, and check 5 judges the current value; the evaluation line's `history` says `placed` or `incomplete`, or `not_read`;
- check 11: an `approve` needs the current package to carry a binding list that reads (`NoBindingList`, `BadBindingList`); a `reject` approves nothing and needs no list;
- check 12, applied after judging and before anything is written: each listed artefact's canonical bytes still hash to its entry (`Bytes`).

On the command path, a fresh approval runs:

1. `write::check_and_store`: each listed artefact is read by its number, put in canonical form and its sha256 compared with the entry's. Only when every one matches is each canonical body put into the blob store;
2. the `+1` reaction on the command comment;
3. the record, the commit point, with the answer marker `<!-- mintswarm: answer ID -->`, the [stable line](#stable-lines) of the decision and the repeated binding list;
4. `msw-state` set to the decision's target, and the issue status repaired;
5. the plane's own assignments released;
6. for a plan package with a Mode line, the shadow record's maintainer line and the maintainer's decision in the `decision` artefact.

A rejection skips step 1.

The release of step 5 also takes off a person whom an open question set, permission request, escalation or `cancelled` interaction of the issue assigns. So after every evaluation with an approvals cause, one that is to be retried included, the `evaluate` handler plans the issue's [assignment job](job-queue.md#the-assignment-job), which assigns that person again. It plans none for an issue without such an interaction.

On the label path, a `plan approved` label set by a person is judged by checks 1 to 4, 6, 7 and 11, then runs the same check and store. When it passes, the record has no answer marker and an empty note. When it fails, the label is set back with the reason.

## Answered and retried outcomes

`check_and_store` ends in one of three outcomes:

- stored: every entry matched and every body is in the blob store; the effects go on;
- refused, which is lasting: a sha256 that differs, a listed number with no artefact on the issue (a read that fails as not found), or a put the store refuses. The command is answered with a refusal naming the entry, or the label set back, and nothing else is written. The session posts a new package;
- failed: any other read failure, or a store failure. Nothing is written on the tracker. When the failure may clear, the approvals line of the evaluation carries `retry: true`, the `evaluate` job fails its attempt, and the queue tries it again under `pipeline.retries` ("Retries and re-open" in [job-queue.md](job-queue.md)).

A failed read of the `msw-state` history for check 5 fails the evaluation in the same way, with nothing more written, so a check-5 refusal never rests on a history that was not read.

Every other read and write of an evaluation follows the same rule. A failed read of the issue, the value, the owner or a role, and a failed write of the value, the status, the release, the reaction, the record, an answer, a set-back, the shadow line or the artefact, carry `retry: true` when they may clear.

A failure may clear when the tracker was not reached, kept failing until the call's retries ran out, or limited the rate, when no token could be had for the call, or when GitHub's GraphQL answered a status call or a read with an error that is no known refusal (`NOT_FOUND`, `FORBIDDEN`, `INSUFFICIENT_SCOPES` or `UNPROCESSABLE`), one without a type included. The rule is one for reads and writes (`ReadFailure::may_clear`). Everything else is lasting and carries `retry: false`: a call the tracker refuses or whose item it does not have, a call the client refuses to send, an assignee the tracker leaves unchanged, an unconfigured value and a labels conflict. A lasting failure completes the `evaluate` job, and a later delivery or sweep that plans one evaluates the issue afresh.

The second evaluation finishes what the first left, a write that landed although it failed included:

- an answered command is skipped;
- a recorded decision's steps run while the value is in its window, its target included. A record made from a `plan approved` label is finished as one that answers a command is, with the person and time its stable line names;
- a delivery of a current package finds the issue already `awaiting approval` with the package undecided, and repairs the status and assigns the owner, each only when it is not so already.

Two failures carry `retry: false` whatever failed, because the next evaluation would not take the step up, and a clean second run would hide them:

- the status repair after a set-back, unless a delivery of a current package is being evaluated;
- the plan steps of a late decision, judged after the value moved on.

The write just before either step, the set-back's value and the late decision's record, is tried again when it may clear, so if it landed although it failed, the step after it is left undone.

## The decision artefact

Each round's package binds its own `decision` artefact, the one published with that round's package, so its bytes are checked and stored as they stood when the package was posted. Once the record is posted, step 6 edits that artefact to add the maintainer's decision: it is located by the number in the record's `decision` entry, never by the Mode line's link, and it is not checked again, since step 1 checked it. A retried step 6 reads the number from the record and reads the artefact once, for the edit. The plan artefact is never edited.

An old record, with only a digest line and no `decision` entry, writes no decision artefact.

## Stable lines

Code never reads a record's ruling sentence, its note or a refusal's text, so those can change without breaking a reader. Who decided what, and why something was refused, stand in a stable line: one JSON object in an HTML comment, which a person does not see. A record's other fixed lines are still read and keep their form: its marker lines, its `- Package:` line, the digest line directly after it and the [binding list](#the-binding-list). `<`, `>` and `@` are written as `\u003c`, `\u003e` and `\u0040`, so no value closes the comment or mentions anyone.

```text
<!-- mintswarm: decided {"ruling":"approved","by":"zmij","at":"2026-12-19T15:23:36Z","policy":null} -->
<!-- mintswarm: refused {"reasons":["NoRequiredCiCheck"],"missing":["gates","lint"]} -->
```

### The `decided` line

Every approval and rejection record holds it, directly after the steer line or, when there is one, the answer marker. It gives the ruling, who decided, when, and the policy: `null` for a person's own decision, `"judged-80"` for an approval under the maintainer's standing policy. The plane and `tool approval-record` write it with `decision::record`, and the skills `msw-judged-plan` and `msw-judged-decomposition` with `decision::judged_record`, through the judged form of [the tool](#the-tool).

Every reader applies one rule, after making CRLF into LF and stripping each line:

1. **Place.** The line is looked for on line three, or on line four when line three is an answer marker (a positive id without a leading zero), and nowhere else. A copy in a note never counts.
2. **Absent.** The line there does not open with `<!-- mintswarm: decided `, as in a record posted before records carried it. Only then is the record's sentence read.
3. **Unusable.** The line opens so, but it does not end with ` -->`, the text between is not one JSON object with the keys `ruling`, `by`, `at` and `policy` and no other, `ruling`, `by` or `at` is empty or not a string, `policy` is neither `null` nor a string that is not empty, or the ruling is not the marker's. The comment is then no record, and its sentence is not consulted.
4. **Read.** Anything else. Only an explicit `policy: null` means a person.

A new key therefore goes to every reader before any writer.

The rule is written three times: `decision::decision_line` in Rust, Python in `record-approval.sh` and jq in `landing-pre.sh`. The same bad lines are tested through all three. Their JSON parsers still differ on two shapes, which no writer makes and which are accepted: a value holding a lone surrogate escape such as `"\ud800"`, which only `landing-pre.sh` may take, and a repeated key whose earlier value not every parser reads, such as `NaN` or `1e999`.

What each reader does with a line that reads, by its policy and ruling:

| Reader | `null`, either ruling | `judged-80`, approved | `judged-80`, rejected | Any other policy |
| --- | --- | --- | --- | --- |
| `decision::decided_by`, which finishes an approval given by a label | the approver and the time | nothing | nothing | nothing |
| `children::approval_sentence`, the approval a filed child names | the approving comment or, without one, the ruling | the ruling, under the policy | nothing | nothing |
| `msw-record-approval` (`record-approval.sh`) | records the person's decision | skips the record | refuses `not-a-record` | refuses `not-a-record` |
| `msw-landing-pre` (`landing-pre.sh`), which selects approved plans only | takes the approver | takes the approver | never read | takes the approver |

No writer makes a rejection under `judged-80`, since both judged skills only approve.

### The `refused` line

A merge refusal and the "no owner" refusal of a command hold it as their second line, after the marker. `reasons` holds the reasons' names in guard order, as the `plane.merge_refused` event gives them, and `missing` the whole names of the missing required CI checks. No other answer to a command is read back, so no other has the line. Its readers are:

- the merge's repeat check and loop bound ([The keeper's merge](#the-keepers-merge));
- the approval judge: a command whose only answers are refusals for `NoOwner` is judged again, since the issue may since read as unowned.

A refusal without the line, posted before refusals carried it, is compared with fixed copies of the texts it could have had: `decision::old_refusal`, `decision::old_merge_refusal` and, for each merge reason, `Reason::summary`. A record without the `decided` line is read by its sentence, with the opening matches of `decision::decided_by` and the two regular expressions of `record-approval.sh`. Those texts are never edited; a change of wording belongs in the [templates](#templates).

### Templates

The wording of each record and answer comes from a message template, rendered over the message's data: the approval and rejection record (`record.md`), the judged-80 record (`judged-record.md`), the refusal of a command and its reason (`refusal.md`, `reason.md`), the set-back (`set-back.md`), the help and the near-miss hint (`help.md`, `hint.md`), the Commands section of a package (`commands.md`, with `commands-or-none.md`), the hint on a pull request (`pr-hint.md`), the merge-ready record (`merge-ready.md`), the merge refusal and its reasons (`merge-refused.md`, `merge-reason.md`) and the review request (`review-again.md`). A default of each is built into the binary from `crates/rules/templates/messages/`; `crates/rules/src/render/message.rs` renders them. A refusal or a set-back gives its reason by name and values, and the reason's sentence is `reason.md`'s or `merge-reason.md`'s.

An edited template lives at `.mintswarm/pipelines/templates/messages/<name>.md` of the session's checkout, and the repository holds one only where its wording differs from the default. It is read at each call, never from a job's worktree, by `tool approval-record --definitions`, `mintswarm-server approvals commands --definitions` and, through them, the judged skills and the package scripts. The plane does not read edited templates yet: it posts the defaults.

Code writes every line it reads back, and the template only places them: the marker lines, the `decided` and `refused` lines, the `- Package:` block with its digest line and binding list, the `Head:` line, the note's fence, and every value in a code span. An edited template that cannot be read, does not parse, does not render, or drops or moves a line code reads back is not used: the default is, and the template is named on stderr; a missing one gives the default silently. Which lines count is checked by rendering both and reading each with the readers of this section. A default that does not render, such as a record whose note is longer than a comment can hold, is an error: the plane fails the post as any failed post, and the tools exit 2.

## The tool

`mintswarm-runner tool approval-record` prints the keeper's record exactly as the plane posts it, with the same `decision::record`, and with `--definitions DIR` the edited `record.md` of DIR ([Templates](#templates)). Its judged form, `--policy judged-80 --data PATH`, prints a judged-80 plan or decomposition record from the facts in PATH with `decision::judged_record`, reading nothing on GitHub: the judged skills post it. It is given the current package's body, the ruling, the approver and the time and, for an approval, reads every listed artefact on the issue and checks its canonical sha256, as check 12 does; it stores nothing. A changed or missing artefact exits 1 and prints nothing.

- With `--answer ID` the record answers command comment ID, and carries its answer marker; without it the record answers no command, as for an approval given outside the tracker.
- The note is the command's own: with `--command PATH`, the command comment's body, the tool takes the note the plane reads from it, and the command must be the ruling's. `--note TEXT` gives the note itself.

## The keeper's merge

A factory pull request is approved by a GitHub review, never by a comment. `keeper::merge` (`crates/core/src/keeper/merge.rs`) runs on a pull request evaluation, over the facts the caller read, and decides with `keeper::checks::evaluate`. It works in this order:

1. Each `Approve` comment by a person gets one hint reply, keyed `<!-- mintswarm: answer <comment id> -->`, linking the pull request's files page, where the review is given. It is posted once, a merged pull request included, and no merge follows from it.
2. A merged pull request is the completion pass: when a keeper merge-ready record names its head, its assignees are released, and its head branch is read once, with no retry, since the merge is older than the run (step 9). Nothing else is posted.
3. A pull request that is not merge-ready gets a merge refusal only when an approval is in play: it is open and has an `APPROVED` review by a person, not a bot. Nothing is minted.
4. The loop bound, on a pipeline pull request only: when the keeper's latest merge refusal at the head lists `NotMergeable` alone or `LandingCheckNotPosted` alone, and no person's `APPROVED` review was submitted after it, the run is not ready with that reason, and nothing is read, posted, minted or merged. Each keeper check-run write completes a check suite, which plans another evaluation, so without the bound a refused merge would post, fail and set the check back again and again. A person's newer approval lifts it for one run, and a push gives a new head, whose refusals do not match. A lifted run that fails the same way posts its refusal again, so the latest refusal is dated at the last attempt and each newer approval buys exactly one attempt. A merge GitHub refused for a reason that later clears, such as the kill switch undone, waits for that approval or push.
5. A merge-ready pull request is read again, waiting while GitHub works out whether it is mergeable. A head other than the evaluated one is refused with `HeadNotApproved`. Otherwise every fact `evaluate` judges is read again: the linked issue, who set its trusted label ([intake trust](project-trackers.md#intake-trust)) and its `msw-state`, the reviews, the review threads, the requested reviewers, the approval groups (the CODEOWNERS file at the base branch's current tip, over the changed files), each approver's role on the repository, and the check runs, the check suites and the statuses at the head. Only the base config is kept from the caller (the repository, the base branch, its required CI checks, `tracker.ingest`, and the `approve_pr` and `merge` rows), with the caller's `same_shape` ([The approved shape](#the-approved-shape)). `evaluate` then runs again on those fresh facts. A failing guard, a pull request field that changed, or a base tip other than the one the caller read the CODEOWNERS file at (`ChangedDuringChecks`), is refused, and no record, token or merge follows. The keeper bypasses the ruleset, so GitHub does not check its merge again.
6. The merge-ready record, `<!-- mintswarm: merge ready -->`, names the head on its `Head:` line, the approving reviews and the checks guard 5 judges. It is posted once per head, so a run after a crash between the record and the merge posts no second one.
7. In this order: one merge token is minted for the call, unless the merge client's pause after a rate limit runs: then the token is refused before the success post, no check run is posted and no merge is asked for, the evaluation fails and the queue retries it, reading every fact again; on a pipeline pull request, the keeper sets `mintswarm/landing` to `success` on the head, unless its own run there, in the re-read's check runs, is already `success`, retrying once a post that may clear; the squash merge is pinned to the head and titled `<title> (#N)`; and the token is dropped. A post that still fails asks for no merge: refused for good (403, 404 or 422), it is refused with `LandingCheckNotPosted`; otherwise, as when a rate limit's pause on the keeper's writes is too long for one call and the post ends unsent, the evaluation fails and the queue retries it. A moved head is refused with `HeadNotApproved` and a merge GitHub refuses with `NotMergeable`. After a post, a merge that lands nothing, those two, a merge error or a pull request that does not read merged, sets the check back, with one retry, to its earlier state (`in_progress` for a run not completed, `action_required` for a conclusion no state can post), or to `action_required` when the head had no keeper run, since GitHub cannot delete a check run; so that no unmerged head keeps the keeper's own `success` for a person to merge by hand. Setting it back replaces only the `success` post of the same merge attempt, told by an external id made once for each attempt (`keeper-merge/<uuid>`), since every writer shares the App's one check run: the keeper looks the run up before every update, after each wait, and leaves a run that holds anything else by then, such as the `success` another attempt, a `tool land --judged` among them, posted meanwhile. An attempt that finds the first one's `success` on the head posts none of its own, so nothing on the run tells that it relies on it, and the first attempt still sets it back. Setting it back waits out every rate limit that names its wait, since no later evaluation would do it. A plane or a `tool land` stopped during that wait leaves the check at `success` on an unmerged head, and the next evaluation keeps it, since the check run it reads does not tell it from the `success` a judged landing leaves. So each wait is recorded before it starts, with the pull request, the head and the seconds: by the plane as a JSON line, and by `tool land` as a `waiting` line on stderr. A failure that may have landed is answered by the read-back, never by a second merge, and sets nothing back.
8. The read-back: merged at the recorded head releases the pull request's assignees; merged at another head is reported and releases nothing.
9. The head branch is read back with the keeper's read-only repository token (`contents` and `metadata` read). While it still reads it is read again up to 5 times, the retry delay apart, as GitHub deletes it shortly after the merge, and is then reported `kept`. A read that finds nothing is `deleted` only when the base branch then reads and a second head read still finds nothing: a missing branch and a read the credential cannot make answer alike, so a refused read is never taken for a deletion. Any other failed read is `unknown`. The merge stands whatever is found; the same read follows `tool land`'s merges, which print it as a `head_branch:` line.

Guard 5, the check guard `keeper::checks` shares with `tool land`, reads the repository's `required_ci` from its project setup (`ProjectSetup::required_ci`, `[gates]` when the setup lists none): each name needs a run by github-actions that completed with `success`, its suite among the commit's and every run of that suite by github-actions, and a `skipped` run or suite passes only outside those runs' suites. With `required_ci: []` no particular CI check is required, and every present run and suite that is not a keeper App's must still succeed. The plane passes the names of the tracked repository to its evaluators, and `tool land` reads them from the setup file.

The merge token is an installation token of the keeper App with `Permissions::merge` only, scoped to the one repository (`GitHubTracker::merge_token`, through `keeper::land::TrackerToken`). While the pause a rate limit started on the merge client runs, `GitHubTracker::merge_token` refuses it, since a merge never waits for a pause another merge caused. Every other write uses the narrower token of the tracker's write set, which holds the decision-write set, except the check-run posts and the review requests, whose tokens [The keeper module](#the-keeper-module)'s Identity item gives.

A merge refusal, `<!-- mintswarm: merge refused <head sha> -->`, lists each reason as `merge-reason.md` words it ([Templates](#templates)), by default as its `Reason::summary`, a missing required CI check's followed by the missing names (`a required CI check is missing: gates, ci`) and an `IssueUntrusted`'s by what makes the issue pass: a trusted actor sets its trusted label, and a label that is already there is removed and set again. It is posted once per head and reason set: it is skipped only when the keeper's latest refusal at that head was for the same reasons and the same missing checks, as its [`refused` line](#the-refused-line) says, so a reason set that comes back after another one is posted again. The wording is never compared. The one exception is the repeat after a lifted loop bound (step 4), posted again for the same reasons.

Each merge refusal the keeper posts is appended to the watch log as one `plane.merge_refused` plane event, keyed by the posted comment's id, so the session holding the pull request's job hears of it ([session-plugin.md](session-plugin.md#rules), the `merge-refused` rule). The event's subject is the pull request, its actor the plane with the keeper's login, and it carries the refused head, every reason's name, the linked issue and the form-checked head branch. A refusal skipped as a repeat posts nothing and appends nothing, so the same head and reason set is streamed once; the repeat after a lifted loop bound is a new comment and streams again. The keeper's evaluation line says what became of the event in `plane_event`: `appended`, `duplicate`, `failed` with `plane_event_error`, `off` when `serve` has no watch log to append to, or `null` when no refusal was posted. A failed append, once its retries on transient store errors run out, is lost: the evaluation is not tried again for it, since a retry would skip the repeat post and append nothing.

The outcome maps onto the job table's `ReviewPr` wait:

| Outcome | Events |
| --- | --- |
| merged | `PrApproved`, then `Merged` (`MergedHeadMatches`) |
| merged at another head | `PrApproved`, then `Merged` (`MergedHeadDiffers`), escalated as `MergedHeadMismatch` |
| head moved after the record | `PrApproved`, then `HeadMoved`, back to `ReviewPr` |
| refused after the record (`NotMergeable`, or `LandingCheckNotPosted` refused for good) | `PrApproved`, then `MergeRefused`, escalated |
| refused before the record, or not ready | none; the next evaluation decides |

Each run also gives one JSON line, `evaluator: keeper-merge`, whose `head_branch` is `deleted`, `kept` or `unknown` for a merged outcome and `null` for any other, and whose `landing_check` says what became of `mintswarm/landing` on the head: `kept` (already `success`), `posted`, `restored`, `restore_failed`, `left` (someone else changed the check meanwhile, and it was not set back), `not_posted` (refused for good), or `null` when the success post did not run. A restore that fails on an exit with an error, a merge error or a pull request that does not read merged, shows only in the `landing_check_restore_failed` log event, and a check left as it is on such an exit only in `landing_check_left`, each a line of [the plane's log](metrics.md#the-planes-log) with `pr` and `head`; a restore logs these events on every exit. A wait before the check is set back gives a line of its own when it starts, with `at`, the time it was written, `event: landing_check_restore_waits`, `pr`, `head` and `wait_secs`. The evaluation's line also has `review_again` when the evaluation tried to ask for a dismissed approval again ("Review again" in [The keeper module](#the-keeper-module)).

## The approved shape

An approval counts at the pull request's head, and at any older commit whose shape every push since has kept: the keeper's `same_shape`. The shape is the pull request's own change, compared by a literal `git range-diff`, and it is recorded at push time.

- **The comparison.** `tool push`, which pushes every job branch, compares the branch's old head C with the pushed head H, against W, the work branch's tip as `refs/remotes/origin/<work branch>` holds it: `git range-diff --no-color --no-notes -s <merge-base(C,W)>..C <merge-base(H,W)>..H` (`GitStore::shape_kept`, `crates/runner/src/exec/git/shape.rs`). The shape is kept exactly when the output has at least one line and every line pairs two commits marked `=`. A `!`, `<` or `>` line, unmatched commits, no merge base or any git failure is changed. The range-diff leaves merge commits out, so a conflict resolved inside a merge of the work branch reads as kept. The old head is the `--force-with-lease` commit, or else the branch's head on GitHub read just before the push; a first push has none and reports nothing.
- **The record.** `tool push` reports the pair and the result with `ReportPush` on its runner directory's job tools socket ([job-tools.md](job-tools.md#the-methods)), and the daemon sends it to the plane as `HeadPushed` ([runner-protocol.md](runner-protocol.md)). The plane writes one row of `mintswarm.pull_head_shapes` per pushed head, keyed by the project, the repository (`owner/name`, lower-cased), the branch and the head, with the previous head, whether the shape was kept and when it was reported; a report of the same head again replaces its row (`keeper::shape`, `crates/core/src/keeper/shape.rs`). A report that fails changes nothing about the push: `tool push` says so on one stderr line.
- **The chain.** `keeper::evaluate` reads the chain from the pull request's head (`HeadShapes::kept_chain`): while the current head's row is kept and its previous head has not been seen yet, the previous head joins the chain and the walk steps to it. The seen set only ends a cycle. A head with no row or a row marked changed ends the chain, so anything missing, failed or unreported counts as changed. The chain is passed to the checks as `same_shape`, and an approved review whose commit is on it counts as the head's. A failed read passes the empty list, as does an evaluator with no store; step 5's re-read keeps the caller's list.

## The land operation

`keeper::land::land` (`crates/core/src/keeper/land.rs`) lands one factory pull request at the head the maintainer approved, on the keeper's approval steer, or a glossary pull request on the source it cites; `mintswarm-server tool land` and the keeper's judged approval run it. In this order:

1. The read and the guards: the pull request, the head branch's issue, the pull request guard and the approved head, the answered bot threads resolved, then the checks, statuses, threads and the approval steer or the glossary conditions.
2. The re-read and comparison: every fact is read again, the pull request's fields must not have changed (`ChangedDuringChecks`) and every guard must still hold.
3. The keeper's merge token is minted. While the merge client's pause after a rate limit runs, the token is refused, and the operation ends with an error before the success post: no check run is posted and no merge is asked for.
4. Outside glossary mode, on a pipeline pull request, `mintswarm/landing` is set to `success` on the head as the keeper, unless the keeper's own run among the check runs of step 2 is already `success`, as a judged landing leaves it, with one retry. A post that still fails is refused with `LandingCheckNotPosted`, and no merge is asked for. In glossary mode no post is made, so a glossary pull request keeps `skipped`.
5. The squash merge, pinned to the head. A moved head is refused with `HeadNotApproved` and a merge GitHub refuses with `NotMergeable`. After a post, a merge that lands nothing sets the check back as in "The keeper's merge", step 7; a refusal whose rollback failed says in its detail that the check stays at `success`, and one whose check someone else changed meanwhile that it was not set back.
6. The read-back, and the head branch's fate.

The guards and the output are in `crates/server/README.md`, "Landing a pull request as the keeper: `tool land`".
