import { hostname } from "node:os";
import { create } from "@bufbuild/protobuf";
import { durationFromMs, timestampFromMs } from "@bufbuild/protobuf/wkt";
import { Code, ConnectError } from "@connectrpc/connect";
import {
  BeginLinkResponseSchema,
  ClientKind,
  LinkState,
  PollDeviceLinkResponseSchema,
  type BeginLinkRequest,
  type PollDeviceLinkRequest,
} from "@gen/mintswarm/auth/v1/auth_pb";
import { afterAll, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { FakeObserve, planeError, type Answer } from "./fake-observe.js";
import { fileStore, startSession, temporaryRoot, type Session } from "./harness.js";

/** The line an `UNAUTHENTICATED` result ends with. */
const HINT = "log in again with the login tool";

/** Every token and handle the fake hands out, which no result or stderr line may hold. */
const SECRETS = new Set<string>();

/** A fresh secret of `kind`. */
function secret(kind: string): string {
  const value = `${kind}_${crypto.randomUUID().replaceAll("-", "")}`;
  SECRETS.add(value);
  return value;
}

/** A device challenge with `handle`, expiring `expiresInMs` after `nowMs`, and `description`. */
function challenge(handle: string, nowMs: number, expiresInMs = 900_000, description = ""): Answer {
  return {
    value: create(BeginLinkResponseSchema, {
      start: {
        case: "device",
        value: {
          userCode: "WDJB-MJHT",
          verificationUrl: "https://github.com/login/device",
          interval: durationFromMs(5000),
          expiresAt: timestampFromMs(nowMs + expiresInMs),
          handle: { value: handle },
          description,
        },
      },
    }),
  };
}

/** A pending poll. */
const PENDING: Answer = {
  value: create(PollDeviceLinkResponseSchema, { result: { case: "pending", value: {} } }),
};

/** A poll answering the new link of octocat. */
const LINKED: Answer = {
  value: create(PollDeviceLinkResponseSchema, {
    result: {
      case: "link",
      value: { state: LinkState.ACTIVE, login: "octocat", githubUserId: 583231n },
    },
  }),
};

describe("the link tool", { timeout: 30_000 }, () => {
  const fake = new FakeObserve();
  const sessions: Session[] = [];
  const results: string[] = [];
  const stderr: string[] = [];
  let spy: { mockRestore(): void } | undefined;

  /** A session signed in with a fresh stored token, whose calls' texts are kept for the leak check. */
  async function session(): Promise<{ on: Session; token: string }> {
    const root = temporaryRoot();
    const token = secret("token");
    await fileStore(root).write(fake.url.origin, token);
    const started = await startSession({ fake, root });
    started.signIn.use(token);
    sessions.push(started);
    const call = started.call.bind(started);
    return {
      on: {
        ...started,
        async call(name, args) {
          const result = await call(name, args);
          results.push(result.text);
          return result;
        },
      },
      token,
    };
  }

  /** The handles of the recorded polls. */
  function polledHandles(): (string | undefined)[] {
    return fake
      .callsOf("pollDeviceLink")
      .map((call) => (call.request as PollDeviceLinkRequest).handle?.value);
  }

  beforeAll(async () => {
    await fake.start();
    const write = process.stderr.write.bind(process.stderr);
    spy = vi.spyOn(process.stderr, "write").mockImplementation((chunk, ...rest) => {
      stderr.push(String(chunk));
      return write(chunk, ...(rest as []));
    });
  });

  afterAll(async () => {
    spy?.mockRestore();
    for (const started of sessions) {
      await started.close();
    }
    await fake.close();
  });

  beforeEach(() => {
    fake.reset();
  });

  it("answers the challenge, then pending, then linked, with the session's token", async () => {
    const { on, token } = await session();
    const handle = secret("handle");
    const writes = on.store.writes;
    fake.queue("beginLink", challenge(handle, on.scheduler.time));
    const first = await on.call("link");
    expect(first.isError).toBe(false);
    expect(JSON.parse(first.text)).toEqual({
      state: "started",
      user_code: "WDJB-MJHT",
      verification_url: "https://github.com/login/device",
      interval_seconds: 5,
      expires_at: new Date(on.scheduler.time + 900_000).toISOString(),
    });
    const [begin] = fake.callsOf("beginLink");
    const request = begin?.request as BeginLinkRequest;
    expect(request.clientKind).toBe(ClientKind.CONSOLE_MCP);
    expect(request.host).toBe(hostname());
    expect(begin?.authorization).toBe(`Bearer ${token}`);

    fake.queue("pollDeviceLink", PENDING);
    const second = await on.call("link");
    expect(JSON.parse(second.text)).toEqual({ ...JSON.parse(first.text), state: "pending" });

    fake.queue("pollDeviceLink", LINKED);
    const third = await on.call("link");
    expect(third.isError).toBe(false);
    expect(JSON.parse(third.text)).toEqual({
      state: "linked",
      link: { state: "LINK_STATE_ACTIVE", login: "octocat", github_user_id: "583231" },
    });
    expect(polledHandles()).toEqual([handle, handle]);
    expect(fake.callsOf("pollDeviceLink").map((call) => call.authorization)).toEqual([
      `Bearer ${token}`,
      `Bearer ${token}`,
    ]);
    expect(on.store.writes).toBe(writes);
    expect(on.signIn.token()).toBe(token);

    fake.queue("beginLink", challenge(secret("handle"), on.scheduler.time));
    expect(JSON.parse((await on.call("link")).text)).toMatchObject({ state: "started" });
    expect(fake.callsOf("beginLink")).toHaveLength(2);
    expect(fake.callsOf("pollDeviceLink")).toHaveLength(2);
  });

  it.each([
    [Code.NotFound, "NOT_FOUND"],
    [Code.PermissionDenied, "PERMISSION_DENIED"],
    [Code.AlreadyExists, "ALREADY_EXISTS"],
    [Code.FailedPrecondition, "FAILED_PRECONDITION"],
  ])("a poll failing %s forgets the handle", async (code, name) => {
    const { on } = await session();
    fake.queue("beginLink", challenge(secret("handle"), on.scheduler.time));
    await on.call("link");
    fake.queue("pollDeviceLink", { error: new ConnectError("no", code) });
    const failed = await on.call("link");
    expect(failed.isError).toBe(true);
    expect(failed.text.startsWith(`${name}: `)).toBe(true);
    expect(failed.text.includes("the next link call starts a new link")).toBe(
      code === Code.NotFound,
    );
    fake.queue("beginLink", challenge(secret("handle"), on.scheduler.time));
    expect(JSON.parse((await on.call("link")).text)).toMatchObject({ state: "started" });
    expect(fake.callsOf("beginLink")).toHaveLength(2);
    expect(fake.callsOf("pollDeviceLink")).toHaveLength(1);
  });

  it("a poll failing UNAVAILABLE keeps the handle", async () => {
    const { on } = await session();
    const handle = secret("handle");
    fake.queue("beginLink", challenge(handle, on.scheduler.time));
    await on.call("link");
    fake.queue("pollDeviceLink", { error: new ConnectError("down", Code.Unavailable) });
    const failed = await on.call("link");
    expect(failed.isError).toBe(true);
    expect(failed.text).toMatch(/^UNAVAILABLE: /);
    fake.queue("pollDeviceLink", PENDING);
    expect(JSON.parse((await on.call("link")).text)).toMatchObject({ state: "pending" });
    expect(polledHandles()).toEqual([handle, handle]);
    expect(fake.callsOf("beginLink")).toHaveLength(1);
  });

  it("begins again past expires_at", async () => {
    const { on } = await session();
    fake.queue("beginLink", challenge(secret("handle"), on.scheduler.time, 60_000));
    await on.call("link");
    on.scheduler.time += 60_000;
    fake.queue("beginLink", challenge(secret("handle"), on.scheduler.time));
    expect(JSON.parse((await on.call("link")).text)).toMatchObject({ state: "started" });
    expect(fake.callsOf("beginLink")).toHaveLength(2);
    expect(fake.callsOf("pollDeviceLink")).toHaveLength(0);
  });

  it("a begin refused UNAUTHENTICATED tells the user to log in", async () => {
    const { on } = await session();
    fake.queue("beginLink", {
      error: planeError(Code.Unauthenticated, "SESSION_EXPIRED", "the session has expired"),
    });
    const refused = await on.call("link");
    expect(refused).toEqual({
      isError: true,
      text: `UNAUTHENTICATED: SESSION_EXPIRED: the session has expired; ${HINT}`,
    });
  });

  it("relays a description when the plane sends one", async () => {
    const { on } = await session();
    const description = "mintswarm link from the console MCP on host test-host";
    fake.queue("beginLink", challenge(secret("handle"), on.scheduler.time, 900_000, description));
    expect(JSON.parse((await on.call("link")).text)).toMatchObject({
      state: "started",
      description,
    });
  });

  it("refuses a redirect start and a challenge without a handle, and holds no flow", async () => {
    const { on } = await session();
    fake.queue("beginLink", {
      value: create(BeginLinkResponseSchema, {
        start: { case: "redirect", value: { url: "https://github.com/login/oauth/authorize" } },
      }),
    });
    expect(await on.call("link")).toEqual({
      isError: true,
      text: "the console MCP links only with the device flow",
    });
    fake.queue("beginLink", challenge("", on.scheduler.time));
    expect(await on.call("link")).toEqual({
      isError: true,
      text: "the plane began a link without a handle; call link again",
    });
    fake.queue("beginLink", challenge(secret("handle"), on.scheduler.time));
    expect(JSON.parse((await on.call("link")).text)).toMatchObject({ state: "started" });
    expect(fake.callsOf("beginLink")).toHaveLength(3);
    expect(fake.callsOf("pollDeviceLink")).toHaveLength(0);
  });

  it("refuses an argument and makes no call", async () => {
    const { on } = await session();
    const before = fake.calls.length;
    expect(await on.call("link", { provider: "github" })).toEqual({
      isError: true,
      text: "invalid argument: unknown argument provider",
    });
    expect(fake.calls.slice(before).filter((call) => call.method !== "renewDirectives")).toEqual(
      [],
    );
  });

  it("no tool result or stderr line holds a token or a handle", () => {
    expect(SECRETS.size).toBeGreaterThan(10);
    for (const text of [...results, ...stderr]) {
      for (const value of SECRETS) {
        expect(text).not.toContain(value);
      }
    }
  });
});
