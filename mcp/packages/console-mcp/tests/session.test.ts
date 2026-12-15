import { existsSync, readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { create } from "@bufbuild/protobuf";
import { Code, ConnectError } from "@connectrpc/connect";
import {
  ReleaseDirectiveResponseSchema,
  type AcknowledgeDirectiveRequest,
  type ReleaseDirectiveRequest,
  type RenewDirectivesRequest,
} from "@gen/mintswarm/control/v1/control_pb";
import type { ListDirectivesRequest } from "@gen/mintswarm/control/v1/observe_pb";
import { JobSchema } from "@gen/mintswarm/control/v1/resources_pb";
import { JobKind } from "@gen/mintswarm/job/v1/job_pb";
import { afterAll, beforeAll, beforeEach, describe, expect, it } from "vitest";
import { recordPath, type ProcessIdentity } from "../src/identity.js";
import { holdLimitSeconds, readLimits, runnerBinary, STAGE_KINDS } from "../src/limits.js";
import { FakeObserve } from "./fake-observe.js";
import {
  fakeRunner,
  fence,
  heldDirective,
  LIMITS,
  ManualScheduler,
  renewal,
  startSession,
  temporaryRoot,
  type Session,
} from "./harness.js";

/** How long a test that runs a fake runner gets: its first run is slow on some systems. */
const SPAWN_TIMEOUT_MS = 30_000;

const PARENT: ProcessIdentity = { pid: 4242, started: "Tue Dec 15 10:00:00 2026" };
const OTHER_PARENT: ProcessIdentity = { pid: 4242, started: "Tue Dec 15 11:30:00 2026" };

/** Canonical UUIDv7 text. */
const UUID_V7 = /^[0-9a-f]{8}-[0-9a-f]{4}-7[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/;

/** Canonical lower-case UUID text. */
const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;

/** The repository root. */
const repositoryRoot = fileURLToPath(new URL("../../../../", import.meta.url));

describe("the session identity and restarts", () => {
  const fake = new FakeObserve();
  const sessions: Session[] = [];

  /** Starts a session and keeps it for closing. */
  async function session(options: Parameters<typeof startSession>[0]): Promise<Session> {
    const started = await startSession(options);
    sessions.push(started);
    return started;
  }

  /** Acknowledges an implement directive of job 1 on `on`. */
  async function acknowledgeImplement(on: Session): Promise<void> {
    const held = fence("1", "a1", 1n);
    fake.queue("acknowledgeDirective", {
      value: heldDirective("1", "a1", 1n, JobKind.IMPLEMENT, on.scheduler.time),
    });
    fake.queue("renewDirectives", { value: renewal({ renewed: [held], held: [held] }) });
    const result = await on.call("directive_acknowledge", { job: "1" });
    expect(result.isError).toBe(false);
  }

  beforeAll(async () => {
    await fake.start();
  });

  afterAll(async () => {
    for (const started of sessions) {
      await started.close();
    }
    await fake.close();
  });

  beforeEach(() => {
    fake.reset();
  });

  it("a restart under the same parent keeps its identity and re-adopts held", async () => {
    const root = temporaryRoot();
    const first = await session({ fake, root, identity: PARENT });
    await acknowledgeImplement(first);
    await first.close();

    fake.reset();
    const scheduler = new ManualScheduler();
    scheduler.time = first.scheduler.time + 10_000;
    fake.queue("renewDirectives", { value: renewal({ held: [fence("1", "a1", 1n)] }) });
    const second = await session({ fake, root, identity: PARENT, scheduler });
    expect(second.console.session).toBe(first.console.session);
    expect((fake.callsOf("renewDirectives")[0]?.request as RenewDirectivesRequest).session).toBe(
      first.console.session,
    );
    expect(second.console.leases.fence("1")).toEqual({
      job: "1",
      attempt: "a1",
      leaseEpoch: 1n,
    });
    expect(fake.callsOf("getJob")).toHaveLength(0);
    expect(scheduler.delay("hold-limit")).toBe(20_000);

    await scheduler.fire("renewal");
    const renewed = fake.callsOf("renewDirectives")[1]?.request as RenewDirectivesRequest;
    expect(renewed.session).toBe(first.console.session);
    expect(renewed.fences.map((sent) => sent.job)).toEqual(["1"]);
  });

  it("a restart adopts a held fence the record lacks, with its kind from GetJob", async () => {
    const root = temporaryRoot();
    fake.queue("renewDirectives", { value: renewal({ held: [fence("9", "a9", 2n)] }) });
    fake.queue("getJob", {
      value: create(JobSchema, {
        job: "9",
        kind: { kind: { case: "jobKind", value: JobKind.REVIEW } },
      }),
    });
    const on = await session({ fake, root, identity: PARENT });
    expect(on.console.leases.fence("9")).toEqual({ job: "9", attempt: "a9", leaseEpoch: 2n });
    expect(on.scheduler.delay("hold-limit")).toBe(
      holdLimitSeconds(LIMITS, "JOB_KIND_REVIEW") * 1000,
    );
  });

  it("a failed start renewal is retried every interval until one answers", async () => {
    const root = temporaryRoot();
    const first = await session({ fake, root, identity: PARENT });
    await acknowledgeImplement(first);
    await first.close();

    fake.reset();
    const unavailable = { error: new ConnectError("the plane is down", Code.Unavailable) };
    fake.queue("renewDirectives", unavailable, unavailable, {
      value: renewal({ held: [fence("1", "a1", 1n)] }),
    });
    const second = await session({ fake, root, identity: PARENT, start: false });
    await expect(second.console.leases.start()).rejects.toThrow();
    expect(second.scheduler.delay("renewal")).toBe(20_000);
    expect(second.scheduler.delay("hold-limit")).toBeUndefined();

    await second.scheduler.fire("renewal");
    expect(second.scheduler.delay("renewal")).toBe(20_000);
    expect(second.console.leases.fence("1")).toBeUndefined();

    await second.scheduler.fire("renewal");
    expect(second.console.leases.fence("1")).toEqual({ job: "1", attempt: "a1", leaseEpoch: 1n });
    expect(second.scheduler.delay("hold-limit")).toBeDefined();
    const sent = fake
      .callsOf("renewDirectives")
      .map((call) => (call.request as RenewDirectivesRequest).fences.length);
    expect(sent).toEqual([0, 0, 0]);
    const slots = new Set(second.scheduler.events.map((event) => event.slot));
    expect([...slots].sort()).toEqual(["hold-limit", "renewal"]);
  });

  it("a start renewal that answers with nothing held leaves no timer armed", async () => {
    const on = await session({ fake, root: temporaryRoot(), identity: PARENT });
    expect(on.scheduler.delay("renewal")).toBeUndefined();
    expect(on.scheduler.delay("hold-limit")).toBeUndefined();
  });

  it("a restart does not re-adopt a given-up fence", async () => {
    const root = temporaryRoot();
    const first = await session({ fake, root, identity: PARENT });
    await acknowledgeImplement(first);
    fake.queue("releaseDirective", {
      value: create(ReleaseDirectiveResponseSchema, { directive: { job: { job: "1" } } }),
    });
    first.scheduler.time += 30_000;
    await first.scheduler.fire("hold-limit");
    await first.console.leases.releasing({ job: "1", attempt: "a1", leaseEpoch: 1n });
    await first.close();

    fake.reset();
    fake.queue("renewDirectives", { value: renewal({ held: [fence("1", "a1", 1n)] }) });
    const second = await session({ fake, root, identity: PARENT });
    expect(second.console.leases.fence("1")).toBeUndefined();
    expect(second.scheduler.delay("renewal")).toBeUndefined();
  });

  it("a different parent gets a new identity", async () => {
    const root = temporaryRoot();
    const first = await session({ fake, root, identity: PARENT });
    const second = await session({ fake, root, identity: OTHER_PARENT });
    expect(second.console.session).not.toBe(first.console.session);
    expect(existsSync(recordPath(root, PARENT))).toBe(true);
    expect(existsSync(recordPath(root, OTHER_PARENT))).toBe(true);
    expect(recordPath(root, OTHER_PARENT)).toBe(
      join(root, "build", "console-mcp", "sessions", "4242-Tue_Dec_15_11_30_00_2026.json"),
    );
    const stored = JSON.parse(readFileSync(recordPath(root, OTHER_PARENT), "utf8")) as {
      session: string;
      parent_pid: number;
      parent_started: string;
    };
    expect(stored).toMatchObject({
      session: second.console.session,
      parent_pid: 4242,
      parent_started: OTHER_PARENT.started,
    });
  });

  it("no parent identity takes a fresh identity each start and keeps no record", async () => {
    const root = temporaryRoot();
    const first = await session({ fake, root, identity: undefined });
    const second = await session({ fake, root, identity: undefined });
    expect(second.console.session).not.toBe(first.console.session);
    expect(existsSync(join(root, "build"))).toBe(false);
  });

  it("ids are canonical UUIDs", async () => {
    const on = await session({ fake, root: temporaryRoot(), identity: PARENT });
    expect(on.console.session).toMatch(UUID_V7);
    await acknowledgeImplement(on);
    fake.queue("releaseDirective", {
      value: create(ReleaseDirectiveResponseSchema, { directive: { job: { job: "1" } } }),
    });
    await on.call("directive_release", { job: "1", abandoned: {} });
    await on.call("directive_list", { project: "mintswarm" });
    const ids = [
      ...fake
        .callsOf("acknowledgeDirective")
        .map((call) => (call.request as AcknowledgeDirectiveRequest).requestId),
      ...fake
        .callsOf("releaseDirective")
        .map((call) => (call.request as ReleaseDirectiveRequest).requestId),
    ];
    expect(ids).toHaveLength(2);
    for (const id of ids) {
      expect(id).toMatch(UUID);
    }
    const sessionsSent = [
      ...fake
        .callsOf("acknowledgeDirective")
        .map((call) => (call.request as AcknowledgeDirectiveRequest).session),
      ...fake
        .callsOf("listDirectives")
        .map((call) => (call.request as ListDirectivesRequest).session),
    ];
    expect(new Set(sessionsSent)).toEqual(new Set([on.console.session]));
  });
});

describe("the hold limits", () => {
  it(
    "reads the limits tool wall-clock prints",
    async () => {
      const root = temporaryRoot();
      const binary = fakeRunner(join(root, "bin"), { implement: 30, review: 600, default: 3600 });
      const read = await readLimits(binary, join(root, "build", "runner"));
      expect(read).toEqual({
        ok: true,
        limits: {
          stages: new Map([
            ["implement", 30],
            ["review", 600],
          ]),
          default: 3600,
        },
      });
      expect(readFileSync(join(root, "bin", "runner-args"), "utf8")).toBe(
        `--work-dir\n${join(root, "build", "runner")}\ntool\nwall-clock\n`,
      );
    },
    SPAWN_TIMEOUT_MS,
  );

  it(
    "answers one failure line when tool wall-clock exits 2",
    async () => {
      const root = temporaryRoot();
      const binary = fakeRunner(join(root, "bin"), null);
      const read = await readLimits(binary, join(root, "build", "runner"));
      expect(read.ok).toBe(false);
      expect(read.ok ? "" : read.line).toMatch(/^console-mcp: [^\n]+$/);
    },
    SPAWN_TIMEOUT_MS,
  );

  it("finds the runner binary as the session MCP does", () => {
    expect(runnerBinary("/root", undefined)).toBe(
      join("/root", "build", "target", "debug", "mintswarm-runner"),
    );
    expect(runnerBinary("/root", "/bin-dir")).toBe(join("/bin-dir", "mintswarm-runner"));
    expect(runnerBinary("/root", "")).toBeNull();
  });

  it("gives a stage its listed limit and every other kind the default", () => {
    expect(holdLimitSeconds(LIMITS, "JOB_KIND_IMPLEMENT")).toBe(30);
    expect(holdLimitSeconds(LIMITS, "JOB_KIND_ANALYSE")).toBe(3600);
    expect(holdLimitSeconds(LIMITS, "JOB_KIND_GATES")).toBe(3600);
    expect(holdLimitSeconds(LIMITS, "JOB_KIND_PUSH")).toBe(3600);
    expect(holdLimitSeconds(LIMITS, "")).toBe(3600);
  });

  it("STAGE_KINDS matches the stage comments of JobKind in job.proto", () => {
    const proto = readFileSync(
      join(repositoryRoot, "api", "proto", "mintswarm", "job", "v1", "job.proto"),
      "utf8",
    );
    const start = proto.indexOf("enum JobKind {");
    const body = proto.slice(start, proto.indexOf("\n}", start));
    const values: { name: string; first: string }[] = [];
    let comment: string[] = [];
    for (const line of body.split("\n").map((text) => text.trim())) {
      if (line.startsWith("//")) {
        comment.push(line.replace(/^\/\/\s?/, ""));
        continue;
      }
      const value = /^(JOB_KIND_[A-Z_]+) = \d+;$/.exec(line);
      if (value?.[1] !== undefined) {
        values.push({ name: value[1], first: comment[0] ?? "" });
      }
      comment = [];
    }
    const stages = values.flatMap(({ name, first }) => {
      const stage = /^Stage `([a-z_]+)`/.exec(first)?.[1];
      return stage === undefined ? [] : [{ name, first, stage }];
    });
    const stageNames = new Set(stages.map(({ stage }) => stage));
    const expected = Object.fromEntries(
      stages.map(({ name, first, stage }) => {
        const mode = /\bin ([a-z]+) mode\b/.exec(first)?.[1];
        const key =
          mode !== undefined && (stageNames.has(mode) || mode === "address") ? mode : stage;
        return [name, key];
      }),
    );
    expect(STAGE_KINDS).toEqual(expected);
    expect(expected["JOB_KIND_ADDRESS"]).toBe("address");
    expect(expected["JOB_KIND_IMPLEMENT"]).toBe("implement");
  });
});

describe("the tests' build tree", () => {
  it("writes the session records under build/console-mcp/sessions", async () => {
    const fake = new FakeObserve();
    await fake.start();
    try {
      const root = temporaryRoot();
      const on = await startSession({ fake, root, identity: PARENT });
      await on.close();
      expect(readdirSync(join(root, "build", "console-mcp", "sessions"))).toEqual([
        "4242-Tue_Dec_15_10_00_00_2026.json",
      ]);
    } finally {
      await fake.close();
    }
  });
});
