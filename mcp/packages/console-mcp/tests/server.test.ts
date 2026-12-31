import {
  create,
  equals,
  fromJson,
  toJson,
  type JsonObject,
  type Message,
} from "@bufbuild/protobuf";
import { Code } from "@connectrpc/connect";
import {
  ListProjectsRequestSchema,
  ListProjectsResponseSchema,
  ListItemsResponseSchema,
  ListPullsResponseSchema,
  ListJobsResponseSchema,
  ListReviewLogResponseSchema,
  ListStageRunsResponseSchema,
  ListWarningsResponseSchema,
  ObserveService,
} from "@gen/mintswarm/control/v1/observe_pb";
import {
  BudgetSchema,
  FieldDriftFinding,
  ItemSchema,
  JobSchema,
  PullSchema,
  WarningKind,
} from "@gen/mintswarm/control/v1/resources_pb";
import { FindingSeverity, ResponseKind, ReviewVerdict } from "@gen/mintswarm/runner/v1/artefact_pb";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { InMemoryTransport } from "@modelcontextprotocol/sdk/inMemory.js";
import { afterAll, beforeAll, beforeEach, describe, expect, it } from "vitest";
import { createClients, SignIn } from "../src/plane.js";
import { startConsole } from "../src/server.js";
import { findTool } from "../src/tools.js";
import { FakeObserve, planeError } from "./fake-observe.js";
import { fileStore, LIMITS, ManualScheduler, temporaryRoot, warnLine } from "./harness.js";

/** The administration tools, listed after login and link in this order. */
const AUTH_TOOL_NAMES = ["fresh_sign_in", "session", "accepted_state", "accept_owners"];

/** The directive tools, served beside the observe tools. */
const DIRECTIVE_TOOL_NAMES = ["directive_acknowledge", "directive_list", "directive_release"];

/** The ticket tools, served after the directive tools. */
const TICKET_TOOL_NAMES = ["draft_ticket", "validate_ticket", "search_tickets", "submit_ticket"];

/** The console MCP over the plane at `url`, composed by `startConsole` with no parent identity. */
function composed(url: URL): ReturnType<typeof startConsole> {
  const root = temporaryRoot();
  const signIn = new SignIn({ store: fileStore(root), origin: url.origin, warn: warnLine });
  return startConsole({
    root,
    identity: undefined,
    scheduler: new ManualScheduler(),
    clients: createClients(url, signIn),
    signIn,
    limits: LIMITS,
  });
}

/** One tool's case: its RPC, the arguments it is called with, and the answer the fake gives. */
interface ToolCase {
  readonly method: keyof typeof ObserveService.method;
  readonly args: JsonObject;
  readonly answer: { readonly value: Message };
}

