# Repository layout

One repository holds the Rust workspace, the TypeScript web UI, the API contracts and the Docker definitions. Directories appear as the work that needs them lands; this document says where each thing goes.

```
mintswarm/
├── Cargo.toml              # Cargo workspace manifest
├── Cargo.lock
├── rust-toolchain.toml     # pinned Rust toolchain
├── rustfmt.toml
├── clippy.toml             # clippy settings for each crate without its own
├── deny.toml               # cargo-deny dependency policy
├── dist-workspace.toml     # cargo-dist release settings
├── compose.yaml            # development compose file
├── .dockerignore           # Docker build context filter
├── AGENTS.md               # conventions for any coding agent
├── CLAUDE.md               # Claude Code entry point
├── CLA.md                  # contributor licence agreement
├── CONTRIBUTING.md
├── LICENSE.md              # FSL-1.1-ALv2
├── Makefile                # cargo targets, tool versions
├── README.md
├── .cargo/config.toml      # Cargo build settings
│
├── .claude/agents/         # generated Claude Code agents
├── .claude/skills/         # session skills
├── .claude/settings.json   # permissions, known marketplaces
├── .claude-plugin/marketplace.json  # the mintswarm plugin marketplace
├── .mintswarm/             # this repository's own mintswarm config
│   ├── config.yaml         # repository mintswarm config
│   ├── stages.md           # conventions every stage agent follows
│   ├── pipelines/          # the local pipeline pack
│   ├── tenets.yaml         # exported tenet packs
│   ├── tenets/             # local tenet packs
│   ├── glossary.yaml       # the project's vocabulary
│   ├── dogfood/            # temporary runner and plane stand-ins
│   ├── job/                # uncommitted per-job inputs and outputs
│   └── worktrees/          # uncommitted job worktrees
│
├── build/                  # git-ignored build output
│
├── api/                    # every contract, language-neutral
│   ├── proto/              # the only hand-written API contract
│   │   ├── buf.yaml        # buf module and rules
│   │   ├── buf.gen.yaml    # buf TypeScript generator plugins
│   │   ├── google/api/     # vendored googleapis
│   │   ├── google/rpc/     # vendored googleapis
│   │   ├── opentelemetry/  # vendored OTLP protos
│   │   └── mintswarm/
│   │       ├── common/v1/  # shared Secret
│   │       ├── auth/v1/    # login, sessions, availability
│   │       ├── control/v1/ # Control API resources, reads
│   │       ├── facts/v1/   # fact feed, reports
│   │       ├── job/v1/     # job vocabulary, permission messages
│   │       ├── watch/v1/   # watch events stream
│   │       └── runner/
│   │           ├── v1/     # runner ⇄ plane gRPC stream
│   │           └── local/
│   │               └── v1/ # runner's local job tools
│   ├── openapi/            # OpenAPI generated from proto
│   └── schemas/            # generated JSON Schemas; tenets/, glossary/, pipeline/, permissions/ in YAML
│
├── crates/                 # Rust workspace members
│   ├── domain/             # shared types and traits
│   ├── config/             # repository and runner config
│   ├── github/             # GitHub App client
│   ├── rules/              # shared pure rules, PR labels
│   ├── tenets/             # tenet validation, generated schemas, rendering
│   ├── glossary/           # glossary checks, `mintswarm-glossary`
│   ├── proto/              # protos, job rules, journal reader
│   ├── transcode/          # gRPC and HTTP JSON transcoder
│   ├── core/               # control plane library
│   │   ├── migrations/     # append-only SQL migrations
│   │   └── operations/     # SQL that operators run
│   ├── server/             # `mintswarm-server` binary
│   ├── board/              # read-only departures board service
│   ├── runner/             # `mintswarm-runner` daemon, `tool pr-labels`, `tool gate-select`, `tool gate-launch`, `tool gate-paths`
│   └── cli/                # `mintswarm` CLI binary
│
├── web/                    # TypeScript pnpm workspace root
│   ├── package.json        # pnpm workspace scripts
│   ├── pnpm-workspace.yaml
│   ├── pnpm-lock.yaml
│   ├── .node-version
│   ├── tsconfig.json       # shared compiler options
│   ├── eslint.config.mjs   # lint config
│   ├── eslint.extra.config.mjs
│   ├── .prettierrc.json    # formatter settings
│   ├── .prettierignore
│   ├── scripts/            # Control API client generation
│   ├── apps/
│   │   └── ui/             # React + Vite UI
│   └── packages/
│       └── api/            # `@mintswarm/api` client and watch
│
├── mcp/                    # MCP servers pnpm workspace
│   ├── package.json        # pnpm workspace scripts
│   ├── pnpm-workspace.yaml
│   ├── pnpm-lock.yaml
│   ├── tsconfig.json       # shared compiler options
│   ├── eslint.config.mjs   # lint config
│   ├── .prettierrc.json    # formatter settings
│   ├── .prettierignore
│   ├── scripts/            # TypeScript client generation
│   └── packages/
│       ├── console-mcp/    # console MCP server
│       ├── job-mcp/        # job MCP
│       ├── session-mcp/    # session MCP
│       └── session-plugin/ # mintswarm-session Claude Code plugin
│
├── docker/
│   ├── control-plane/
│   │   ├── Dockerfile      # control-plane image build
│   │   ├── nginx/          # nginx front-end config
│   │   └── s6/             # s6-overlay service definitions
│   ├── server/
│   │   └── Dockerfile      # development server image
│   └── compose.yaml        # self-hosting compose example
│
├── packaging/              # native runner distribution
│   ├── systemd/            # user unit template
│   ├── launchd/            # agent plist template
│   ├── release/            # release archive lists and workflows
│   └── macos/              # macOS .pkg and notarisation
│
├── defaults/               # data embedded into binaries
│   ├── probes/             # built-in capability probes
│   ├── lsp/                # language-server definitions
│   ├── activity/           # default activity rules
│   ├── dependencies/       # typosquat reference list
│   └── prompts/            # versioned stage prompts and templates
│
├── tests/
│   └── e2e/                # end-to-end system tests
├── xtask/                  # `cargo xtask` repository tasks
├── experiments/            # experimental code, never depended on
│
├── docs/
│   ├── architecture/       # approved target architecture
│   │   ├── approvals.md          # approval judging and binding
│   │   ├── authentication.md     # auth contracts
│   │   ├── console-mcp.md        # console MCP launch and tools
│   │   ├── control-api.md        # Control API services and rules
│   │   ├── field-maps.md         # field-role drift state
│   │   ├── harness-adapters.md   # the runner's harness adapters
│   │   ├── item-dag.md           # the work-item DAG store
│   │   ├── job-log.md            # the plane's history log
│   │   ├── job-queue.md          # the job DAG model
│   │   ├── job-tools.md          # the runner's local job tools service
│   │   ├── metrics.md            # factory metrics and facts
│   │   ├── permissions.md        # agent permissions and ceiling
│   │   ├── pipeline-engine.md    # the engine's run model
│   │   ├── pipelines.md          # pipeline definition language
│   │   ├── project-trackers.md   # tracker roles and mappings
│   │   ├── projects.md           # project record and routing
│   │   ├── repository-layout.md  # where each thing goes
│   │   ├── runner-layout.md      # the runner directory's stores
│   │   ├── runner-protocol.md    # runner ⇄ plane protocol
│   │   ├── runner-registry.md    # registered runners and tokens
│   │   ├── session-plugin.md     # the dogfood session plugin
│   │   ├── tenets.md             # selecting and rendering tenets
│   │   └── tracker-corpus.md     # the runner's tracker corpus
│   ├── conventions/        # Rust, TypeScript and React conventions
│   └── guides/             # user-facing setup and usage guides
│
└── .github/
    ├── actions/            # shared composite CI steps
    ├── build-setup.yml     # dist build setup steps
    ├── workflows/          # GitHub Actions CI workflows
    ├── CODEOWNERS
    └── pull_request_template.md
```

