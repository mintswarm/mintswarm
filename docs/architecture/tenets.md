# Tenets in mintswarm

A tenet is one rule a stage follows: a one-line statement, a strength (`must`, `should` or `may`), where it applies, and optionally a gate that checks it. Tenets come in packs. The format is defined by the Rust types in `domain::tenets` ([`crates/domain/src/tenets/`](../../crates/domain/src/tenets/); `cargo doc -p mintswarm-domain` renders them), and the YAML schemas in [`api/schemas/tenets/v1/`](../../api/schemas/tenets/v1/) are generated from those types. Packs are published in [mintswarm/tenets](https://github.com/mintswarm/tenets), and a repository can export its own (mintswarm's are in `.mintswarm/tenets/`). This document describes how mintswarm reads them, selects the ones a stage follows and renders them. That part is mintswarm's choice, not the format's. The design is in [#705](https://github.com/mintswarm/mintswarm/issues/705), and the consumer is built in [#726](https://github.com/mintswarm/mintswarm/issues/726).

## Where the pieces are

- **`domain::tenets`**: the documents (manifest, pack, tenet front matter, the `tenets` settings) and what rendering is done for (`Selection`, `Profile`).
- **`crates/config`**: the `tenets` section of `.mintswarm/config.yaml`, which lists the imports, and each component's `system` and `domain`, which form its profile.
- **`crates/tenets`**: a library, and the `mintswarm-tenets` binary over it:
  - `validate [ROOT]`: the rules that span documents;
  - `check --config C --manifest M --packs D…`: the same rules on the files and directories given, with every pack the manifest lists inside a `--packs` directory and every `pack.yaml` under one listed; the `tenets-check` gate runs it on this repository's config, manifest and `.mintswarm/tenets`;
  - `schema NAME`: prints one schema, the same text that is committed;
  - `render`: what a stage is given.

  The schemas are written by `cargo xtask schemas --api api`, and the `schemas-drift` gate keeps the committed files equal to the types.

The pins and the validator move separately: a format change here can refuse a pack that a pinned tag still holds. The `tenet-imports` gate (`cargo xtask tenet-imports --config .mintswarm/config.yaml --clones build/tenet-imports`) catches that before the change lands. It keeps a bare clone of each imported repository under `build/tenet-imports/`, fetches its tags, and validates every imported pack at its pin with this workspace's validator. It also runs weekly on `master` (`.github/workflows/weekly.yml`), since a pinned repository can change with no PR here: a failed weekly run opens an issue in this repository, or comments on the open one, and the next weekly pass closes it. mintswarm/tenets watches the other direction: its required `validate` check uses a pinned mintswarm commit, and its `drift` check, which isn't required, uses mintswarm's `master`, with a weekly run that reports through an issue there in the same way.

## The selection

A stage renders for a `Selection`. `mintswarm-tenets render` builds it from its flags.

- **`kinds`**: the artefact kinds the stage produces or judges. A stage often covers several: implementation writes code, tests, docs and its commit and PR text.
- **`components`**: the components the work item names. The components whose paths it touches are added to them.
- **`paths`**: the files a change touches, or a plan's footprint entries. It is empty for artefacts without paths, such as a design.

The selection's **profile** is the union of its components' profiles, dimension by dimension. A profile is the `system` (dimensions such as `lang` and `framework`, each a list of values) and the `domain` that `components.<name>` declares in `.mintswarm/config.yaml`. A work item spanning `runner` and `web` therefore has `lang: [rust, typescript]`. `lang` takes canonical language names: a language's full name, lowercase, as GitHub Linguist names it. The list is open, but the usual abbreviations (`ts`, `js`, `py`, `cpp`…, listed in `domain::tenets::NOT_CANONICAL`) are refused, in packs and in the config alike, because values match exactly and an abbreviation would match nothing.

## Which tenets a stage gets

A tenet's effective `applies` is each field it gives, else its pack's. It reaches the selection when all of these hold:

- its kinds share one with the selection's;
- every system dimension it names shares a value with the profile's (exact values; a dimension the profile lacks matches nothing the tenet names);
- its domains, if any, share one with the profile's;
- when the selection has paths and the tenet has `paths` globs, some path matches some glob. A selection path that is itself a glob (`crates/runner/**`) is first expanded over the repository's files.

An axis the tenet and its pack both leave out matches anything.

A tenet can also give `when`: conditions on its pack's parameters, by name. Each is a value (`exceptions: false`), a list of values the parameter may take, or inclusive `min` and `max` bounds on an integer (`standard: { min: 20 }`). The tenet is kept only when every condition holds for the values resolved for the repository. `applies` follows where the work is; `when` follows the repository's own choices, such as its error model, a library it uses or its language version. The validator refuses a condition on an undeclared parameter, a value of the wrong type or outside the parameter's choices, an empty list, bounds with neither `min` nor `max` or with `min` above `max`, and bounds on a parameter that isn't an integer.

## Rendering

`render` reads `.mintswarm/config.yaml` from a tree: the working directory, or a commit through git. It then reads each import in order:

- **`self`** is read from that same tree.
- **Another repository's pack** is read from a local clone of it, at the commit its tag or hash names. That commit is recorded. The library reads no network; fetching the clone is the caller's job.

For each enabled pack, `render`:

1. keeps the tenets that reach the selection, and drops those the import's overrides `skip`, recording the reason;
2. for a pack with tenets left, resolves its parameters:
   - **derived:** the first `derive` source that has the key, looked up first in the root directories of the selected components the pack's `applies.system` matches, then at the repository root;
   - **set:** otherwise the import's `parameters`;
   - **default:** otherwise the pack's default.

   A package outside the repository root (`web/`) keeps its own `package.json` and formatter config, and those describe the code the tenets govern.
3. keeps the tenets whose `when` conditions hold for those values;
4. applies the import's strength overrides: a strength replaces the declared one, with both recorded;
5. substitutes the parameters into the statements and the pack's `context` lines.

A pack's gate commands may use parameters too, such as the directory a C++ build writes `compile_commands.json` to; the validator checks they are declared. Each value is substituted as one shell-quoted word. Nothing runs a pack's gates from its `pack.yaml` yet.

The **index** is Markdown. It says which kinds and components it was rendered for, and how the repository's conventions (`tenets.conventions`) rank against the tenets. Then it lists each pack with its context lines and its tenets, as `**strength** id: statement`. The **record** (`render --record`) shows how each choice was made:

- the selection, the components and the profile;
- each pack's origin, tag, commit and parameter values, with where each value came from;
- each tenet's effective and declared strength;
- the skipped tenets.

## Problems stop the stage

`render` returns every problem it finds and no index when there is any, so a stage is never given a partial or an empty index. Problems include:

- an import without a local clone, or a pin that doesn't resolve;
- an override that names a tenet the pack doesn't have;
- a parameter with no value, or the wrong type;
- components that derive different values for one parameter;
- a selection with no kinds, or a component that isn't defined.

A repository that imports packs, but gets no tenet for the selection, is misconfigured, and that is a problem too. A repository that imports no packs gets an index that says so. Only packs with tenets for the selection, after skips, resolve their parameters, so a pack that doesn't reach the stage can't block it. Parameters are resolved before `when` is decided, so their problems count even when `when` then drops every tenet.

The runner does not call `render` yet.
