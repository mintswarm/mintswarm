## Glossary section

The project's vocabulary is `.mintswarm/glossary.yaml` (or the `*.yaml` files under `.mintswarm/glossary/`, which together form one glossary); its format is `mintswarm_domain::glossary`, and its schema `api/schemas/glossary/v1/glossary.schema.yaml`. Glossary changes go only through the glossary pipeline, never into a code change: they are committed after the first approval in an issue's pipeline, the design approval for a design issue and the plan approval for an implementation issue. Analyse proposes them, and the design document or the plan carries and finalises them; `mintswarm-runner tool glossary --worktree . propose --changes-from` reads them from the approved artefact. A plan issue's decomposition coins no terms, and implement, gates, review and landing never coin or refine terms.

A stage whose document has a `## Glossary` section (analyse, design, plan) writes it in one of two forms, and nothing else:

- the single line `None.`, when there is nothing to change;
- exactly one fenced block whose opening line is exactly ` ```yaml ` and whose closing line is exactly ` ``` `, in the changes format `propose` reads: `terms:`, a list of full entries to add, or to replace the entry with the same term (matched ignoring case), and `remove:`, a list of terms to delete. Either key may be left out. An entry has the glossary's fields: `term`, `definition` and `kind`, and optionally `aliases`, `see`, `not`, `refs`, `symbols` and `replaces`.

The entries follow the glossary's rules, which `mintswarm-glossary check` applies to the glossary with the block applied:

- a name, term or alias, belongs to one entry; matching ignores case;
- `see` and `not` name another entry's term or alias, of an entry the glossary has or one in the same block, never a retired name;
- a retired name goes in the `replaces` of the entry that takes its place, and no entry keeps it as its term or an alias;
- an entry in `terms` replaces the whole entry with its term, so a refined entry is written out in full, keeping the fields that stay;
- a definition defines the term in a sentence or a short paragraph and does not explain it; longer material stays where it is, and `refs` points to it: a repository path that exists at the base, optionally with a `#section`, or an `https://` URL;
- mintswarm's own words, those this project coined or uses in its own sense, are `kind: project`; the problem's words, which the domain uses whatever the system, are `kind: domain`.

No other line of the section opens a fence, and the block is not quoted anywhere else in the document.
