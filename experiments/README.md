# Experiments

Experimental code worth keeping lives here: prototypes, measurements and try-outs. `.mintswarm/config.yaml` lists this folder under `pipeline.experimental_folders`, which has two effects:

- **No person's approval.** A plan or a PR whose every file is in here is approved without a person, whatever its assessment says. One file outside, and the change is judged like any other. Review and the checks always run.
- **Nothing depends on it.** The `experimental-check` gate refuses a file outside this folder that names a path into it: a path with a slash, the argument of `cd`, `-C`, `COPY` or `ADD`, a Python import, a YAML item or path key, or a path built with `join`, `Path` or `/`. An ignore file, an `exclude` list or a `!` pattern may name the folder.

The gate does not see everything, so review looks for what it misses:

- a path put together at run time, or one that reaches the folder through a wildcard or a parent, such as `COPY . /src`;
- the bare folder name as the argument of another command, option or function, such as `cp -r experiments /x`, `--directory experiments` or `python3 -m experiments.x`, as a `cwd` setting, or as a Makefile prerequisite;
- a module loaded by name, and `@experiments/x` outside a curl option, which looks like an npm package;
- Markdown, apart from what agents run commands from: the agent definitions, skills, stages, pipelines and `defaults/`, which the gate's command names.

## Rules

- Each experiment has its own subfolder, with a `README.md` that says what it tries and what it found.
- It brings its own manifest, lockfile and `.gitignore`, so that it changes no file outside its subfolder.
- A Cargo experiment has an empty `[workspace]` table in its `Cargo.toml`; without one it joins the repository's workspace.
- It may depend on production code, which can change under it: nothing reports an experiment that stops building.
- Build output still goes under the repository's `build/`, never next to the sources.
- No gate builds or tests what is here, beyond the formatters and linters that read every file of their kind. Say in the PR how you ran it.

When production needs an experiment, its code moves out of here in an ordinary change, with the ordinary approval. A spike nobody wants to keep stays on an `exp/*` branch (see `CONTRIBUTING.md`).
