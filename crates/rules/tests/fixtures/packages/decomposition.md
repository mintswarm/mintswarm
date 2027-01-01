<!-- mintswarm: decomposition approval package -->
Decomposition sha256: 717704126a5464e0b5296d4438d801c34178700a3395bf4de9ea8009949a4e88
<!-- mintswarm: bindings
decomposition 717704126a5464e0b5296d4438d801c34178700a3395bf4de9ea8009949a4e88 2
analysis 6061b14dc376dbe51ff9d0a6b2b7fd2ad7ffa9e79957386f516af8d2703197e9 1
-->

## Approval package: decomposition

**Please approve, change or reject this split into 3 children.**

**Confidence: Likely safe, 84 of 100.** Every criterion has a child; only the order of two is open.

**Hard triggers:** weakens-safeguard

- **Doubt 1:** The clean-up child may be two changes.
- **Doubt 2:** No child names the metric.

**The children**

- **store** (implementation; store; waits for #41): A table for drafts
- **clean-up** (implementation; store, jobs; after store): Old drafts are deleted
- **editor** (design; already #39; after store, clean-up): How the editor shows a draft

[Read the decomposition](https://github.com/o/r/issues/7/artifacts/2)

<details><summary>Doubts in full: consequence and resolution</summary>

- **Doubt 1:** The clean-up child may be two changes.
  - If it holds: Its plan would be split again.
  - What would settle it: Size it once the store has landed.
- **Doubt 2:** No child names the metric.
  - If it holds: A stopped job would go unnoticed.
  - What would settle it: Add a criterion to the clean-up child.

</details>

<details><summary>Assumptions in full</summary>

**q2: Does a draft belong to one author?**

- Why it matters: A shared draft needs a lock.
- Answer taken: yes
- Reason: The issue names one author.

</details>

<details><summary>Related items</summary>

- #8 (overlaps): Its body names the draft table.

</details>

<details><summary>Remark from the session</summary>

Re-classified from Task to Plan: the store and the editor are two changes.

</details>

<details><summary>Records</summary>

- [Assessment](https://github.com/o/r/issues/7/artifacts/3)
- floor: clean

</details>

<details><summary>Commands</summary>

- `approve`: approve the decomposition in the latest approval package; the comment's other lines are a note.
- `changes`: ask for changes to the decomposition in the latest approval package; the comment's other lines say what to change.

</details>
