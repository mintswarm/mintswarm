<!-- mintswarm: design approval package -->
Design sha256: a77de8a6daa1129516b14c8ca1e233a51a8414b202eac7c8acfbb9b485046ad4
<!-- mintswarm: bindings
design a77de8a6daa1129516b14c8ca1e233a51a8414b202eac7c8acfbb9b485046ad4 2
analysis 6061b14dc376dbe51ff9d0a6b2b7fd2ad7ffa9e79957386f516af8d2703197e9 1
-->

## Approval package: design

**Please approve, change or reject this design.** What it asks of you: choose how long drafts are kept.

- **Open question q1:** How long are drafts kept? Recommended: Thirty days
- **Open question q2:** Does a draft belong to one author? Recommended: yes

**The decisions it takes**

- Each draft has one row, keyed by its author and its thread.
- The `store` crate is the only writer.

[Read the design](https://github.com/o/r/issues/7/artifacts/2)

<details><summary>Questions in full</summary>

An `approve` takes each recommendation, unless the comment answers that question otherwise.

**q1: How long are drafts kept?**

- Why it matters: The clean-up job needs a limit.
- **Thirty days** (recommended): An old draft is deleted.
- **For ever**: No draft is lost. Trade-off: The table only grows.
- Reason: Most drafts are sent within a week.
- See: crates/store/src/drafts.rs, lines 40-72

**q2: Does a draft belong to one author?**

- Why it matters: A shared draft needs a lock.
- Answer recommended: yes
- Reason: The issue names one author.

</details>

<details><summary>Summary and goals</summary>

- Drafts survive a restart.
- Goals: no draft is lost, and a late sender finds theirs.

</details>

<details><summary>What this revision changed</summary>

- Drafts are kept per author, as the change request of 3 March asked.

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

<details><summary>Related items</summary>

- #8 (overlaps): Its body names the draft table.

</details>

<details><summary>Records</summary>

- [Analysis](https://github.com/o/r/issues/7/artifacts/1)
- A person always approves a design: no floor, assessment or decision ran.

</details>

<details><summary>Commands</summary>

- `approve`: approve the design in the latest approval package; the comment's other lines are a note.
- `changes`: ask for changes to the design in the latest approval package; the comment's other lines say what to change.

</details>
