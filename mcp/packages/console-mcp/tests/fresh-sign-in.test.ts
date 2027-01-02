import { create } from "@bufbuild/protobuf";
import { durationFromMs, timestampFromMs } from "@bufbuild/protobuf/wkt";
import { Code, ConnectError } from "@connectrpc/connect";
import {
  BeginFreshSignInResponseSchema,
  CompleteFreshSignInResponseSchema,
  GetSessionResponseSchema,
  PollFreshSignInResponseSchema,
  type BeginFreshSignInRequest,
  type CompleteFreshSignInRequest,
  type PollFreshSignInRequest,
} from "@gen/mintswarm/auth/v1/auth_pb";
import { afterAll, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { FakeObserve, planeError, type Answer } from "./fake-observe.js";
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

/** A flow `state` the fake issuer hands out. */
function flowState(): string {
  return `state_${crypto.randomUUID().replaceAll("-", "")}`;
}

/** A redirect start to an authorise URL carrying `state` and the listener's `uri`. */
function redirect(state: string, uri: string): Answer {
  const url = new URL("https://id.example.test/authorize");
  url.searchParams.set("client_id", "mintswarm");
  url.searchParams.set("state", state);
  url.searchParams.set("redirect_uri", uri);
  url.searchParams.set("prompt", "login");
  url.searchParams.set("max_age", "0");
  return {
    value: create(BeginFreshSignInResponseSchema, {
      start: { case: "redirect", value: { url: url.toString() } },
    }),
  };
}

/** A `CompleteFreshSignIn` answering the session with its window open until `closesAtMs`. */
function completed(closesAtMs: number): Answer {
  return {
    value: create(CompleteFreshSignInResponseSchema, {
      session: {
        id: "session-1",
        provider: "sso",
        adminWindow: { open: true, closesAt: timestampFromMs(closesAtMs) },
      },
    }),
  };
}

/** The status `uri` with `query` answers a browser with, or "refused" when nothing listens. */
async function browse(uri: string, query: Record<string, string>): Promise<number | "refused"> {
  const url = new URL(uri);
  for (const [key, value] of Object.entries(query)) {
    url.searchParams.set(key, value);
  }
  try {
    const response = await fetch(url, { redirect: "manual" });
    await response.text();
    return response.status;
  } catch {
    return "refused";
  }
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

  /** The loopback URI the latest `beginFreshSignIn` carried. */
  function lastUri(): string {
    const begin = fake.callsOf("beginFreshSignIn").at(-1)?.request as
      BeginFreshSignInRequest | undefined;
    return begin?.loopbackRedirectUri ?? "";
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

  it("sends a 127.0.0.1 listener with BeginFreshSignIn, and a device answer closes it", async () => {
    const on = await session();
    fake.queue("beginFreshSignIn", challenge(secret("handle"), on.scheduler.time));
    expect(JSON.parse((await on.call("fresh_sign_in")).text)).toMatchObject({ state: "started" });
    const uri = new URL(lastUri());
    expect(uri.protocol).toBe("http:");
    expect(uri.hostname).toBe("127.0.0.1");
    expect(Number(uri.port)).toBeGreaterThan(0);
    expect(uri.pathname).toBe("/callback");
    expect(await browse(lastUri(), {})).toBe("refused");
  });

  it("begins with the provider named, polls on a call naming none, and begins again on another", async () => {
    const on = await session();
    fake.answers.set("getSession", sessionOf("sso"));
    fake.queue("beginFreshSignIn", challenge(secret("handle"), on.scheduler.time));
    await on.call("fresh_sign_in", { provider: "github" });
    fake.queue("pollFreshSignIn", PENDING);
    expect(JSON.parse((await on.call("fresh_sign_in", { provider: "github" })).text)).toMatchObject(
      { state: "pending" },
    );
    fake.queue("pollFreshSignIn", PENDING);
    expect(JSON.parse((await on.call("fresh_sign_in")).text)).toMatchObject({ state: "pending" });
    fake.queue("beginFreshSignIn", challenge(secret("handle"), on.scheduler.time));
    await on.call("fresh_sign_in", { provider: "sso" });
    expect(
      fake
        .callsOf("beginFreshSignIn")
        .map((call) => (call.request as BeginFreshSignInRequest).provider),
    ).toEqual(["github", "sso"]);
    expect(fake.callsOf("pollFreshSignIn")).toHaveLength(2);
  });

  it("refuses another start and a challenge without a handle, and holds no flow", async () => {
    const on = await session();
    fake.queue("beginFreshSignIn", { value: create(BeginFreshSignInResponseSchema) });
    expect(await on.call("fresh_sign_in")).toEqual({
      isError: true,
      text: "the console MCP signs in afresh only with the device flow or a browser redirect",
    });
    expect(await browse(lastUri(), {})).toBe("refused");
    fake.queue("beginFreshSignIn", challenge("", on.scheduler.time));
    expect(await on.call("fresh_sign_in")).toEqual({
      isError: true,
      text: "the plane began a fresh sign-in without a handle; call fresh_sign_in again",
    });
    fake.queue("beginFreshSignIn", {
      value: create(BeginFreshSignInResponseSchema, {
        start: { case: "redirect", value: { url: "https://id.example.test/authorize" } },
      }),
    });
    expect(await on.call("fresh_sign_in")).toEqual({
      isError: true,
      text: "the plane's authorise URL carries no state; call fresh_sign_in again",
    });
    expect(await browse(lastUri(), {})).toBe("refused");
    fake.queue("beginFreshSignIn", {
      error: planeError(Code.InvalidArgument, "LOOPBACK_INVALID", "no listener"),
    });
    expect((await on.call("fresh_sign_in")).text).toMatch(/^INVALID_ARGUMENT: /);
    expect(await browse(lastUri(), {})).toBe("refused");
    fake.queue("beginFreshSignIn", challenge(secret("handle"), on.scheduler.time));
    expect(JSON.parse((await on.call("fresh_sign_in")).text)).toMatchObject({ state: "started" });
    expect(fake.callsOf("beginFreshSignIn")).toHaveLength(5);
    expect(fake.callsOf("pollFreshSignIn")).toHaveLength(0);
  });

  describe("the browser redirect", () => {
    /** Begins a redirect fresh sign-in with `state`: its listener's URI and the answer. */
    async function beginRedirect(
      on: Session,
      state: string,
      args?: Record<string, unknown>,
    ): Promise<{ uri: string; started: { isError: boolean; text: string } }> {
      let uri = "";
      const before = fake.callsOf("beginFreshSignIn").length;
      fake.queue(
        "beginFreshSignIn",
        (async () => {
          await vi.waitFor(() => {
            expect(fake.callsOf("beginFreshSignIn").length).toBeGreaterThan(before);
          });
          uri = lastUri();
          return redirect(state, uri);
        })(),
      );
      const started = await on.call("fresh_sign_in", args);
      return { uri, started };
    }

    beforeEach(() => {
      fake.answers.set("getSession", sessionOf("sso"));
    });

    it("opens the window through the listener and CompleteFreshSignIn", async () => {
      const on = await session();
      const state = flowState();
      const code = secret("code");
      const { uri, started } = await beginRedirect(on, state);
      expect(JSON.parse(started.text)).toEqual({
        state: "started",
        authorise_url: expect.stringContaining("https://id.example.test/authorize?") as string,
        expires_at: new Date(on.scheduler.time + 600_000).toISOString(),
      });
      const [begin] = fake.callsOf("beginFreshSignIn");
      expect((begin?.request as BeginFreshSignInRequest).provider).toBe("sso");
      expect(await browse(uri.replace("/callback", "/other"), { code, state })).toBe(404);
      expect(await browse(uri, { code, state: "another" })).toBe(400);
      expect(JSON.parse((await on.call("fresh_sign_in")).text)).toMatchObject({
        state: "pending",
      });
      expect(fake.callsOf("completeFreshSignIn")).toHaveLength(0);

      const closesAt = on.scheduler.time + 600_000;
      fake.queue("completeFreshSignIn", completed(closesAt));
      expect(await browse(uri, { code, state })).toBe(200);
      await vi.waitFor(() => {
        expect(fake.callsOf("completeFreshSignIn")).toHaveLength(1);
      });
      const complete = fake.callsOf("completeFreshSignIn")[0]
        ?.request as CompleteFreshSignInRequest;
      expect(complete.provider).toBe("sso");
      expect(complete.redirect?.code?.value).toBe(code);
      expect(complete.redirect?.state).toBe(state);
      await vi.waitFor(async () => {
        expect(JSON.parse((await on.call("fresh_sign_in")).text)).toEqual({
          state: "opened",
          admin_window: { open: true, closes_at: new Date(closesAt).toISOString() },
        });
      });
      expect(await browse(uri, { code, state })).toBe("refused");
      expect(fake.callsOf("pollFreshSignIn")).toHaveLength(0);
    });

    it("answers a refused CompleteFreshSignIn and forgets the flow", async () => {
      const on = await session();
      const state = flowState();
      const { uri } = await beginRedirect(on, state);
      fake.queue("completeFreshSignIn", {
        error: planeError(Code.PermissionDenied, "NOT_REAUTHENTICATED", "sign in again"),
      });
      expect(await browse(uri, { code: secret("code"), state })).toBe(200);
      await vi.waitFor(() => {
        expect(fake.callsOf("completeFreshSignIn")).toHaveLength(1);
      });
      await vi.waitFor(async () => {
        expect((await on.call("fresh_sign_in")).text).toMatch(/^PERMISSION_DENIED: /);
      });
      fake.queue("beginFreshSignIn", challenge(secret("handle"), on.scheduler.time));
      expect(JSON.parse((await on.call("fresh_sign_in")).text)).toMatchObject({
        state: "started",
        user_code: "WDJB-MJHT",
      });
    });

    it("a callback error ends the held flow", async () => {
      const on = await session();
      const state = flowState();
      const { uri } = await beginRedirect(on, state);
      expect(await browse(uri, { error: "access_denied", state })).toBe(200);
      const ended = await on.call("fresh_sign_in");
      expect(ended.isError).toBe(true);
      expect(ended.text).toContain("did not authorise the fresh sign-in");
      expect(fake.callsOf("completeFreshSignIn")).toHaveLength(0);
      expect(await browse(uri, { error: "access_denied", state })).toBe("refused");
    });

    it("the listener closes after its lifetime, and on a call naming another provider", async () => {
      const on = await session();
      const state = flowState();
      const { uri } = await beginRedirect(on, state);
      expect(on.scheduler.delay("fresh-sign-in-redirect")).toBe(600_000);
      await on.scheduler.fire("fresh-sign-in-redirect");
      expect(await browse(uri, { code: "c", state })).toBe("refused");

      const next = flowState();
      const { uri: replaced } = await beginRedirect(on, next);
      fake.queue("beginFreshSignIn", challenge(secret("handle"), on.scheduler.time));
      expect(
        JSON.parse((await on.call("fresh_sign_in", { provider: "github" })).text),
      ).toMatchObject({ state: "started", user_code: "WDJB-MJHT" });
      expect(await browse(replaced, { code: "c", state: next })).toBe("refused");
      expect(fake.callsOf("completeFreshSignIn")).toHaveLength(0);
    });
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

  it.each([[{ purpose: "accept_owners" }], [{ provider: 7 }], [{ provider: "" }]])(
    "refuses %j and makes no call",
    async (args) => {
      const on = await session();
      const before = fake.calls.length;
      const refused = await on.call("fresh_sign_in", args);
      expect(refused.isError).toBe(true);
      expect(refused.text.startsWith("invalid argument: ")).toBe(true);
      expect(fake.calls.slice(before).filter((call) => call.method !== "renewDirectives")).toEqual(
        [],
      );
    },
  );

  it("no tool result or stderr line holds a token or a handle", () => {
    expect(SECRETS.size).toBeGreaterThan(10);
    for (const text of [...results, ...stderr]) {
      for (const value of SECRETS) {
        expect(text).not.toContain(value);
      }
    }
  });
});
