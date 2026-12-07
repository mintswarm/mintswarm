## Glossary review

The `## Glossary` section of a design document or a plan is what the artefact's approval commits to the glossary, through `mintswarm-runner tool glossary --worktree . propose --changes-from`, with no further approval. Judge it as "Glossary section" describes it, against the glossary as it stands at the job's base:

- **Form:** the section is the line `None.`, or exactly one ` ```yaml ` block in the changes format, `terms` and `remove`, each entry with its `term`, `definition` and `kind` and no field the glossary does not have. A missing section, text besides the block, a second block, or a block in another shape is malformed.
- **Consistency:** with the block applied, each name, term or alias, belongs to one entry, matching ignoring case; each `see` and `not` names a term or alias of an entry the glossary or the block has, never a retired name; a retired name stands only in the `replaces` of the entry that takes its place, and no entry keeps it as its term or an alias; each `remove` names a term the glossary has. A `refs` path is checked only when you may read the repository; otherwise it is an unverified part.
- **Definitions:** each definition defines its term in a sentence or a short paragraph and does not explain it; an entry that replaces one the glossary has is written out in full, keeping the fields that stay; `kind` is `project` for mintswarm's own words and `domain` for the problem's.
- **Use:** the rest of the artefact uses each term in the sense the glossary gives it, or the section where it adds or changes the term, and uses no retired name as a current one.
- **Carried forward:** each change the analysis's `## Glossary` proposes, above all for a term the artefact relies on, is in the section, refined or not, or the artefact's risks say why it drops it.

The findings count in three kinds:

- a **defect:** a malformed section, or an entry that breaks a consistency rule. `propose` refuses it once the artefact is approved, so the approval would commit no glossary change at all;
- a **flaw:** a definition that explains, or a term used in another sense. `propose` accepts it, and the glossary takes it as written;
- a **silent drop:** a proposed change the artefact drops without a word. It departs from the analysis without saying so.
