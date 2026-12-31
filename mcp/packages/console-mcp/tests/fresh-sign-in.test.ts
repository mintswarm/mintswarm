import { create } from "@bufbuild/protobuf";
import { durationFromMs, timestampFromMs } from "@bufbuild/protobuf/wkt";
import { Code, ConnectError } from "@connectrpc/connect";
import {
  BeginFreshSignInResponseSchema,
  GetSessionResponseSchema,
  PollFreshSignInResponseSchema,
  type BeginFreshSignInRequest,
  type PollFreshSignInRequest,
} from "@gen/mintswarm/auth/v1/auth_pb";
import { afterAll, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { FakeObserve, type Answer } from "./fake-observe.js";
import { fileStore, startSession, temporaryRoot, type Session } from "./harness.js";

/** Every token and handle the fake hands out, which no result or stderr line may hold. */
const SECRETS = new Set<string>();

/** A fresh secret of `kind`. */
function secret(kind: string): string {
  const value = `${kind}_${crypto.randomUUID().replaceAll("-", "")}`;
  SECRETS.add(value);
  return value;
}

/** A `GetSession` answer of a closed window, with the provider `provider`. */
function sessionOf(provider: string): Answer {
  return {
    value: create(GetSessionResponseSchema, {
      session: { id: "session-1", provider, interactive: true, adminWindow: { open: false } },
    }),
  };
}

/** A device challenge with `handle`, expiring `expiresInMs` after `nowMs`. */
function challenge(handle: string, nowMs: number, expiresInMs = 900_000): Answer {
  return {
    value: create(BeginFreshSignInResponseSchema, {
      start: {
        case: "device",
        value: {
          userCode: "WDJB-MJHT",
          verificationUrl: "https://github.com/login/device",
          interval: durationFromMs(5000),
          expiresAt: timestampFromMs(nowMs + expiresInMs),
          handle: { value: handle },
        },
      },
    }),
  };
}

/** A pending poll. */
const PENDING: Answer = {
  value: create(PollFreshSignInResponseSchema, { result: { case: "pending", value: {} } }),
};

/** A poll answering the session with its window open until `closesAtMs`. */
function opened(closesAtMs: number): Answer {
  return {
    value: create(PollFreshSignInResponseSchema, {
      result: {
        case: "session",
        value: {
          id: "session-1",
          provider: "github",
          adminWindow: { open: true, closesAt: timestampFromMs(closesAtMs) },
        },
      },
    }),
  };
}

describe("the fresh_sign_in tool", { timeout: 30_000 }, () => {
  const fake = new FakeObserve();
  const sessions: Session[] = [];
  const results: string[] = [];
  const stderr: string[] = [];
  let spy: { mockRestore(): void } | undefined;

  /** A session signed in with a fresh stored token, whose calls' texts are kept for the leak check. */
  async function session(): Promise<Session> {
    const root = temporaryRoot();
    const token = secret("token");
    await fileStore(root).write(fake.url.origin, token);
    const started = await startSession({ fake, root });
    started.signIn.use(token);
    sessions.push(started);
    const call = started.call.bind(started);
    return {
      ...started,
      async call(name, args) {
        const result = await call(name, args);
        results.push(result.text);
        return result;
      },
    };
  }

  /** The handles of the recorded polls. */
  function polledHandles(): (string | undefined)[] {
    return fake
      .callsOf("pollFreshSignIn")
      .map((call) => (call.request as PollFreshSignInRequest).handle?.value);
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
    fake.answers.set("getSession", sessionOf("github"));
  });

  it("begins with the session's provider, then answers pending, then opened", async () => {
    const on = await session();
    const handle = secret("handle");
    fake.queue("beginFreshSignIn", challenge(handle, on.scheduler.time));
    const first = await on.call("fresh_sign_in");
    expect(first.isError).toBe(false);
    expect(JSON.parse(first.text)).toEqual({
      state: "started",
      user_code: "WDJB-MJHT",
      verification_url: "https://github.com/login/device",
      interval_seconds: 5,
      expires_at: new Date(on.scheduler.time + 900_000).toISOString(),
    });
    expect(fake.callsOf("getSession")).toHaveLength(1);
    const [begin] = fake.callsOf("beginFreshSignIn");
    expect((begin?.request as BeginFreshSignInRequest).provider).toBe("github");

    fake.queue("pollFreshSignIn", PENDING);
    const second = await on.call("fresh_sign_in");
    expect(JSON.parse(second.text)).toEqual({ ...JSON.parse(first.text), state: "pending" });

    const closesAt = on.scheduler.time + 600_000;
    fake.queue("pollFreshSignIn", opened(closesAt));
    const third = await on.call("fresh_sign_in");
    expect(third.isError).toBe(false);
    expect(JSON.parse(third.text)).toEqual({
      state: "opened",
      admin_window: { open: true, closes_at: new Date(closesAt).toISOString() },
    });
    expect(polledHandles()).toEqual([handle, handle]);

    fake.queue("beginFreshSignIn", challenge(secret("handle"), on.scheduler.time));
    expect(JSON.parse((await on.call("fresh_sign_in")).text)).toMatchObject({ state: "started" });
    expect(fake.callsOf("beginFreshSignIn")).toHaveLength(2);
  });

  it("refuses a redirect start and a challenge without a handle, and holds no flow", async () => {
    const on = await session();
    fake.queue("beginFreshSignIn", {
      value: create(BeginFreshSignInResponseSchema, {
        start: { case: "redirect", value: { url: "https://github.com/login/oauth/authorize" } },
      }),
    });
    expect(await on.call("fresh_sign_in")).toEqual({
      isError: true,
      text: "the console MCP signs in afresh only with the device flow",
    });
    fake.queue("beginFreshSignIn", challenge("", on.scheduler.time));
    expect(await on.call("fresh_sign_in")).toEqual({
      isError: true,
      text: "the plane began a fresh sign-in without a handle; call fresh_sign_in again",
    });
    fake.queue("beginFreshSignIn", challenge(secret("handle"), on.scheduler.time));
    expect(JSON.parse((await on.call("fresh_sign_in")).text)).toMatchObject({ state: "started" });
    expect(fake.callsOf("beginFreshSignIn")).toHaveLength(3);
    expect(fake.callsOf("pollFreshSignIn")).toHaveLength(0);
  });

  it.each([
    [Code.NotFound, "NOT_FOUND"],
    [Code.PermissionDenied, "PERMISSION_DENIED"],
    [Code.AlreadyExists, "ALREADY_EXISTS"],
    [Code.FailedPrecondition, "FAILED_PRECONDITION"],
  ])("a poll failing %s forgets the handle", async (code, name) => {
    const on = await session();
    fake.queue("beginFreshSignIn", challenge(secret("handle"), on.scheduler.time));
    await on.call("fresh_sign_in");
    fake.queue("pollFreshSignIn", { error: new ConnectError("no", code) });
    const failed = await on.call("fresh_sign_in");
    expect(failed.isError).toBe(true);
    expect(failed.text.startsWith(`${name}: `)).toBe(true);
    expect(failed.text.endsWith("; the next fresh_sign_in call starts a new fresh sign-in")).toBe(
      code === Code.NotFound,
    );
    fake.queue("beginFreshSignIn", challenge(secret("handle"), on.scheduler.time));
    expect(JSON.parse((await on.call("fresh_sign_in")).text)).toMatchObject({ state: "started" });
    expect(fake.callsOf("beginFreshSignIn")).toHaveLength(2);
    expect(fake.callsOf("pollFreshSignIn")).toHaveLength(1);
  });

  it("a poll failing UNAVAILABLE keeps the handle", async () => {
    const on = await session();
    const handle = secret("handle");
    fake.queue("beginFreshSignIn", challenge(handle, on.scheduler.time));
    await on.call("fresh_sign_in");
    fake.queue("pollFreshSignIn", { error: new ConnectError("down", Code.Unavailable) });
    const failed = await on.call("fresh_sign_in");
    expect(failed.isError).toBe(true);
    expect(failed.text).toMatch(/^UNAVAILABLE: /);
    fake.queue("pollFreshSignIn", PENDING);
    expect(JSON.parse((await on.call("fresh_sign_in")).text)).toMatchObject({ state: "pending" });
    expect(polledHandles()).toEqual([handle, handle]);
    expect(fake.callsOf("beginFreshSignIn")).toHaveLength(1);
  });

  it("begins again past expires_at", async () => {
    const on = await session();
    fake.queue("beginFreshSignIn", challenge(secret("handle"), on.scheduler.time, 60_000));
    await on.call("fresh_sign_in");
    on.scheduler.time += 60_000;
    fake.queue("beginFreshSignIn", challenge(secret("handle"), on.scheduler.time));
    expect(JSON.parse((await on.call("fresh_sign_in")).text)).toMatchObject({ state: "started" });
    expect(fake.callsOf("beginFreshSignIn")).toHaveLength(2);
    expect(fake.callsOf("pollFreshSignIn")).toHaveLength(0);
  });

  it("refuses an argument and makes no call", async () => {
    const on = await session();
    const before = fake.calls.length;
    const refused = await on.call("fresh_sign_in", { provider: "github" });
    expect(refused.isError).toBe(true);
    expect(refused.text.startsWith("invalid argument: ")).toBe(true);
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
