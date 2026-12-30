import { create } from "@bufbuild/protobuf";
import { durationFromMs, timestampFromMs } from "@bufbuild/protobuf/wkt";
import { Code, ConnectError } from "@connectrpc/connect";
import {
  BeginLoginResponseSchema,
  ClientKind,
  CompleteLoginResponseSchema,
  ListProvidersResponseSchema,
  PollDeviceLoginResponseSchema,
  type BeginLoginRequest,
  type CompleteLoginRequest,
  type PollDeviceLoginRequest,
} from "@gen/mintswarm/auth/v1/auth_pb";
import { afterAll, beforeAll, beforeEach, describe, expect, it, vi } from "vitest";
import { FakeObserve, planeError, type Answer } from "./fake-observe.js";
import { join } from "node:path";
import { createTokenStore } from "../src/token-store.js";
import {
  FakeKeychain,
  fileStore,
  startSession,
  temporaryRoot,
  warnLine,
  type Session,
} from "./harness.js";

/** The line an `UNAUTHENTICATED` result ends with. */
const HINT = "log in again with the login tool";

/** The description the fake plane writes. */
const DESCRIPTION =
  "mintswarm login from the console MCP on host test-host, started 2026-12-15T10:00:00.000Z";

/** Every token and handle the fake hands out, which no result or stderr line may hold. */
const SECRETS = new Set<string>();

/** A fresh secret of `kind`, base64url so the store would take it to a keychain. */
function secret(kind: string): string {
  const value = `${kind}_${crypto.randomUUID().replaceAll("-", "")}`;
  SECRETS.add(value);
  return value;
}

/** A fresh flow `state`, which the authorise URL the tool answers carries. */
function flowState(): string {
  return `state_${crypto.randomUUID().replaceAll("-", "")}`;
}

/** The plane's providers. */
function providers(...ids: string[]): Answer {
  return {
    value: create(ListProvidersResponseSchema, {
      providers: ids.map((id) => ({ id, displayName: id })),
    }),
  };
}

/** A device challenge with `handle`, expiring `expiresInMs` after `nowMs`. */
function challenge(handle: string, nowMs: number, expiresInMs = 900_000): Answer {
  return {
    value: create(BeginLoginResponseSchema, {
      start: {
        case: "device",
        value: {
          userCode: "WDJB-MJHT",
          verificationUrl: "https://github.com/login/device",
          interval: durationFromMs(5000),
          expiresAt: timestampFromMs(nowMs + expiresInMs),
          handle: { value: handle },
          description: DESCRIPTION,
        },
      },
    }),
  };
}

/** A pending poll. */
const PENDING: Answer = {
  value: create(PollDeviceLoginResponseSchema, { result: { case: "pending", value: {} } }),
};

/** A granted poll with `token`. */
function grant(token: string): Answer {
  return {
    value: create(PollDeviceLoginResponseSchema, {
      result: {
        case: "session",
        value: {
          sessionId: "s-1",
          token: { value: token },
          expiresAt: timestampFromMs(Date.parse("2026-12-16T10:00:00Z")),
        },
      },
    }),
  };
}

/** A redirect start to an authorise URL carrying `state` and the listener's `uri`. */
function redirect(state: string, uri: string): Answer {
  const url = new URL("https://id.example.test/authorize");
  url.searchParams.set("client_id", "mintswarm");
  url.searchParams.set("state", state);
  url.searchParams.set("redirect_uri", uri);
  return {
    value: create(BeginLoginResponseSchema, {
      start: { case: "redirect", value: { url: url.toString() } },
    }),
  };
}