const CASES: Record<string, ToolCase> = {
  list_projects: {
    method: "listProjects",
    args: { page_size: 10, page_token: "t1" },
    answer: {
      value: create(ListProjectsResponseSchema, {
        projects: [{ project: "mintswarm", trackerRepository: "mintswarm/mintswarm" }],
        nextPageToken: "t2",
      }),
    },
  },
  list_items: {
    method: "listItems",
    args: {
      project: "mintswarm",
      states: ["implementing"],
      open: true,
      kinds: ["ITEM_KIND_IMPLEMENTATION"],
      parent: "1651",
      updated_after: "2026-12-14T00:00:00Z",
      view: "ITEM_VIEW_FULL",
    },
    answer: {
      value: create(ListItemsResponseSchema, {
        items: [{ project: "mintswarm", number: 1822n, shortTitle: "observe tools" }],
      }),
    },
  },
  get_item: {
    method: "getItem",
    args: { project: "mintswarm", number: 1822 },
    answer: { value: create(ItemSchema, { project: "mintswarm", number: 1822n, admitted: true }) },
  },
  list_pulls: {
    method: "listPulls",
    args: {
      project: "mintswarm",
      repositories: ["mintswarm/mintswarm"],
      phases: ["PULL_PHASE_READY"],
    },
    answer: {
      value: create(ListPullsResponseSchema, {
        pulls: [{ project: "mintswarm", repository: "mintswarm/mintswarm", number: 1830n }],
      }),
    },
  },
  get_pull: {
    method: "getPull",
    args: { project: "mintswarm", owner: "mintswarm", repo: "mintswarm", number: 1830 },
    answer: { value: create(PullSchema, { project: "mintswarm", number: 1830n, draft: true }) },
  },
  list_jobs: {
    method: "listJobs",
    args: {
      project: "mintswarm",
      statuses: ["JOB_STATUS_OPEN"],
      executors: ["EXECUTOR_RUNNER"],
      class: "JOB_CLASS_STAGE",
      ready: true,
    },
    answer: {
      value: create(ListJobsResponseSchema, { jobs: [{ job: "42", project: "mintswarm" }] }),
    },
  },
  get_job: {
    method: "getJob",
    args: { job: "42" },
    answer: { value: create(JobSchema, { job: "42", project: "mintswarm", attempts: 2 }) },
  },
  get_budget: {
    method: "getBudget",
    args: { project: "mintswarm" },
    answer: {
      value: create(BudgetSchema, {
        project: "mintswarm",
        planeTime: { seconds: 1_797_422_400n },
        accounts: [
          {
            nickname: "work",
            limits: [
              { name: "five_hour", usedPercent: 0, observedAt: { seconds: 1_797_422_100n } },
              { name: "seven_day" },
            ],
            reports: [
              {
                runner: "r1",
                harnesses: ["claude"],
                live: true,
                limits: [
                  { name: "five_hour", usedPercent: 0, observedAt: { seconds: 1_797_422_100n } },
                  { name: "seven_day" },
                ],
              },
            ],
          },
        ],
      }),
    },
  },
  list_runs: {
    method: "listStageRuns",
    args: { project: "mintswarm", item: 1822, kinds: ["JOB_KIND_ANALYSE"], running: false },
    answer: {
      value: create(ListStageRunsResponseSchema, {
        stageRuns: [{ attempt: "a1", job: "42", project: "mintswarm", item: 1822n }],
      }),
    },
  },
  list_warnings: {
    method: "listWarnings",
    args: {
      project: "mintswarm",
      kinds: ["WARNING_KIND_FIELD_DRIFT", "WARNING_KIND_GITHUB_OUTAGE"],
      plane_wide: false,
    },
    answer: {
      value: create(ListWarningsResponseSchema, {
        warnings: [
          {
            id: "field_drift:0f",
            kind: WarningKind.FIELD_DRIFT,
            project: "mintswarm",
            summary: "Field drift on tracker issues, role priority: option_unmapped",
            openedAt: { seconds: 1_797_000_000n },
            details: {
              case: "fieldDrift",
              value: {
                tracker: "issues",
                role: "priority",
                finding: FieldDriftFinding.OPTION_UNMAPPED,
                option: { text: "P9", originalLength: 2 },
                issues: [1822n],
              },
            },
          },
          {
            id: "github_outage:3",
            kind: WarningKind.GITHUB_OUTAGE,
            summary: "GitHub Actions is not operational",
            details: {
              case: "githubOutage",
              value: { component: "Actions", status: "major_outage" },
            },
          },
        ],
        nextPageToken: "t2",
      }),
    },
  },
  list_review_log: {
    method: "listReviewLog",
    args: {
      project: "mintswarm",
      item: 1896,
      kinds: ["REVIEW_LOG_ENTRY_KIND_REVIEW", "REVIEW_LOG_ENTRY_KIND_CAP_DECISION"],
      judged_kinds: ["pr_diff"],
      passed: false,
      recorded_after: "2026-12-01T00:00:00Z",
      view: "REVIEW_LOG_VIEW_FULL",
      page_size: 5,
    },
    answer: {
      value: create(ListReviewLogResponseSchema, {
        entries: [
          {
            entry: "01930000-0000-7000-8000-000000000002",
            project: "mintswarm",
            item: 1896n,
            run: "01930000-0000-7000-8000-111100000000",
            pipeline: "implement",
            callPath: "root/5/cap",
            round: 2,
            job: "43",
            recordedAt: { seconds: 1_797_000_100n },
            body: {
              case: "capDecision",
              value: {
                outcome: "accept",
                person: "zmij",
                reviewEntry: "01930000-0000-7000-8000-000000000001",
              },
            },
          },
          {
            entry: "01930000-0000-7000-8000-000000000001",
            project: "mintswarm",
            item: 1896n,
            run: "01930000-0000-7000-8000-111100000000",
            pipeline: "implement",
            callPath: "root/2/review",
            round: 2,
            judged: { kind: "pr_diff", revision: "0123456789abcdef0123456789abcdef01234567" },
            job: "41",
            attempt: "a-1",
            recordedAt: { seconds: 1_797_000_000n },
            body: {
              case: "review",
              value: {
                verdict: ReviewVerdict.CHANGES_REQUIRED,
                counts: { major: 1 },
                findings: [
                  {
                    id: { text: "F1", originalLength: 2 },
                    severity: FindingSeverity.MAJOR,
                    location: { text: "a.rs", originalLength: 4 },
                    claim: { text: "A claim.", originalLength: 8 },
                    evidence: { text: "Some evidence.", originalLength: 14 },
                    suggestedFix: { text: "A fix.", originalLength: 6 },
                    answer: {
                      response: ResponseKind.DISPUTED,
                      detail: { text: "It holds.", originalLength: 9 },
                    },
                  },
                ],
              },
            },
          },
        ],
        nextPageToken: "t2",
      }),
    },
  },
};