Not in this repository: the commercial crates, the Node BFF and the deployment config of our own hosted instance; they live in the private repository.

## Rules

- **Current and approved target state, never history.** Documents describe the system's approved target architecture, without historical narrative, and are edited in place when it changes. Parts not built yet are marked as planned; the marks clear as they are built. Proposals, alternatives and the reasoning behind changes live in the tracker (design issues, PRs) and in git history, never as files here.
- **Briefs only.** Each entry in the tree above is a brief of at most five words saying what the directory or file is, never what it contains. Adding a module, type or subcommand needs no edit to this document; only a new directory, a new dependency edge or a changed rule does.
- **Rust:** crate names are `mintswarm-<dir>`; every crate inherits `version`, `edition`, `license` and `lints` from the workspace.
- **Dependency direction is one-way.** `A` ← `B` means `B` may depend on `A` and `A` never on `B`; `domain` holds the shared abstractions that the crates above build on or implement. These are the allowed edges between workspace crates, and a crate may also depend on whatever its allowed dependencies may; the manifests may use any subset:
  - `domain` ← `config`
  - `domain` ← `github`
  - `domain` ← `rules`
  - `domain` ← `runner`
  - `domain` ← `xtask`
  - `config` ← `proto`
  - `config` ← `rules`
  - `config` ← `runner`
  - `proto` ← `core`
  - `proto` ← `runner`
  - `proto` ← `transcode`
  - `proto` ← `cli`
  - `proto` ← `rules`
  - `proto` ← `github`
  - `github` ← `core`
  - `github` ← `runner`
  - `github` ← `server`
  - `rules` ← `runner`
  - `rules` ← `core`
  - `core` ← `server`
  - `core` ← `board`
  - `runner` ← `server`
  - `transcode` ← `server`

  `core` and `runner` never depend on each other; anything they share goes down a level. `proto` never depends on `github`. `cli`'s Postgres tests, behind its `pg-tests` feature, dev-depend on `core`, `server` and `rules`, and the `mintswarm` binary links none of them.