/** A granted `CompleteLogin` with `token`. */
function completed(token: string): Answer {
  return {
    value: create(CompleteLoginResponseSchema, {
      session: {
        sessionId: "s-2",
        token: { value: token },
        expiresAt: timestampFromMs(Date.parse("2026-12-16T10:00:00Z")),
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

/** The refusal of an expired session. */
function expired(): Answer {
  return {
    error: planeError(Code.Unauthenticated, "SESSION_EXPIRED", "the session has expired"),
  };
}

/** An answer the test settles later, and the way to settle it. */
function held(): { answer: Promise<Answer>; give: (answer: Answer) => void } {
  let give: (answer: Answer) => void = () => undefined;
  const answer = new Promise<Answer>((resolve) => {
    give = resolve;
  });
  return { answer, give };
}

describe("the login tool", { timeout: 30_000 }, () => {
  const fake = new FakeObserve();
  const sessions: Session[] = [];
  const results: string[] = [];
  const stderr: string[] = [];
  let spy: { mockRestore(): void } | undefined;

  /** A session on `root`, or a fresh root, whose calls' texts are kept for the leak check. */
  async function session(
    root: string = temporaryRoot(),
    store?: Parameters<typeof startSession>[0]["store"],
  ): Promise<Session> {
    const started = await startSession(
      store === undefined ? { fake, root } : { fake, root, store },
    );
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

  /** The `authorization` of the last call of `listWatchEvents`. */
  function lastAuthorization(): string | null | undefined {
    return fake.callsOf("listWatchEvents").at(-1)?.authorization;
  }

  /** Signs `on` in with `token` through a begin and a granted poll. */
  async function login(on: Session, token: string): Promise<{ isError: boolean; text: string }> {
    fake.queue("listProviders", providers("github"));
    fake.queue("beginLogin", challenge(secret("handle"), on.scheduler.time));
    const started = await on.call("login");
    expect(started.isError).toBe(false);
    fake.queue("pollDeviceLogin", grant(token));
    return on.call("login");
  }

  /** Waits until the fake has received `count` calls of `listWatchEvents`. */
  async function received(count: number): Promise<void> {
    await vi.waitFor(() => {
      expect(fake.callsOf("listWatchEvents")).toHaveLength(count);
    });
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

  it("answers the challenge, then pending, then signed_in, and calls carry the token", async () => {
    const on = await session();
    const handle = secret("handle");
    const token = secret("token");
    fake.queue("listProviders", providers("github"));
    fake.queue("beginLogin", challenge(handle, on.scheduler.time));
    const first = await on.call("login");
    expect(first.isError).toBe(false);
    expect(JSON.parse(first.text)).toEqual({
      state: "started",
      user_code: "WDJB-MJHT",
      verification_url: "https://github.com/login/device",
      description: DESCRIPTION,
      interval_seconds: 5,
      expires_at: new Date(on.scheduler.time + 900_000).toISOString(),
    });
    const begin = fake.callsOf("beginLogin")[0]?.request as BeginLoginRequest;
    expect(begin.provider).toBe("github");
    expect(begin.clientKind).toBe(ClientKind.CONSOLE_MCP);
    expect(begin.host).not.toBe("");

    fake.queue("pollDeviceLogin", PENDING);
    const second = await on.call("login");
    expect(JSON.parse(second.text)).toMatchObject({ state: "pending", user_code: "WDJB-MJHT" });

    fake.queue("pollDeviceLogin", grant(token));
    const third = await on.call("login");
    expect(JSON.parse(third.text)).toEqual({
      state: "signed_in",
      session_id: "s-1",
      expires_at: "2026-12-16T10:00:00.000Z",
      kept: true,
    });
    const polls = fake.callsOf("pollDeviceLogin");
    expect(polls.map((call) => (call.request as PollDeviceLoginRequest).handle?.value)).toEqual([
      handle,
      handle,
    ]);
    expect(await on.store.inner.read(fake.url.origin)).toBe(token);

    await on.call("tail_events", {});
    expect(lastAuthorization()).toBe(`Bearer ${token}`);
  });

  it("picks the only provider, and refuses to choose between two or a credentials start", async () => {
    const on = await session();
    fake.queue("listProviders", providers("github", "oidc"));
    const two = await on.call("login");
    expect(two.isError).toBe(true);
    expect(two.text).toContain("github, oidc");
    expect(fake.callsOf("beginLogin")).toHaveLength(0);

    fake.queue("beginLogin", {
      value: create(BeginLoginResponseSchema, { start: { case: "credentials", value: {} } }),
    });
    const credentials = await on.call("login", { provider: "token" });
    expect(credentials).toEqual({
      isError: true,
      text: "the console MCP signs in only with the device flow or a browser redirect",
    });
    expect(fake.callsOf("listProviders")).toHaveLength(1);
  });

  it.each([
    [Code.NotFound, "NOT_FOUND"],
    [Code.PermissionDenied, "PERMISSION_DENIED"],
    [Code.FailedPrecondition, "FAILED_PRECONDITION"],
  ])("a poll failing %s forgets the handle", async (code, name) => {
    const on = await session();
    fake.queue("listProviders", providers("github"));
    fake.queue("beginLogin", challenge(secret("handle"), on.scheduler.time));
    await on.call("login");
    fake.queue("pollDeviceLogin", { error: new ConnectError("no", code) });
    const failed = await on.call("login");
    expect(failed.isError).toBe(true);
    expect(failed.text.startsWith(`${name}: `)).toBe(true);
    if (code === Code.NotFound) {
      expect(failed.text).toContain("the next login call starts a new login");
    }
    fake.queue("listProviders", providers("github"));
    fake.queue("beginLogin", challenge(secret("handle"), on.scheduler.time));
    await on.call("login");
    expect(fake.callsOf("beginLogin")).toHaveLength(2);
    expect(fake.callsOf("pollDeviceLogin")).toHaveLength(1);
  });

  it("a poll failing UNAVAILABLE keeps the handle", async () => {
    const on = await session();
    const handle = secret("handle");
    fake.queue("listProviders", providers("github"));
    fake.queue("beginLogin", challenge(handle, on.scheduler.time));
    await on.call("login");
    fake.queue("pollDeviceLogin", { error: new ConnectError("down", Code.Unavailable) });
    expect((await on.call("login")).isError).toBe(true);
    fake.queue("pollDeviceLogin", PENDING);
    expect(JSON.parse((await on.call("login")).text)).toMatchObject({ state: "pending" });
    expect(
      fake
        .callsOf("pollDeviceLogin")
        .map((call) => (call.request as PollDeviceLoginRequest).handle?.value),
    ).toEqual([handle, handle]);
    expect(fake.callsOf("beginLogin")).toHaveLength(1);
  });

  it("begins again past expires_at, and when another provider is named", async () => {
    const on = await session();
    fake.queue("listProviders", providers("github"));
    fake.queue("beginLogin", challenge(secret("handle"), on.scheduler.time, 60_000));
    await on.call("login");
    on.scheduler.time += 60_000;
    fake.queue("listProviders", providers("github"));
    fake.queue("beginLogin", challenge(secret("handle"), on.scheduler.time));
    expect(JSON.parse((await on.call("login")).text)).toMatchObject({ state: "started" });
    fake.queue("beginLogin", challenge(secret("handle"), on.scheduler.time));
    expect(JSON.parse((await on.call("login", { provider: "oidc" })).text)).toMatchObject({
      state: "started",
    });
    expect(
      fake.callsOf("beginLogin").map((call) => (call.request as BeginLoginRequest).provider),
    ).toEqual(["github", "github", "oidc"]);
    expect(fake.callsOf("pollDeviceLogin")).toHaveLength(0);
  });

  it("signing in again keeps the current token until the new grant replaces it", async () => {
    const on = await session();
    const first = secret("token");
    const second = secret("token");
    await login(on, first);
    fake.queue("listProviders", providers("github"));
    fake.queue("beginLogin", challenge(secret("handle"), on.scheduler.time));
    expect(JSON.parse((await on.call("login")).text)).toMatchObject({ state: "started" });
    fake.queue("pollDeviceLogin", PENDING);
    await on.call("login");
    const before = fake.calls.filter((call) => call.method !== "renewDirectives");
    expect(before.slice(-3).map((call) => call.authorization)).toEqual(
      Array(3).fill(`Bearer ${first}`),
    );
    fake.queue("pollDeviceLogin", grant(second));
    await on.call("login");
    expect(on.signIn.token()).toBe(second);
    expect(await on.store.inner.read(fake.url.origin)).toBe(second);
  });

  it("a grant the store cannot keep answers kept false and lasts for the process", async () => {
    const on = await session();
    const token = secret("token");
    on.store.failWrites = true;
    const lines = stderr.length;
    const granted = await login(on, token);
    expect(JSON.parse(granted.text)).toMatchObject({ state: "signed_in", kept: false });
    const written = stderr.slice(lines);
    expect(written).toHaveLength(1);
    expect(written[0]).toContain("only while this process runs");
    expect(written[0]).not.toContain(token);
    await on.call("tail_events", {});
    expect(lastAuthorization()).toBe(`Bearer ${token}`);
  });

  it("an expired session tells the user to log in again and drops the token", async () => {
    const on = await session();
    const token = secret("token");
    await login(on, token);
    fake.queue("listWatchEvents", expired());
    const result = await on.call("tail_events", {});
    expect(result.isError).toBe(true);
    expect(result.text.endsWith(`; ${HINT}`)).toBe(true);
    expect(on.signIn.token()).toBeUndefined();
    expect(await on.store.inner.read(fake.url.origin)).toBeUndefined();
    await on.call("tail_events", {});
    expect(lastAuthorization()).toBeNull();
  });

  it("a late refusal of an old token keeps the newer grant, in memory and in the store", async () => {
    const on = await session();
    const old = secret("token");
    const newer = secret("token");
    await login(on, old);
    const late = held();
    fake.queue("listWatchEvents", late.answer);
    const call = on.call("tail_events", {});
    await received(1);
    await login(on, newer);
    const writes = on.store.writes;
    late.give(expired());
    expect((await call).text).toContain(HINT);
    expect(on.signIn.token()).toBe(newer);
    expect(await on.store.inner.read(fake.url.origin)).toBe(newer);
    expect(on.store.writes).toBe(writes);
  });

  it("a refused token picks up another process's stored token, with no write", async () => {
    const root = temporaryRoot();
    const on = await session(root);
    const mine = secret("token");
    const theirs = secret("token");
    on.signIn.use(mine);
    await fileStore(root).write(fake.url.origin, theirs);
    fake.queue("listWatchEvents", expired());
    const writes = on.store.writes;
    await on.call("tail_events", {});
    expect(await on.store.inner.read(fake.url.origin)).toBe(theirs);
    await on.call("tail_events", {});
    expect(lastAuthorization()).toBe(`Bearer ${theirs}`);
    expect(on.store.writes).toBe(writes);
  });

  it("a late refusal never swaps a still-valid token for a stored one", async () => {
    const root = temporaryRoot();
    const on = await session(root);
    const mine = secret("token");
    const theirs = secret("token");
    const granted = secret("token");
    on.signIn.use(mine);
    await fileStore(root).write(fake.url.origin, theirs);
    const late = held();
    fake.queue("listWatchEvents", late.answer);
    const call = on.call("tail_events", {});
    await received(1);
    on.store.failWrites = true;
    await login(on, granted);
    const writes = on.store.writes;
    late.give(expired());
    await call;
    expect(on.signIn.token()).toBe(granted);
    expect(await on.store.inner.read(fake.url.origin)).toBe(theirs);
    expect(on.store.writes).toBe(writes);
  });

  it("a grant during the re-read wins over the stored token", async () => {
    const root = temporaryRoot();
    const on = await session(root);
    const mine = secret("token");
    const theirs = secret("token");
    const granted = secret("token");
    on.signIn.use(mine);
    await fileStore(root).write(fake.url.origin, theirs);
    const reads = on.store.holdReads();
    fake.queue("listWatchEvents", expired());
    const call = on.call("tail_events", {});
    await reads.reached;
    expect(on.signIn.token()).toBeUndefined();
    on.store.failWrites = true;
    await login(on, granted);
    const writes = on.store.writes;
    reads.release();
    await call;
    expect(on.signIn.token()).toBe(granted);
    await on.call("tail_events", {});
    expect(lastAuthorization()).toBe(`Bearer ${granted}`);
    expect(on.store.writes).toBe(writes);
  });

  it("a console that started signed out picks up a sibling's login at its first refusal", async () => {
    const root = temporaryRoot();
    const on = await session(root);
    const theirs = secret("token");
    await fileStore(root).write(fake.url.origin, theirs);
    fake.queue("listWatchEvents", expired());
    const writes = on.store.writes;
    const refused = await on.call("tail_events", {});
    expect(refused.isError).toBe(true);
    expect(refused.text).toContain(HINT);
    expect(fake.callsOf("listWatchEvents")[0]?.authorization).toBeNull();
    await on.call("tail_events", {});
    expect(lastAuthorization()).toBe(`Bearer ${theirs}`);
    expect(on.store.writes).toBe(writes);
  });

  it("a grant during the pick-up wins over the stored token", async () => {
    const root = temporaryRoot();
    const on = await session(root);
    const theirs = secret("token");
    const granted = secret("token");
    const reads = on.store.holdReads();
    fake.queue("listWatchEvents", expired());
    const call = on.call("tail_events", {});
    await reads.reached;
    on.store.failWrites = true;
    await login(on, granted);
    await fileStore(root).write(fake.url.origin, theirs);
    const writes = on.store.writes;
    reads.release();
    await call;
    expect(on.signIn.token()).toBe(granted);
    expect(on.store.writes).toBe(writes);
  });

  it("a signed-out refusal with nothing stored stays signed out after one read", async () => {
    const on = await session();
    fake.queue("listWatchEvents", expired());
    const reads = on.store.reads;
    const writes = on.store.writes;
    await on.call("tail_events", {});
    expect(on.store.reads).toBe(reads + 1);
    expect(on.store.writes).toBe(writes);
    expect(on.signIn.token()).toBeUndefined();
  });

  it("a refusal of a call that carried no token leaves a token granted since", async () => {
    const on = await session();
    const granted = secret("token");
    const late = held();
    fake.queue("listWatchEvents", late.answer);
    const call = on.call("tail_events", {});
    await received(1);
    await login(on, granted);
    const reads = on.store.reads;
    const writes = on.store.writes;
    late.give(expired());
    await call;
    expect(on.store.reads).toBe(reads);
    expect(on.store.writes).toBe(writes);
    expect(on.signIn.token()).toBe(granted);
  });

  it("refuses a device challenge without a handle and holds no flow", async () => {
    const on = await session();
    fake.queue("listProviders", providers("github"));
    fake.queue("beginLogin", challenge("", on.scheduler.time));
    expect(await on.call("login")).toEqual({
      isError: true,
      text: "the plane began a login without a handle; call login again",
    });
    fake.queue("listProviders", providers("github"));
    fake.queue("beginLogin", challenge(secret("handle"), on.scheduler.time));
    expect(JSON.parse((await on.call("login")).text)).toMatchObject({ state: "started" });
    expect(fake.callsOf("pollDeviceLogin")).toHaveLength(0);
  });

  it("a refusal's keychain removal never deletes a grant that lands during its lookup", async () => {
    const root = temporaryRoot();
    const fakes = new FakeKeychain(join(root, "bin"), join(root, "keychain"));
    const store = createTokenStore({
      platform: process.platform === "linux" ? "linux" : "darwin",
      path: fakes.bin,
      configDir: join(root, "config"),
      warn: warnLine,
    });
    const on = await session(root, store);
    const old = secret("token");
    const granted = secret("token");
    await login(on, old);
    expect(fakes.entry(fake.url.origin)).toBe(old);
    fakes.holdLookups();
    fake.queue("listWatchEvents", expired());
    const refused = on.call("tail_events", {});
    await vi.waitFor(() => {
      expect(fakes.heldLookup()).toBe(true);
    });
    fake.queue("listProviders", providers("github"));
    fake.queue("beginLogin", challenge(secret("handle"), on.scheduler.time));
    await on.call("login");
    fake.queue("pollDeviceLogin", grant(granted));
    const poll = on.call("login");
    await vi.waitFor(() => {
      expect(fake.callsOf("pollDeviceLogin")).toHaveLength(1);
    });
    fakes.releaseLookups();
    await refused;
    expect(JSON.parse((await poll).text)).toMatchObject({ state: "signed_in", kept: true });
    expect(on.signIn.token()).toBe(granted);
    expect(fakes.entry(fake.url.origin)).toBe(granted);
    expect(await store.read(fake.url.origin)).toBe(granted);
  });

  /** The loopback URI the latest `beginLogin` carried. */
  function lastUri(): string {
    const begin = fake.callsOf("beginLogin").at(-1)?.request as BeginLoginRequest | undefined;
    return begin?.loopbackRedirectUri ?? "";
  }

  /** Begins a redirect login with `provider` and `state`: its listener's URI and the answer. */
  async function beginRedirect(
    on: Session,
    state: string,
    provider = "sso",
  ): Promise<{ uri: string; started: { isError: boolean; text: string } }> {
    let uri = "";
    fake.queue(
      "beginLogin",
      (async () => {
        await vi.waitFor(() => {
          expect(lastUri()).not.toBe("");
        });
        uri = lastUri();
        return redirect(state, uri);
      })(),
    );
    const started = await on.call("login", { provider });
    return { uri, started };
  }

  it("sends a 127.0.0.1 listener with BeginLogin", async () => {
    const on = await session();
    fake.queue("listProviders", providers("github"));
    fake.queue("beginLogin", challenge(secret("handle"), on.scheduler.time));
    await on.call("login");
    const uri = new URL(lastUri());
    expect(uri.protocol).toBe("http:");
    expect(uri.hostname).toBe("127.0.0.1");
    expect(Number(uri.port)).toBeGreaterThan(0);
    expect(uri.pathname).toBe("/callback");
  });

  it("a device answer closes the listener and polls as before", async () => {
    const on = await session();
    const handle = secret("handle");
    const token = secret("token");
    fake.queue("listProviders", providers("github"));
    fake.queue("beginLogin", challenge(handle, on.scheduler.time));
    expect(JSON.parse((await on.call("login")).text)).toMatchObject({ state: "started" });
    expect(await browse(lastUri(), {})).toBe("refused");
    fake.queue("pollDeviceLogin", PENDING);
    expect(JSON.parse((await on.call("login")).text)).toMatchObject({ state: "pending" });
    fake.queue("pollDeviceLogin", grant(token));
    expect(JSON.parse((await on.call("login")).text)).toMatchObject({ state: "signed_in" });
    expect(on.signIn.token()).toBe(token);
  });

  it("a credentials answer or a refused BeginLogin closes the listener", async () => {
    const on = await session();
    fake.queue("beginLogin", {
      value: create(BeginLoginResponseSchema, { start: { case: "credentials", value: {} } }),
    });
    expect((await on.call("login", { provider: "token" })).isError).toBe(true);
    expect(await browse(lastUri(), {})).toBe("refused");

    fake.queue("beginLogin", {
      error: planeError(Code.InvalidArgument, "PROVIDER_UNKNOWN", "no such provider"),
    });
    const refused = await on.call("login", { provider: "missing" });
    expect(refused.isError).toBe(true);
    expect(refused.text.startsWith("INVALID_ARGUMENT")).toBe(true);
    expect(fake.callsOf("beginLogin")).toHaveLength(2);
    expect(await browse(lastUri(), {})).toBe("refused");
  });

  it("a redirect answer completes through the listener", async () => {
    const on = await session();
    const state = flowState();
    const code = secret("code");
    const token = secret("token");
    const { uri, started } = await beginRedirect(on, state);
    const answered = JSON.parse(started.text) as Record<string, unknown>;
    expect(answered).toEqual({
      state: "started",
      authorise_url: expect.stringContaining("https://id.example.test/authorize?") as string,
      expires_at: new Date(on.scheduler.time + 600_000).toISOString(),
    });
    expect(await browse(uri.replace("/callback", "/other"), { code, state })).toBe(404);
    expect(await browse(uri, { code, state: "another" })).toBe(400);
    expect(JSON.parse((await on.call("login")).text)).toMatchObject({ state: "pending" });
    expect(fake.callsOf("completeLogin")).toHaveLength(0);

    fake.queue("completeLogin", completed(token));
    expect(await browse(uri, { code, state })).toBe(200);
    await vi.waitFor(() => {
      expect(fake.callsOf("completeLogin")).toHaveLength(1);
    });
    const complete = fake.callsOf("completeLogin")[0]?.request as CompleteLoginRequest;
    expect(complete.provider).toBe("sso");
    expect(complete.clientKind).toBe(ClientKind.CONSOLE_MCP);
    expect(complete.credentials.case).toBe("redirect");
    if (complete.credentials.case === "redirect") {
      expect(complete.credentials.value.code?.value).toBe(code);
      expect(complete.credentials.value.state).toBe(state);
    }
    await vi.waitFor(async () => {
      expect(JSON.parse((await on.call("login")).text)).toEqual({
        state: "signed_in",
        session_id: "s-2",
        expires_at: "2026-12-16T10:00:00.000Z",
        kept: true,
      });
    });
    expect(on.signIn.token()).toBe(token);
    expect(await browse(uri, { code, state })).toBe("refused");
  });

  it("a callback error ends the held flow", async () => {
    const on = await session();
    const state = flowState();
    const { uri } = await beginRedirect(on, state);
    expect(await browse(uri, { error: "access_denied", state: "another" })).toBe(400);
    expect(JSON.parse((await on.call("login")).text)).toMatchObject({ state: "pending" });
    expect(await browse(uri, { error: "access_denied", state })).toBe(200);
    const ended = await on.call("login");
    expect(ended.isError).toBe(true);
    expect(ended.text).toContain("did not authorise the sign-in");
    expect(fake.callsOf("completeLogin")).toHaveLength(0);
    expect(await browse(uri, { error: "access_denied", state })).toBe("refused");
    fake.queue("beginLogin", challenge(secret("handle"), on.scheduler.time));
    expect(JSON.parse((await on.call("login", { provider: "sso" })).text)).toMatchObject({
      state: "started",
    });
    expect(fake.callsOf("beginLogin")).toHaveLength(2);
  });

  it("the listener closes after its lifetime", async () => {
    const on = await session();
    const state = flowState();
    const { uri } = await beginRedirect(on, state);
    on.scheduler.time += 600_000;
    fake.queue("beginLogin", challenge(secret("handle"), on.scheduler.time));
    expect(JSON.parse((await on.call("login", { provider: "sso" })).text)).toMatchObject({
      state: "started",
      user_code: "WDJB-MJHT",
    });
    expect(await browse(uri, { code: "c", state })).toBe("refused");

    const next = flowState();
    const { uri: timed } = await beginRedirect(on, next, "other");
    expect(on.scheduler.delay("login-redirect")).toBe(600_000);
    await on.scheduler.fire("login-redirect");
    expect(await browse(timed, { code: "c", state: next })).toBe("refused");
    fake.queue("beginLogin", challenge(secret("handle"), on.scheduler.time));
    expect(JSON.parse((await on.call("login", { provider: "sso" })).text)).toMatchObject({
      state: "started",
      user_code: "WDJB-MJHT",
    });
  });

  it("a replaced flow's listener closes", async () => {
    const on = await session();
    const state = flowState();
    const code = secret("code");
    const token = secret("token");
    const late = held();
    fake.queue("completeLogin", late.answer);
    const { uri } = await beginRedirect(on, state);
    expect(await browse(uri, { code, state })).toBe(200);
    await vi.waitFor(() => {
      expect(fake.callsOf("completeLogin")).toHaveLength(1);
    });
    const { uri: other } = await beginRedirect(on, flowState(), "other");
    expect(await browse(uri, { code, state })).toBe("refused");
    late.give(completed(token));
    expect(JSON.parse((await on.call("login")).text)).toMatchObject({ state: "pending" });
    expect(on.signIn.token()).toBeUndefined();
    fake.queue("beginLogin", challenge(secret("handle"), on.scheduler.time));
    await on.call("login", { provider: "github" });
    expect(await browse(other, { code, state })).toBe("refused");
    expect(on.signIn.token()).toBeUndefined();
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
