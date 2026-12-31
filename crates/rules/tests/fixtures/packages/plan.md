<!-- mintswarm: plan approval package -->
Plan sha256: 21c9ac2594aab6153830248c432fe10ba1118825b4fc57ae409926989e043c58
<!-- mintswarm: bindings
plan 21c9ac2594aab6153830248c432fe10ba1118825b4fc57ae409926989e043c58 2
analysis 6061b14dc376dbe51ff9d0a6b2b7fd2ad7ffa9e79957386f516af8d2703197e9 1
decision 6785a953b06b17eed2e45cc48fb0dd6df3a428e0b16d96b15bbd7967c44a97e6 3
-->

## Approval package: plan

**Please approve, change or reject this plan.** What it asks of you: choose how long drafts are kept.

- **Open question q1:** How long are drafts kept? Recommended: Thirty days
- **Assumption q2:** Does a draft belong to one author? Taken: yes

**Confidence: Likely safe, 84 of 100.** Every criterion has a test; only the clean-up loses data for good, the old drafts it deletes.

**Hard triggers:** not-revertible

- **Doubt 1:** The migration was not tried on a large table.
- **Doubt 2:** The clean-up job has no metric.

**The plan in short**

- Changes: the draft store and its migration.
- Approach: one row per author, read through the `store` crate.
- Left out: sharing a draft between authors.

[Read the plan](https://github.com/o/r/issues/7/artifacts/2)

<details><summary>Questions and assumptions in full</summary>

**q1: How long are drafts kept?**

- Why it matters: The clean-up job needs a limit.
- **Thirty days** (recommended): An old draft is deleted.
- **For ever**: No draft is lost. Trade-off: The table only grows.
- Reason: Most drafts are sent within a week.
- See: crates/store/src/drafts.rs, lines 40-72

**q2: Does a draft belong to one author?**

- Why it matters: A shared draft needs a lock.
- Answer taken: yes
- Reason: The issue names one author.

</details>

<details><summary>Doubts in full: consequence and resolution</summary>

- **Doubt 1:** The migration was not tried on a large table.
  - If it holds: It could hold a lock for minutes.
  - What would settle it: Time it on a copy of the table.
- **Doubt 2:** The clean-up job has no metric.
  - If it holds: A stopped job would go unnoticed.
  - What would settle it: Add a counter in a later change.

</details>

<details><summary>Footprint: 2 files, 1 of them new</summary>


```
crates/store/src/drafts.rs (new)
crates/store/Cargo.toml
```


- Lines changed: about 320, of which 210 are production lines
- External step: Run the migration on the production database.
- Gate change: The store tests also run on Postgres.
- Overridden assumption: Drafts are kept in memory. Reason: They must survive a restart.

</details>

<details><summary>Size: L</summary>

The planned lines raise the size from M to L.

- A new table and its reader.

</details>

<details><summary>Glossary changes</summary>

An approval commits these changes to the glossary at the base commit:

- **Adds** draft (domain): A message that is not sent yet.
- **Changes** author (domain): The person who writes a draft.
  - Was: The person who sends a message.
  - Kind was: project
  - Gains aliases: writer
  - Loses see: sender
- **Removes** scrap: An old word for a draft.

</details>

<details><summary>Floor hits: 1</summary>

- **external-steps**
  - declared external step: run the migration

</details>

<details><summary>Dependency screen</summary>

- **left-pad** in crates/store/Cargo.toml
  - Version 1.2.3, screened
  - Disqualifiers: advisory; advisories RUSTSEC-2026-0001
  - Dependencies: 1 direct, 4 transitive
  - Publisher: an-author; changed: no
  - Age in days: 900; releases: unknown

</details>

<details><summary>Related items</summary>

- #8 (overlaps): Its body names the draft table.

</details>

<details><summary>Remark from the session</summary>

The migration can wait for the quiet hours.

```sql
select count(*) from drafts;
```

</details>

<details><summary>Mode and records</summary>

- **Mode `shadow`:** decision **human** ([decision](https://github.com/o/r/issues/7/artifacts/3), [shadow record](https://github.com/o/r/issues/7#issuecomment-69)).

- [Plan assessment](https://github.com/o/r/issues/7/artifacts/4)
- [TL;DR comment](https://github.com/o/r/issues/7#issuecomment-68)

</details>

<details><summary>Commands</summary>

- `approve`: approve the plan in the latest approval package; the comment's other lines are a note.
- `changes`: ask for changes to the plan in the latest approval package; the comment's other lines say what to change.

</details>
