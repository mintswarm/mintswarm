# Console MCP

The console MCP, `@mintswarm/console-mcp`, is the MCP server through which a person's own agent session reads the factory. Every tool it offers is one [Control API](control-api.md) call to the plane at the address in `MSW_PLANE_URL`; it reads no database and no tracker of its own. The design is [#578](https://github.com/mintswarm/mintswarm/issues/578).

## Where it lives

- [`mcp/packages/console-mcp/src/main.ts`](../../mcp/packages/console-mcp/src/main.ts): the launch, which checks `MSW_PLANE_URL` and connects the server on stdio.
- [`mcp/packages/console-mcp/src/plane.ts`](../../mcp/packages/console-mcp/src/plane.ts): `planeUrl`, the address check, and `createObserveClient`, the `ObserveService` client over gRPC.
- [`mcp/packages/console-mcp/src/tools.ts`](../../mcp/packages/console-mcp/src/tools.ts): the tool table and `inputSchema`, which derives each tool's input schema from its request message.
- [`mcp/packages/console-mcp/src/server.ts`](../../mcp/packages/console-mcp/src/server.ts): `createServer`, with its own `tools/list` and `tools/call` handlers.
- [`mcp/packages/console-mcp/src/errors.ts`](../../mcp/packages/console-mcp/src/errors.ts): `errorLine`, the one line a failed call answers with.
- [`mcp/packages/console-mcp/tests/`](../../mcp/packages/console-mcp/tests/): the tests, against an in-process fake `ObserveService` on a loopback port, and through the bundle.

The client is generated from [`api/proto/mintswarm/control/v1`](../../api/proto/mintswarm/control/v1) and its imports by `mcp/scripts/generate.mjs`, into `build/gen/es/`.

## Launch

`pnpm --dir mcp build` writes the bundle, `build/mcp/console-mcp/console-mcp.mjs`, the package's `bin`. A session starts it as a stdio MCP server, with `MSW_PLANE_URL` set to the plane's API listener: a typical value is `http://127.0.0.1:8788`, the `--api-listen` default of `mintswarm-server serve`. The tools call the Control API at that address, as gRPC over HTTP/2, cleartext for `http` and TLS for `https`.

`MSW_PLANE_URL` counts as unset when it is absent or empty, when it holds `${`, as a placeholder a launcher left unexpanded does, or when it is not an absolute `http` or `https` URL with a host. When it is unset, the console MCP writes one line to stderr, `console-mcp: MSW_PLANE_URL is unset or not an absolute http(s) URL`, without the value, and exits with 1 before it reads stdio.

## Observe tools

Each tool makes exactly one `ObserveService` call, `mintswarm.control.v1.ObserveService`:

| Tool | RPC | Answers |
| --- | --- | --- |
| `list_projects` | `ListProjects` | one page of the plane's projects |
| `list_items` | `ListItems` | one page of a project's work items |
| `get_item` | `GetItem` | one work item, with its linked pull requests |
| `list_pulls` | `ListPulls` | one page of a project's pull requests |
| `get_pull` | `GetPull` | one pull request |
| `list_jobs` | `ListJobs` | one page of a project's jobs on the queue |
| `get_job` | `GetJob` | one job on the queue |
| `list_runs` | `ListStageRuns` | one page of a project's stage runs |

Paging, filtering and each field's meaning are the RPC's own; [`observe.proto`](../../api/proto/mintswarm/control/v1/observe.proto) describes them.

The directive tools, which direct the factory through the Control API's directive calls, are planned.

## Arguments and answers

A tool's arguments are its request message's proto JSON, and its answer is the response's proto JSON, as one text block:

- keys are proto field names, such as `page_token`;
- 64-bit integers are written as strings, and read as strings or numbers;
- enums are their value names, such as `ITEM_VIEW_FULL`;
- times are RFC 3339 strings, such as `2026-12-14T00:00:00Z`.

A call with no arguments reads as an empty request. Each tool's input schema in `tools/list` is derived from its request message: one property per field, and no other property. An argument the request does not have is refused before any call is made.

## Errors

A failed call answers one `isError` text line:

- a Control API error: `<CODE>: <REASON>: <message>`, such as `NOT_FOUND: PROJECT_NOT_FOUND: …`, where the code is the gRPC code's name and the reason is the `ErrorInfo` reason in domain `mintswarm.dev`; the reason is left out when the status carries none;
- a call that reached no Control API, such as one to a plane that is down: `<CODE>: <message>` under the code the failure maps to, such as `UNAVAILABLE`;
- arguments the request refuses: `invalid argument: <what is wrong>`;
- a tool the console MCP does not serve: `unknown tool: <name>`.

Line breaks in a message are folded to spaces.
