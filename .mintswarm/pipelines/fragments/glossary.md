## Glossary changes

The project's vocabulary is `.mintswarm/glossary.yaml` (or the `*.yaml` files under `.mintswarm/glossary/`, which together form one glossary); its format is `mintswarm_domain::glossary`, and its schema `api/schemas/glossary/v1/glossary.schema.yaml`. Glossary changes go only through the glossary pipeline, never into a code change: they are committed after the first approval in an issue's pipeline, the design approval for a design issue and the plan approval for an implementation issue. Analyse proposes them, and the design document or the plan carries and finalises them; `mintswarm-runner tool glossary --worktree . propose --changes-from` reads them from the approved artefact. A plan issue's decomposition coins no terms, and implement, gates, review and landing never coin or refine terms.

A stage whose document carries glossary changes (analyse, design, plan) writes them under the `glossary` key of its frontmatter, which is always there, and nowhere in the prose:

- `terms`: a list of full entries to add, or to replace the entry with the same term (matched ignoring case);
- `remove`: a list of terms to delete.

Both are written, each `[]` when it is empty, so a stage that changes nothing writes `glossary: {terms: [], remove: []}`. An entry has the glossary's fields: `term`, `definition` and `kind`, and optionally `aliases`, `see`, `not`, `refs`, `symbols` and `replaces`, and no other. Every string is on one line: a long definition is a quoted string or folded with `>-`, never a `|` block, whose line breaks both savers refuse under rule 5. Both savers also refuse an analysis, a design or a plan that is not `failed` and has no `glossary`, and a `glossary` whose shape breaks the glossary schema.

The entries follow the glossary's rules, which `mintswarm-glossary check` applies to the glossary with the changes applied:

- a name, term or alias, belongs to one entry; matching ignores case;
- `see` and `not` name another entry's term or alias, of an entry the glossary has or one in the same changes, never a retired name;
- a retired name goes in the `replaces` of the entry that takes its place, and no entry keeps it as its term or an alias;
- an entry in `terms` replaces the whole entry with its term, so a refined entry is written out in full, keeping the fields that stay;
- a definition defines the term in a sentence or a short paragraph and does not explain it; longer material stays where it is, and `refs` points to it: a repository path that exists at the base, optionally with a `#section`, or an `https://` URL;
- mintswarm's own words, those this project coined or uses in its own sense, are `kind: project`; the problem's words, which the domain uses whatever the system, are `kind: domain`.

The prose does not repeat the changes; it may name a term it adds or changes where it uses it.