describe("the console MCP against a scripted ObserveService", () => {
  const fake = new FakeObserve();
  const client = new Client({ name: "server-test", version: "0.0.0" });

  /** Calls `name` and returns its one text block and whether it is an error. */
  async function call(
    name: string,
    args?: Record<string, unknown>,
  ): Promise<{ isError: boolean; text: string }> {
    const result = await client.callTool(args === undefined ? { name } : { name, arguments: args });
    const content = result.content as { type: string; text?: string }[];
    expect(content).toHaveLength(1);
    expect(content[0]?.type).toBe("text");
    return { isError: result.isError === true, text: content[0]?.text ?? "" };
  }

  beforeAll(async () => {
    await fake.start();
    const [clientSide, serverSide] = InMemoryTransport.createLinkedPair();
    await composed(fake.url).mcp.connect(serverSide);
    await client.connect(clientSide);
  });

  afterAll(async () => {
    await client.close();
    await fake.close();
  });

  beforeEach(() => {
    fake.reset();
  });

  it("lists the login, link, administration, observe, directive and ticket tools, each with an object input schema", async () => {
    const { tools } = await client.listTools();
    expect(tools.map((tool) => tool.name).sort()).toEqual(
      [
        "login",
        "link",
        ...AUTH_TOOL_NAMES,
        ...Object.keys(CASES),
        "tail_events",
        "get_event",
        ...DIRECTIVE_TOOL_NAMES,
        ...TICKET_TOOL_NAMES,
      ].sort(),
    );
    for (const tool of tools) {
      expect(tool.inputSchema.type).toBe("object");
      expect(tool.inputSchema["additionalProperties"]).toBe(false);
      expect(tool.description).toMatch(
        tool.name === "login" || tool.name === "link" || AUTH_TOOL_NAMES.includes(tool.name)
          ? /AuthService\./
          : DIRECTIVE_TOOL_NAMES.includes(tool.name)
            ? /(Observe|Control)Service\./
            : TICKET_TOOL_NAMES.includes(tool.name)
              ? /IntakeService\./
              : /(Observe|Watch)Service\./,
      );
    }
    const login = tools.find((tool) => tool.name === "login");
    expect(login?.description).toMatch(/relay all three to the person word for word/);
    expect(login?.description).toMatch(/check that the description names their own client/);
    expect(login?.description).toMatch(/replaces the current session token/);
    expect(tools.map((tool) => tool.name).slice(0, 6)).toEqual([
      "login",
      "link",
      ...AUTH_TOOL_NAMES,
    ]);
    const link = tools.find((tool) => tool.name === "link");
    expect(link?.description).toMatch(/relay both to the person word for word/);
    expect(link?.inputSchema).toEqual({
      type: "object",
      properties: {},
      additionalProperties: false,
    });
  });

  it("names itself console-mcp on every call", async () => {
    await call("list_projects");
    expect(fake.calls.map((recorded) => recorded.client)).toEqual(["console-mcp"]);
  });

  it.each(Object.entries(CASES))(
    "%s makes one call of its RPC with its arguments and answers its proto JSON",
    async (name, { method, args, answer }) => {
      fake.answers.set(method, answer);
      const result = await call(name, args);
      expect(result.isError).toBe(false);
      expect(fake.calls).toHaveLength(1);
      const [recorded] = fake.calls;
      expect(recorded?.method).toBe(method);
      const desc = ObserveService.method[method];
      const expected = fromJson(desc.input, args);
      expect(
        recorded !== undefined && equals(desc.input, recorded.request as never, expected),
      ).toBe(true);
      expect(JSON.parse(result.text)).toEqual(
        toJson(desc.output, answer.value as never, { useProtoFieldName: true }),
      );
    },
  );

  it("keeps a reported 0 % apart from a share that is not known", async () => {
    const budget = CASES["get_budget"];
    expect(budget).toBeDefined();
    if (budget !== undefined) {
      fake.answers.set(budget.method, budget.answer);
    }
    const result = await call("get_budget", { project: "mintswarm" });
    expect(JSON.parse(result.text)).toMatchObject({
      accounts: [{ limits: [{ name: "five_hour", used_percent: 0 }, { name: "seven_day" }] }],
    });
    expect(result.text.match(/"used_percent"/g)).toHaveLength(2);
  });

  it("serves when a figure was measured, and leaves an unknown time out", async () => {
    const budget = CASES["get_budget"];
    expect(budget).toBeDefined();
    if (budget !== undefined) {
      fake.answers.set(budget.method, budget.answer);
    }
    const result = await call("get_budget", { project: "mintswarm" });
    expect(JSON.parse(result.text)).toMatchObject({
      accounts: [{ limits: [{ observed_at: "2026-12-16T11:55:00Z" }, { name: "seven_day" }] }],
    });
    expect(result.text.match(/"observed_at"/g)).toHaveLength(2);
    expect(findTool("get_budget")?.description).toContain("observed_at");
  });

  it("reads a call with no arguments as an empty request", async () => {
    const result = await call("list_projects");
    expect(result.isError).toBe(false);
    expect(fake.calls).toHaveLength(1);
    const [recorded] = fake.calls;
    expect(recorded?.method).toBe("listProjects");
    expect(
      recorded !== undefined &&
        equals(
          ListProjectsRequestSchema,
          recorded.request as never,
          create(ListProjectsRequestSchema),
        ),
    ).toBe(true);
  });

  it.each([
    ["getItem", "get_item", Code.NotFound, "NOT_FOUND", "PROJECT_NOT_FOUND"],
    ["listItems", "list_items", Code.InvalidArgument, "INVALID_ARGUMENT", "PAGE_TOKEN_INVALID"],
  ] as const)(
    "answers a scripted %s error with its code and reason",
    async (method, name, code, codeName, reason) => {
      fake.answers.set(method, { error: planeError(code, reason, "no such thing") });
      const result = await call(name, { project: "nowhere" });
      expect(result.isError).toBe(true);
      expect(result.text).toBe(`${codeName}: ${reason}: no such thing`);
      expect(fake.calls).toHaveLength(1);
    },
  );

  it("answers an unknown argument field as invalid argument and makes no call", async () => {
    const result = await call("list_projects", { no_such_field: 1 });
    expect(result.isError).toBe(true);
    expect(result.text).toMatch(/^invalid argument: /);
    expect(fake.calls).toHaveLength(0);
  });

  it("answers an unknown tool with one line", async () => {
    const result = await call("no_such_tool", {});
    expect(result).toEqual({ isError: true, text: "unknown tool: no_such_tool" });
  });
});

describe("the console MCP with the plane gone", () => {
  it("answers UNAVAILABLE", async () => {
    const fake = new FakeObserve();
    await fake.start();
    const url = fake.url;
    await fake.close();
    const client = new Client({ name: "server-test", version: "0.0.0" });
    const [clientSide, serverSide] = InMemoryTransport.createLinkedPair();
    await composed(url).mcp.connect(serverSide);
    await client.connect(clientSide);
    try {
      const result = await client.callTool({ name: "list_projects", arguments: {} });
      expect(result.isError).toBe(true);
      const content = result.content as { type: string; text?: string }[];
      expect(content[0]?.text).toMatch(/^UNAVAILABLE: /);
      expect(content).toHaveLength(1);
    } finally {
      await client.close();
    }
  });
});
