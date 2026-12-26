import { readdirSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { create } from "@bufbuild/protobuf";
import { Code, ConnectError } from "@connectrpc/connect";
import {
  ReleaseDirectiveResponseSchema,
  type AcknowledgeDirectiveRequest,
  type DirectiveFence,
  type ReleaseDirectiveRequest,
  type RenewDirectivesRequest,
} from "@gen/mintswarm/control/v1/control_pb";
import {
  ListDirectivesResponseSchema,
  type ListDirectivesRequest,
} from "@gen/mintswarm/control/v1/observe_pb";
import { DirectiveSchema, DirectiveState } from "@gen/mintswarm/control/v1/resources_pb";
import { JobKind } from "@gen/mintswarm/job/v1/job_pb";
import { afterAll, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import type { Fence } from "../src/identity.js";
import { systemScheduler } from "../src/leases.js";
import { readLimits, type Limits } from "../src/limits.js";
import { FakeObserve, planeError, type Answer } from "./fake-observe.js";
import {
  fakeRunner,
  fence,
  heldDirective,
  renewal,
  startSession,
  temporaryRoot,
  type Session,
} from "./harness.js";

const IDENTITY = { pid: 4242, started: "Tue Dec 15 10:00:00 2026" };

/** An `UNAVAILABLE` answer, as the plane or the way to it gives. */
const UNAVAILABLE: Answer = { error: new ConnectError("the plane is down", Code.Unavailable) };

/** How long a test that runs a fake runner gets: its first run is slow on some systems. */
const SPAWN_TIMEOUT_MS = 30_000;

/** Waits a little real time, for calls in flight to land. */
function settle(): Promise<void> {
  return new Promise((resolve) => setTimeout(resolve, 5));
}

/** Runs `step` until `pending` settles, and answers what it settles to. */
async function drive<T>(pending: Promise<T>, step: () => Promise<void>): Promise<T> {
  const state = { done: false };
  const isDone = (): boolean => state.done;
  const tracked = pending.finally(() => {
    state.done = true;
  });
  for (let round = 0; round < 200 && !isDone(); round += 1) {
    await settle();
    if (!isDone()) {
      await step();
    }
  }
  return tracked;
}

/** Waits until `condition` holds. */
async function until(condition: () => boolean): Promise<void> {
  for (let round = 0; round < 400 && !condition(); round += 1) {
    await settle();
  }
  expect(condition()).toBe(true);
}

/** Counts the calls of `nextRenewal`, each a release that has its `UNAVAILABLE` and now waits. */
function countWaits(on: Session): () => number {
  const spy = vi.spyOn(on.console.leases, "nextRenewal");
  return () => spy.mock.calls.length;
}

/**
 * Runs `step` once for each wait `waits` counts from now on, until `pending` settles, and answers
 * what it settles to.
 */
async function driveWaits<T>(
  pending: Promise<T>,
  waits: () => number,
  step: () => Promise<void>,
): Promise<T> {
  let stepped = waits();
  return drive(pending, async () => {
    if (waits() > stepped) {
      stepped += 1;
      await step();
    }
  });
}

/** An answer held back until the test gives it. */
function heldBack(): { answer: Promise<Answer>; give: (answer: Answer) => void } {
  let give: (answer: Answer) => void = () => undefined;
  const answer = new Promise<Answer>((resolve) => {
    give = resolve;
  });
  return { answer, give };
}

/** The fences a renewal request carried, as `job/attempt/epoch` text. */
function sent(request: unknown): string[] {
  return (request as RenewDirectivesRequest).fences.map(
    (sentFence) => `${sentFence.job}/${sentFence.attempt}/${String(sentFence.leaseEpoch)}`,
  );
}

/** The fence of a message. */
function fenceOf(message: DirectiveFence): Fence {
  return { job: message.job, attempt: message.attempt, leaseEpoch: message.leaseEpoch };
}

describe("the directive tools", () => {
  const fake = new FakeObserve();
  const sessions: Session[] = [];

  /** A session on a fresh root. */
  async function session(options: { limits?: Limits | null } = {}): Promise<Session> {
    const started = await startSession({
      fake,
      root: temporaryRoot(),
      identity: IDENTITY,
      ...options,
    });
    sessions.push(started);
    return started;
  }

  /** Acknowledges `job`, granted under `held`, with the take's renewal answering `expiresAtMs`. */
  async function acknowledge(
    on: Session,
    held: DirectiveFence,
    kind: JobKind,
    expiresAtMs = on.scheduler.time + 60_000,
  ): Promise<{ isError: boolean; text: string }> {
    fake.queue("acknowledgeDirective", {
      value: heldDirective(held.job, held.attempt, held.leaseEpoch, kind, on.scheduler.time),
    });
    fake.queue("renewDirectives", {
      value: renewal({ renewed: [held], held: [held], expiresAtMs, renewAfterSeconds: 20 }),
    });
    return on.call("directive_acknowledge", { job: held.job });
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

  it("directive_list answers one ListDirectives call with the session's id", async () => {
    const on = await session();
    fake.reset();
    const pending = create(DirectiveSchema, { job: { job: "7" }, state: DirectiveState.PENDING });
    const held = create(DirectiveSchema, { job: { job: "8" }, state: DirectiveState.HELD });
    fake.queue("listDirectives", {
      value: create(ListDirectivesResponseSchema, { directives: [pending, held] }),
    });
    const result = await on.call("directive_list", { project: "mintswarm" });
    expect(result.isError).toBe(false);
    const calls = fake.callsOf("listDirectives");
    expect(calls).toHaveLength(1);
    const request = calls[0]?.request as ListDirectivesRequest;
    expect(request.session).toBe(on.console.session);
    expect(request.project).toBe("mintswarm");
    const answer = JSON.parse(result.text) as { directives: { job: { job: string } }[] };
    expect(answer.directives.map((directive) => directive.job.job)).toEqual(["7", "8"]);
  });

  it("directive_list refuses a session argument and makes no call", async () => {
    const on = await session();
    fake.reset();
    const result = await on.call("directive_list", { session: "x" });
    expect(result.isError).toBe(true);
    expect(result.text).toMatch(/^invalid argument: /);
    expect(fake.calls).toHaveLength(0);
  });

  it("directive_acknowledge reports DIRECTIVE_TAKEN", async () => {
    const on = await session();
    fake.queue("acknowledgeDirective", {
      error: planeError(Code.FailedPrecondition, "DIRECTIVE_TAKEN", "held by runner:r1"),
    });
    const result = await on.call("directive_acknowledge", { job: "42" });
    expect(result.isError).toBe(true);
    expect(result.text).toMatch(/^FAILED_PRECONDITION: DIRECTIVE_TAKEN: /);
    expect(on.console.leases.fence("42")).toBeUndefined();
  });

  it.each([
    ["gone", "the job is gone"],
    ["not offered", "the job is not offered"],
  ])(
    "directive_acknowledge reports DIRECTIVE_NOT_FOUND as a no-op for a %s job",
    async (_, message) => {
      const on = await session();
      fake.queue("acknowledgeDirective", {
        error: planeError(Code.NotFound, "DIRECTIVE_NOT_FOUND", message),
      });
      const result = await on.call("directive_acknowledge", { job: "42" });
      expect(result.isError).toBe(false);
      expect(JSON.parse(result.text)).toEqual({
        no_op: true,
        reason: "DIRECTIVE_NOT_FOUND",
        message,
      });
      expect(on.console.leases.fence("42")).toBeUndefined();
    },
  );

  it("directive_acknowledge without hold limits is refused and makes no call", async () => {
    const on = await session({ limits: null });
    fake.reset();
    const result = await on.call("directive_acknowledge", { job: "42" });
    expect(result.isError).toBe(true);
    expect(result.text).toContain("hold limits");
    expect(fake.calls).toHaveLength(0);
  });

  it("a retried acknowledge reuses its request_id", async () => {
    const on = await session();
    fake.queue("acknowledgeDirective", UNAVAILABLE);
    const held = fence("42", "a1", 3n);
    const result = await acknowledge(on, held, JobKind.REVIEW);
    expect(result.isError).toBe(false);
    const ids = fake
      .callsOf("acknowledgeDirective")
      .map((call) => (call.request as AcknowledgeDirectiveRequest).requestId);
    expect(ids).toHaveLength(2);
    expect(ids[0]).toBe(ids[1]);
    expect(on.console.leases.fence("42")).toEqual(fenceOf(held));
  });

  it("a retried release reuses its request_id", async () => {
    const on = await session();
    const held = fence("42", "a1", 3n);
    await acknowledge(on, held, JobKind.REVIEW);
    fake.queue("releaseDirective", UNAVAILABLE, {
      value: create(ReleaseDirectiveResponseSchema, {
        directive: create(DirectiveSchema, { job: { job: "42" } }),
      }),
    });
    const result = await drive(on.call("directive_release", { job: "42", abandoned: {} }), () => {
      fake.queue("renewDirectives", { value: renewal({ renewed: [held], held: [held] }) });
      return on.scheduler.fire("renewal");
    });
    expect(result.isError).toBe(false);
    expect(JSON.parse(result.text)).toEqual({ directive: { job: { job: "42" } }, granted: [] });
    const releases = fake
      .callsOf("releaseDirective")
      .map((call) => call.request as ReleaseDirectiveRequest);
    expect(releases).toHaveLength(2);
    expect(releases[0]?.requestId).toBe(releases[1]?.requestId);
    expect(releases[0]?.result.case).toBe("abandoned");
    expect(on.console.leases.fence("42")).toBeUndefined();
  });

  it("directive_release refuses a job it holds no directive of, and two results", async () => {
    const on = await session();
    const held = fence("42", "a1", 3n);
    await acknowledge(on, held, JobKind.REVIEW);
    fake.reset();
    const unknown = await on.call("directive_release", { job: "43", abandoned: {} });
    const both = await on.call("directive_release", {
      job: "42",
      abandoned: {},
      published: { head: "abc" },
    });
    const twoPlaces = await on.call("directive_release", {
      job: "42",
      published: { head: "abc", outcome: "done" },
    });
    for (const result of [unknown, both, twoPlaces]) {
      expect(result.isError).toBe(true);
      expect(result.text).toMatch(/^invalid argument: /);
    }
    expect(fake.calls).toHaveLength(0);
  });

  it.each([
    {
      name: "UNIMPLEMENTED, whose fence goes on being renewed",
      args: { published: { head: "0123abcd" } },
      error: planeError(Code.Unimplemented, "PUBLISHED_UNIMPLEMENTED", "not read yet"),
      code: "UNIMPLEMENTED",
      reason: "PUBLISHED_UNIMPLEMENTED",
      revoked: false,
    },
    {
      name: "DIRECTIVE_FENCE_STALE, whose fence is dropped once renewal answers it revoked",
      args: { abandoned: {} },
      error: planeError(Code.Aborted, "DIRECTIVE_FENCE_STALE", "the fence does not match"),
      code: "ABORTED",
      reason: "DIRECTIVE_FENCE_STALE",
      revoked: true,
    },
  ])(
    "a refused release reports its code, reason, message and lease: $name",
    async ({ args, error, code, reason, revoked }) => {
      const on = await session();
      const held = fence("42", "a1", 3n);
      await acknowledge(on, held, JobKind.REVIEW);
      fake.queue("releaseDirective", { error });
      fake.queue("renewDirectives", {
        value: revoked ? renewal({ revoked: [held] }) : renewal({ renewed: [held], held: [held] }),
      });
      const result = await on.call("directive_release", { job: "42", ...args });
      expect(result.isError).toBe(true);
      expect(result.text).not.toContain("\n");
      expect(JSON.parse(result.text)).toEqual({
        refusal: { code, reason, message: error.rawMessage },
        lease: revoked ? "revoked" : "held",
      });
      fake.reset();
      if (revoked) {
        expect(on.console.leases.fence("42")).toBeUndefined();
        expect(on.scheduler.delay("renewal")).toBeUndefined();
      } else {
        await on.scheduler.fire("renewal");
        expect(sent(fake.callsOf("renewDirectives")[0]?.request)).toEqual(["42/a1/3"]);
      }
    },
  );

  it("a release refused UNAUTHENTICATED tells the user to log in again", async () => {
    const on = await session();
    const held = fence("42", "a1", 3n);
    await acknowledge(on, held, JobKind.REVIEW);
    const error = planeError(Code.Unauthenticated, "SESSION_EXPIRED", "the session has expired");
    fake.queue("releaseDirective", { error });
    fake.queue("renewDirectives", { value: renewal({ renewed: [held], held: [held] }) });
    const result = await on.call("directive_release", { job: "42", abandoned: {} });
    expect(result.isError).toBe(true);
    expect(JSON.parse(result.text)).toEqual({
      refusal: {
        code: "UNAUTHENTICATED",
        reason: "SESSION_EXPIRED",
        message: error.rawMessage,
        hint: "log in again with the login tool",
      },
      lease: "held",
    });
  });

  it("a failed fresh renewal reports unknown and keeps the fence", async () => {
    const on = await session();
    const held = fence("42", "a1", 3n);
    await acknowledge(on, held, JobKind.REVIEW);
    fake.queue("releaseDirective", {
      error: planeError(Code.Aborted, "DIRECTIVE_FENCE_STALE", "stale"),
    });
    fake.queue("renewDirectives", { error: new ConnectError("broken", Code.Internal) });
    const result = await on.call("directive_release", { job: "42", abandoned: {} });
    expect(JSON.parse(result.text)).toMatchObject({ lease: "unknown" });
    expect(on.console.leases.fence("42")).toEqual(fenceOf(held));
  });

  it("a release ends with lease unknown past expires_at", async () => {
    const on = await session();
    const held = fence("42", "a1", 3n);
    await acknowledge(on, held, JobKind.REVIEW, on.scheduler.time + 60_000);
    fake.answers.set("releaseDirective", UNAVAILABLE);
    fake.answers.set("renewDirectives", UNAVAILABLE);
    const waits = countWaits(on);
    const result = await driveWaits(
      on.call("directive_release", { job: "42", abandoned: {} }),
      waits,
      () => {
        on.scheduler.time += 20_000;
        return on.scheduler.fire("renewal");
      },
    );
    expect(result.isError).toBe(true);
    expect(JSON.parse(result.text)).toEqual({
      refusal: { code: "UNAVAILABLE", message: "the plane is down" },
      lease: "unknown",
    });
    const ids = new Set(
      fake
        .callsOf("releaseDirective")
        .map((call) => (call.request as ReleaseDirectiveRequest).requestId),
    );
    expect(ids.size).toBe(1);
    // At 0, 20, 40 and 60 s: the lease has expired only after the fourth wait.
    expect(fake.callsOf("releaseDirective")).toHaveLength(4);
  });

  it("a release whose fence the hold limit took reports the hold-limit release", async () => {
    const on = await session();
    const held = fence("42", "a1", 3n);
    await acknowledge(on, held, JobKind.IMPLEMENT);
    let settleHoldLimit: (answer: Answer) => void = () => undefined;
    const holdLimitAnswer = new Promise<Answer>((resolve) => {
      settleHoldLimit = resolve;
    });
    fake.queue("releaseDirective", UNAVAILABLE, holdLimitAnswer);
    let settled = false;
    const pending = on.call("directive_release", { job: "42", abandoned: {} }).finally(() => {
      settled = true;
    });
    await until(() => fake.callsOf("releaseDirective").length === 1);
    on.scheduler.time += 30_000;
    await on.scheduler.fire("hold-limit");
    await until(() => fake.callsOf("releaseDirective").length === 2);
    await settle();
    expect(settled).toBe(false);
    settleHoldLimit({
      value: create(ReleaseDirectiveResponseSchema, {
        directive: create(DirectiveSchema, { job: { job: "42" } }),
      }),
    });
    const result = await pending;
    expect(result.isError).toBe(true);
    expect(JSON.parse(result.text)).toEqual({
      hold_limit: { released: true, directive: { job: { job: "42" } } },
      lease: "unknown",
    });
    const timedOut = fake.callsOf("releaseDirective")[1]?.request as ReleaseDirectiveRequest;
    expect(timedOut.result.case).toBe("timedOut");
  });

  it("a release whose fence the hold limit took reports it while another fence is held", async () => {
    const on = await session();
    const implement = fence("1", "a1", 1n);
    const review = fence("2", "a2", 1n);
    await acknowledge(on, implement, JobKind.IMPLEMENT);
    await acknowledge(on, review, JobKind.REVIEW);
    fake.queue("releaseDirective", UNAVAILABLE, {
      value: create(ReleaseDirectiveResponseSchema, {
        directive: create(DirectiveSchema, { job: { job: "1" } }),
      }),
    });
    const waits = countWaits(on);
    const pending = on.call("directive_release", { job: "1", abandoned: {} });
    await until(() => waits() === 1);
    on.scheduler.time += 30_000;
    await on.scheduler.fire("hold-limit");
    // The next renewal no longer lists the given-up fence, so it prunes it.
    fake.queue("renewDirectives", { value: renewal({ renewed: [review], held: [review] }) });
    await on.scheduler.fire("renewal");
    const result = await pending;
    expect(result.isError).toBe(true);
    expect(JSON.parse(result.text)).toEqual({
      hold_limit: { released: true, directive: { job: { job: "1" } } },
      lease: "unknown",
    });
    expect(fake.callsOf("releaseDirective")).toHaveLength(2);
    expect(on.console.leases.fence("2")).toEqual(fenceOf(review));
  });

  describe("a release whose fence the hold limit takes during a call", () => {
    const implement = fence("1", "a1", 1n);
    const review = fence("2", "a2", 1n);
    const STALE: Answer = {
      error: planeError(Code.Aborted, "DIRECTIVE_FENCE_STALE", "the fence does not match"),
    };
    const RELEASED: Answer = {
      value: create(ReleaseDirectiveResponseSchema, {
        directive: create(DirectiveSchema, { job: { job: "1" } }),
      }),
    };
    const HOLD_LIMIT_REPORT = {
      hold_limit: { released: true, directive: { job: { job: "1" } } },
      lease: "unknown",
    };

    /** The result cases of the releases the plane received, in order. */
    function releaseCases(): (string | undefined)[] {
      return fake
        .callsOf("releaseDirective")
        .map((call) => (call.request as ReleaseDirectiveRequest).result.case);
    }

    /**
     * A session holding `implement`, which reaches its hold limit at 30 s, and `review`, which
     * keeps renewals going. The plane answers every release with success, and every renewal with
     * `review` alone, which prunes a given-up `implement`, unless the test queues another answer.
     */
    async function holdBoth(): Promise<Session> {
      const on = await session();
      await acknowledge(on, implement, JobKind.IMPLEMENT);
      await acknowledge(on, review, JobKind.REVIEW);
      fake.reset();
      fake.answers.set("releaseDirective", RELEASED);
      fake.answers.set("renewDirectives", {
        value: renewal({ renewed: [review], held: [review] }),
      });
      return on;
    }

    /** Lets the hold limit take `implement`, and waits until the plane has its release. */
    async function takeByHoldLimit(on: Session): Promise<void> {
      on.scheduler.time += 30_000;
      await on.scheduler.fire("hold-limit");
      await until(() => releaseCases().includes("timedOut"));
    }

    it.each([
      { name: "UNAVAILABLE after the renewal", given: UNAVAILABLE, renewed: true, retry: false },
      { name: "UNAVAILABLE before the renewal", given: UNAVAILABLE, renewed: false, retry: false },
      {
        name: "a retry's UNAVAILABLE after the renewal",
        given: UNAVAILABLE,
        renewed: true,
        retry: true,
      },
      { name: "a stale fence after the renewal", given: STALE, renewed: true, retry: false },
      { name: "a stale fence before the renewal", given: STALE, renewed: false, retry: false },
    ])("reports hold_limit for $name", async ({ given, renewed, retry }) => {
      const on = await holdBoth();
      const waits = countWaits(on);
      const { answer, give } = heldBack();
      fake.queue("releaseDirective", ...(retry ? [UNAVAILABLE] : []), answer);
      const pending = on.call("directive_release", { job: "1", abandoned: {} });
      if (retry) {
        await until(() => waits() === 1);
        fake.queue("renewDirectives", {
          value: renewal({ renewed: [implement, review], held: [implement, review] }),
        });
        await on.scheduler.fire("renewal");
      }
      const attempts = retry ? ["abandoned", "abandoned"] : ["abandoned"];
      await until(() => releaseCases().length === attempts.length);
      await takeByHoldLimit(on);
      if (renewed) {
        await on.scheduler.fire("renewal");
      }
      give(given);
      // A release that still waits here gets the renewal that prunes its fence.
      const result = await driveWaits(pending, waits, () => on.scheduler.fire("renewal"));
      expect(result.isError).toBe(true);
      expect(JSON.parse(result.text)).toEqual(HOLD_LIMIT_REPORT);
      expect(releaseCases()).toEqual([...attempts, "timedOut"]);
      // Once the hold limit has the fence, the release reports at once and waits for no renewal.
      expect(waits()).toBe(retry ? 1 : 0);
      expect(on.console.leases.fence("2")).toEqual(fenceOf(review));
    });

    it("reports hold_limit for a fence taken during a refusal's renewal", async () => {
      const on = await holdBoth();
      const { answer, give } = heldBack();
      fake.queue("releaseDirective", STALE);
      fake.queue("renewDirectives", answer);
      const pending = on.call("directive_release", { job: "1", abandoned: {} });
      await until(() => fake.callsOf("renewDirectives").length === 1);
      await takeByHoldLimit(on);
      give({ value: renewal({ renewed: [implement], held: [implement, review] }) });
      const result = await pending;
      expect(result.isError).toBe(true);
      expect(JSON.parse(result.text)).toEqual(HOLD_LIMIT_REPORT);
      expect(releaseCases()).toEqual(["abandoned", "timedOut"]);
      expect(on.console.leases.fence("2")).toEqual(fenceOf(review));
    });

    it("reports the release the plane answers the attempt with", async () => {
      const on = await holdBoth();
      const { answer, give } = heldBack();
      fake.queue("releaseDirective", answer);
      const pending = on.call("directive_release", { job: "1", abandoned: {} });
      await until(() => releaseCases().length === 1);
      await takeByHoldLimit(on);
      await on.scheduler.fire("renewal");
      give(RELEASED);
      const result = await pending;
      expect(result.isError).toBe(false);
      expect(JSON.parse(result.text)).toEqual({ directive: { job: { job: "1" } }, granted: [] });
      expect(releaseCases()).toEqual(["abandoned", "timedOut"]);
      expect(on.console.leases.fence("2")).toEqual(fenceOf(review));
    });
  });

  it("renewal runs every renew_after_seconds and drops a revoked fence", async () => {
    const on = await session();
    const first = fence("1", "a1", 1n);
    const second = fence("2", "a2", 1n);
    await acknowledge(on, first, JobKind.REVIEW);
    await acknowledge(on, second, JobKind.REVIEW);
    expect(on.scheduler.delay("renewal")).toBe(20_000);
    fake.reset();

    fake.queue("renewDirectives", {
      value: renewal({ renewed: [first, second], held: [first, second], renewAfterSeconds: 7 }),
    });
    await on.scheduler.fire("renewal");
    expect(sent(fake.callsOf("renewDirectives")[0]?.request)).toEqual(["1/a1/1", "2/a2/1"]);
    expect(on.scheduler.delay("renewal")).toBe(7_000);

    fake.queue("renewDirectives", {
      value: renewal({ revoked: [first], renewed: [second], held: [second], renewAfterSeconds: 7 }),
    });
    await on.scheduler.fire("renewal");
    expect(sent(fake.callsOf("renewDirectives")[1]?.request)).toEqual(["1/a1/1", "2/a2/1"]);

    fake.queue("renewDirectives", {
      value: renewal({ revoked: [second], renewAfterSeconds: 7 }),
    });
    await on.scheduler.fire("renewal");
    expect(sent(fake.callsOf("renewDirectives")[2]?.request)).toEqual(["2/a2/1"]);
    expect(on.scheduler.delay("renewal")).toBeUndefined();
  });

  it(
    "a hold past its stage's limit is released timed_out",
    async () => {
      const root = temporaryRoot();
      const read = await readLimits(
        fakeRunner(join(root, "bin"), { implement: 30, review: 600, default: 3600 }),
        join(root, "build", "runner"),
      );
      if (!read.ok) {
        throw new Error(read.line);
      }
      const on = await session({ limits: read.limits });
      const implement = fence("1", "a1", 1n);
      const push = fence("2", "a2", 1n);
      await acknowledge(on, implement, JobKind.IMPLEMENT);
      expect(on.scheduler.delay("hold-limit")).toBe(30_000);
      await acknowledge(on, push, JobKind.PUSH);
      expect(on.scheduler.delay("hold-limit")).toBe(30_000);
      fake.reset();

      on.scheduler.time += 30_000;
      await on.scheduler.fire("hold-limit");
      await on.console.leases.releasing(fenceOf(implement));
      const releases = fake.callsOf("releaseDirective");
      expect(releases).toHaveLength(1);
      const request = releases[0]?.request as ReleaseDirectiveRequest;
      expect(request.result.case).toBe("timedOut");
      expect([request.job, request.attempt, request.leaseEpoch]).toEqual(["1", "a1", 1n]);
      expect(request.session).toBe(on.console.session);
      expect(on.scheduler.delay("hold-limit")).toBe(3_600_000 - 30_000);

      await on.scheduler.fire("renewal");
      expect(sent(fake.callsOf("renewDirectives")[0]?.request)).toEqual(["2/a2/1"]);
    },
    SPAWN_TIMEOUT_MS,
  );

  it("a failed timed_out release is not re-adopted", async () => {
    const on = await session();
    const implement = fence("1", "a1", 1n);
    const push = fence("2", "a2", 1n);
    await acknowledge(on, implement, JobKind.IMPLEMENT);
    await acknowledge(on, push, JobKind.PUSH);
    fake.reset();
    fake.queue("releaseDirective", UNAVAILABLE, UNAVAILABLE, UNAVAILABLE);
    on.scheduler.time += 30_000;
    await on.scheduler.fire("hold-limit");
    expect(await on.console.leases.releasing(fenceOf(implement))).toEqual({ released: false });
    expect(fake.callsOf("releaseDirective")).toHaveLength(3);

    fake.queue("renewDirectives", {
      value: renewal({ renewed: [push], held: [implement, push] }),
    });
    await on.scheduler.fire("renewal");
    await on.scheduler.fire("renewal");
    const renewals = fake.callsOf("renewDirectives").map((call) => sent(call.request));
    expect(renewals).toEqual([["2/a2/1"], ["2/a2/1"]]);
    expect(on.console.leases.fence("1")).toBeUndefined();
  });

  it("re-acknowledging a held job keeps its deadline", async () => {
    const on = await session();
    const held = fence("1", "a1", 1n);
    await acknowledge(on, held, JobKind.IMPLEMENT);
    on.scheduler.time += 10_000;
    fake.queue("acknowledgeDirective", {
      value: heldDirective("1", "a1", 1n, JobKind.IMPLEMENT, on.scheduler.time),
    });
    const again = await on.call("directive_acknowledge", { job: "1" });
    expect(again.isError).toBe(false);
    const holdLimitArms = on.scheduler.events.filter(
      (event) => event.action === "arm" && event.slot === "hold-limit",
    );
    expect(holdLimitArms).toEqual([{ action: "arm", slot: "hold-limit", delayMs: 30_000 }]);
  });

  it("only the renewal and hold-limit timers are armed", async () => {
    const on = await session();
    fake.queue("listDirectives", { value: create(ListDirectivesResponseSchema) });
    await on.call("directive_list", { project: "mintswarm" });
    const first = fence("1", "a1", 1n);
    const second = fence("2", "a2", 1n);
    await acknowledge(on, first, JobKind.IMPLEMENT);
    await acknowledge(on, second, JobKind.REVIEW);
    fake.queue("releaseDirective", {
      value: create(ReleaseDirectiveResponseSchema, { directive: { job: { job: "2" } } }),
    });
    await on.call("directive_release", { job: "2", abandoned: {} });
    on.scheduler.time += 30_000;
    await on.scheduler.fire("hold-limit");
    await on.console.leases.releasing(fenceOf(first));
    const slots = new Set(on.scheduler.events.map((event) => event.slot));
    expect([...slots].sort()).toEqual(["hold-limit", "renewal"]);
  });

  it("systemScheduler caps a delay past what a Node timer takes", async () => {
    let fired = false;
    systemScheduler.arm("hold-limit", 3_000_000_000, () => {
      fired = true;
      return Promise.resolve();
    });
    await settle();
    await settle();
    systemScheduler.disarm("hold-limit");
    expect(fired).toBe(false);
  });

  it("src has no timer outside the scheduler", () => {
    const src = fileURLToPath(new URL("../src/", import.meta.url));
    const timers = [
      "setTimeout",
      "setInterval",
      "setImmediate",
      "timers/promises",
      "AbortSignal.timeout",
      "timeoutMs",
      "timeout:",
    ];
    for (const file of readdirSync(src).filter((name) => name.endsWith(".ts"))) {
      let text = readFileSync(join(src, file), "utf8");
      if (file === "leases.ts") {
        const start = text.indexOf("export const systemScheduler");
        const end = text.indexOf("})();", start);
        expect(start).toBeGreaterThanOrEqual(0);
        expect(text.slice(start, end)).toContain("setTimeout");
        text = text.slice(0, start) + text.slice(end);
      }
      if (file === "token-store.ts") {
        // The one timer left out: the kill of a keychain tool that runs past its limit, which
        // schedules no work of the console MCP's own.
        const start = text.indexOf("function run(");
        const end = text.indexOf("/** The executable", start);
        expect(start).toBeGreaterThanOrEqual(0);
        expect(text.slice(start, end)).toContain("setTimeout");
        text = text.slice(0, start) + text.slice(end);
        text = text.replaceAll("timeoutMs", "");
      }
      for (const timer of timers) {
        expect(`${file}: ${String(text.includes(timer))}`).toBe(`${file}: false`);
      }
    }
  });

  it("each directive answer is a fresh call", async () => {
    const on = await session();
    fake.reset();
    for (const job of ["7", "8"]) {
      fake.queue("listDirectives", {
        value: create(ListDirectivesResponseSchema, { directives: [{ job: { job } }] }),
      });
    }
    const first = await on.call("directive_list", { project: "mintswarm" });
    const second = await on.call("directive_list", { project: "mintswarm" });
    expect(fake.callsOf("listDirectives")).toHaveLength(2);
    expect(JSON.parse(first.text)).toEqual({ directives: [{ job: { job: "7" } }] });
    expect(JSON.parse(second.text)).toEqual({ directives: [{ job: { job: "8" } }] });

    const held = fence("42", "a1", 3n);
    const acknowledged = await acknowledge(on, held, JobKind.REVIEW);
    expect(fake.callsOf("acknowledgeDirective")).toHaveLength(1);
    expect(JSON.parse(acknowledged.text)).toMatchObject({ job: { job: "42" }, attempt: "a1" });
    fake.queue("releaseDirective", {
      value: create(ReleaseDirectiveResponseSchema, { directive: { job: { job: "42" }, rank: 3 } }),
    });
    const released = await on.call("directive_release", { job: "42", abandoned: {} });
    expect(fake.callsOf("releaseDirective")).toHaveLength(1);
    expect(JSON.parse(released.text)).toEqual({
      directive: { job: { job: "42" }, rank: 3 },
      granted: [],
    });
  });

  it("names itself console-mcp on every directive call", async () => {
    const on = await session();
    await acknowledge(on, fence("42", "a1", 3n), JobKind.REVIEW);
    expect(new Set(fake.calls.map((call) => call.client))).toEqual(new Set(["console-mcp"]));
  });
});