- **Extension traits** (`Tenancy`, `AuthProvider`, `SecretStore`, and the planned `UsageSink`) live in `core::ext` with the self-hosted implementations. They get their own crate only if the private repository needs them without the rest of core.
- **Split a crate when it earns it:** an adapter or the probe engine becomes its own crate when a second consumer appears or compile time hurts.
- **TypeScript:** packages are `@mintswarm/<dir>`. `web/` and `mcp/` are separate pnpm workspaces, and MCP servers live in `mcp/`. Node and pnpm versions are pinned in `web/`, and `mcp/` uses the same pnpm. In `web/`, only `packages/*` are publishable; `apps/*` are private. `@mintswarm/api` is the Control API client; its two contract edges are `api/openapi` ← `@mintswarm/api`, through the generated client, and `api/proto` ← `@mintswarm/api`, through the generated watch and auth JSON types. `@mintswarm/console-mcp` is the console MCP: it depends on no workspace crate; its one contract edge is `api/proto` ← `@mintswarm/console-mcp`, through the generated client. `@mintswarm/session-plugin` is the `mintswarm-session` Claude Code plugin, installed from the root marketplace in `.claude-plugin/marketplace.json`, and also published as the release's plugin archive by `cargo xtask pack plugin`; its two contract edges are `api/proto` ← `@mintswarm/session-plugin`, through the generated watch client its session listener uses, and through the generated client of the runner's local service, which it reaches through `@mintswarm/job-mcp`'s exported modules. `@mintswarm/job-mcp` is the job MCP; its one contract edge is `api/proto` ← `@mintswarm/job-mcp`, through the generated client of the runner's local service. `@mintswarm/session-mcp` is the session MCP; its one contract edge is `api/proto` ← `@mintswarm/session-mcp`, through the same generated client, which it reaches through `@mintswarm/job-mcp`'s exported modules.
- **Protos** (`api/proto/`): `buf lint` runs in CI; `buf breaking` is off until the runner–plane exchange is live (#483). Rust is generated in `build.rs` of `crates/proto`, and the domain `ArtefactKind` in `build.rs` of `crates/domain` from `runner/v1/artefact.proto`, which also generates the data messages' string and null rule table from it, `data.proto` and `events.proto`; neither is committed. TypeScript is generated from the protos by `buf.gen.yaml` into `build/gen/es/` and is not committed. Messages exposed over HTTP are written with the proto3 JSON mapping in mind. The `runner/v1` protocol is described in [runner-protocol.md](runner-protocol.md). The `auth/v1` and `common/v1` contracts are described in [authentication.md](authentication.md). The runner's local `runner/local/v1` service is described in [job-tools.md](job-tools.md). The googleapis files under `google/api/` and `google/rpc/` are vendored unchanged from googleapis at commit `fc38bc195c0db21fbf363f2b6d824b191e7496d1`; `buf lint` ignores them, and no Rust is generated for them. The OTLP protos under `opentelemetry/proto/` and their Apache-2.0 `LICENSE` are vendored unchanged by `opentelemetry/vendor.py` at the tag recorded in `opentelemetry/VENDOR`; `buf lint` and the whitespace check ignore them, and only `proto::otlp` uses their generated types.
- **HTTP routes** come from `google.api.http` annotations, never from hand-written handlers. The health probes `/healthz` and `/readyz` of `mintswarm-server serve`, the OpenAPI document `/openapi.json` and the health probes `/health`, `/health/live`, `/health/ready` and `/health/startup` of `mintswarm-transcode`, the webhook receiver routes `/github/webhook` and `/github/webhook/{bee,keeper,envoy}` of `mintswarm-server serve` and `mintswarm-server webhooks`, the HTTP edge's `/auth/github/start`, `/auth/github/callback`, `/auth/oidc/start`, `/auth/oidc/callback`, `/auth/github/device/poll` and `/auth/logout` of `mintswarm-server serve`, and `/api/board`, `/api/webhooks` and `/healthz` of `mintswarm-board`, whose response is defined by serde types in the crate, are the exceptions.
- **The transcoding layer is isolated.** HTTP JSON is transcoded in process by one crate, `crates/transcode`; nothing outside it names the transcoding library, so it can be replaced.
- **Generated contracts are committed:** `api/openapi/` (from the protos, written by `mintswarm-server check --openapi DIR --write` and drift-checked by the `plane-check` gate) and `api/schemas/` (from the protos, generated in `crates/proto`, written by `mintswarm-server check --stage-result-schema PATH --write`, `--frontmatter-schemas DIR --write` and `--data-schemas DIR --write`, and drift-checked by the `plane-check` gate, and from Rust types, via `cargo xtask schemas --api api`). CI regenerates both and fails on drift. `web/packages/api` holds the hand-written fetch runtime and watch subscription; its client is generated from `api/openapi/` into `build/gen/openapi/` by `web/scripts/generate.mjs` and is not committed.
- **Commercial BFF:** implements the same proto services, so the UI never gets more than the console MCP.
- **Versioning:** a breaking change to any contract gets a new version directory (`v2/`) beside the old one until the old version is retired.
- **Migrations are append-only.** A merged migration is never edited; fix forward.
- **Build tree:** all build output goes only under the git-ignored `build/` at the repository root, never next to sources: Cargo's under `build/target` (set in `.cargo/config.toml`), Vite's build and cache under `build/web/ui` and `build/cache/vite` (set in `web/apps/ui/vite.config.ts`), the TypeScript generated from the protos under `build/gen/es/` (written by `mcp/scripts/generate.mjs`) and the Control API client generated from the OpenAPI document under `build/gen/openapi/` (written by `web/scripts/generate.mjs`), `@mintswarm/api`'s Vite cache under `build/cache/vite-web-api` and its subscribe probe's esbuild bundle under `build/web/api/`, the console MCP's esbuild bundle under `build/mcp/console-mcp/`, its Vite cache under `build/cache/vite-console-mcp`, its session identity records under `build/console-mcp/sessions/` and its tests' roots and fake runner under `build/cache/console-mcp-test/`, the session plugin's session listener bundle under `build/mcp/session-plugin/` and its Vite cache under `build/cache/vite-session-plugin`, the job MCP's esbuild bundle under `build/mcp/job-mcp/` and its Vite cache under `build/cache/vite-job-mcp`, and the session MCP's esbuild bundle under `build/mcp/session-mcp/`, its Vite cache under `build/cache/vite-session-mcp` and its tests' fake runner under `build/cache/session-mcp-test/`. The session MCP keeps the runner daemon's record, log and lock under `build/session-mcp/`. The pinned inputs a runner build and its tests read also live there, fetched once per checkout and never by a build: the static onnxruntime under `build/ort` (`cargo xtask ort-fetch`, which `ORT_LIB_LOCATION` in `.cargo/config.toml` points at) and the embedding model files under `build/models` (`cargo xtask model-fetch`). `cargo xtask pack tooling` writes the tooling archive and its checksum under `build/dist/`, and `cargo xtask pack plugin` the plugin archive and its checksum. Dependency installs such as `node_modules/` are not build output.
- **Docker:** every image builds from the repo root as context; `.dockerignore` keeps `build/` and `node_modules/` out. Runner images, when they come, go in `docker/runner/`.
- **`defaults/` is data.** Prompts carry a template version that ends up in each `StageJob`.
- **Experimental code lands only in an experimental folder**, one that `pipeline.experimental_folders` lists, here `experiments/`. Production code never depends on it, which the `experimental-check` gate checks on every change, and a change wholly inside needs no person's approval. A spike that is thrown away stays on an `exp/*` branch; its findings go to the spike's issue, and what they settle goes into these documents.

## Decisions

Reasoning and rejected alternatives: [#3, repository layout](https://github.com/mintswarm/mintswarm/issues/3#issuecomment-7078340560).

- One repository for Rust, TypeScript and Docker: contract changes stay one PR.
- Contracts under `api/`; proto is the only hand-written API contract; OpenAPI and TypeScript are generated from it.
- The browser speaks HTTP JSON, transcoded in process from `google.api.http` annotations; we start with structured-proxy in embedded mode inside `crates/transcode`.
- Separate `mintswarm-server` and `mintswarm` binaries, so client machines carry no server code.
- `cargo xtask` for repository tasks.
- No decision records in the repository: it holds the current and approved target state, the tracker holds the reasoning.
