import { hostname } from "node:os";
import type { JsonObject, JsonValue } from "@bufbuild/protobuf";
import { timestampDate, timestampMs, type Timestamp } from "@bufbuild/protobuf/wkt";
import { Code, ConnectError } from "@connectrpc/connect";
import {
  ClientKind,
  type BeginLoginResponse,
  type DeviceChallenge,
  type SessionGrant,
} from "@gen/mintswarm/auth/v1/auth_pb";
import type { CallToolResult } from "@modelcontextprotocol/sdk/types.js";
import { errorLine, failedResult } from "./errors.js";
import { LOOPBACK_LIFETIME_MS, openLoopback, type Callback, type Loopback } from "./loopback.js";
import type { Scheduler } from "./leases.js";
import type { Clients, SignIn } from "./plane.js";
import { ArgumentsError, type ObjectSchema } from "./tools.js";

/** The values the login tool is built from. */
export interface LoginOptions {
  readonly auth: Clients["auth"];
  readonly signIn: SignIn;
  /** The clock, in milliseconds since the epoch. */
  readonly now: () => number;
  /** The requesting host's name sent with `BeginLogin`; `os.hostname()` when unset. */
  readonly hostname?: () => string;
  /** The timer that closes a held redirect flow's listener after its lifetime. */
  readonly scheduler: Pick<Scheduler, "arm" | "disarm">;
  /** Opens the loopback listener sent with `BeginLogin`; `openLoopback` when unset. */
  readonly openLoopback?: () => Promise<Loopback>;
}

/** A device flow begun and not finished: its provider, handle and challenge, in memory only. */
interface DeviceFlow {
  readonly kind: "device";
  readonly provider: string;
  readonly handle: string;
  /** When the challenge expires, in milliseconds since the epoch, or undefined when not said. */
  readonly expiresAtMs: number | undefined;
  /** The challenge's fields as the tool answers them, without the handle. */
  readonly challenge: JsonObject;
}

/** What a redirect flow's `CompleteLogin` came to: a grant, or the failed result to answer. */
type Outcome =
  | { readonly kind: "granted"; readonly grant: SessionGrant }
  | { readonly kind: "failed"; readonly result: CallToolResult };

/**
 * A loopback redirect flow begun and not finished: its provider, its listener, and once the
 * issuer's redirect has come and `CompleteLogin` has answered, its outcome, in memory only.
 */
interface RedirectFlow {
  readonly kind: "redirect";
  readonly provider: string;
  readonly host: string;
  readonly loopback: Loopback;
  /** When the listener closes, in milliseconds since the epoch. */
  readonly expiresAtMs: number;
  /** The authorise URL and expiry as the tool answers them. */
  readonly started: JsonObject;
  outcome: Outcome | undefined;
}

/** A login begun and not finished. */
type HeldFlow = DeviceFlow | RedirectFlow;

/** The poll failures that end the flow: its handle is forgotten. */
const ENDING_CODES: ReadonlySet<Code> = new Set([
  Code.NotFound,
  Code.PermissionDenied,
  Code.FailedPrecondition,
]);

/** The tool's description. */
const DESCRIPTION = [
  "Signs this console MCP in to the plane, through AuthService.BeginLogin and then AuthService.PollDeviceLogin for the device flow, or a listener on 127.0.0.1 and AuthService.CompleteLogin for an oidc provider's browser redirect.",
  "The first call begins a login. A device flow answers user_code, verification_url and description: relay all three to the person word for word, and have the person check that the description names their own client, host and time before entering the code at the URL.",
  "A browser redirect answers authorise_url and expires_at: give the person the URL to open in a browser on this machine; the issuer sends the browser back to the listener.",
  "Then call login again to finish: it answers pending until the person has signed in, and signed_in once the plane grants the session.",
  "provider names the login provider, needed only when the plane offers more than one.",
  "Signing in again begins a new login and replaces the current session token on grant; the earlier session stays open on the plane until its limits end it.",
].join(" ");

/** The tool's arguments' schema: one optional `provider`. */
const INPUT_SCHEMA: ObjectSchema = {
  type: "object",
  properties: {
    provider: {
      type: "string",
      description:
        "The login provider's id, such as github; needed only when the plane offers more than one.",
    },
  },
  additionalProperties: false,
};

/** A successful result of `value` as JSON. */
export function answer(value: JsonValue): CallToolResult {
  return { content: [{ type: "text", text: JSON.stringify(value, null, 2) }] };
}

/** `timestamp` as RFC 3339 text, or null when unset. */
export function timeJson(timestamp: Timestamp | undefined): JsonValue {
  return timestamp === undefined ? null : timestampDate(timestamp).toISOString();
}

/** The provider `args` name, or undefined; throws `ArgumentsError` for anything else. */
function readProvider(args: JsonObject): string | undefined {
  for (const key of Object.keys(args)) {
    if (key !== "provider") {
      throw new ArgumentsError(`unknown argument ${key}`);
    }
  }
  const provider = args["provider"];
  if (provider === undefined || provider === null) {
    return undefined;
  }
  if (typeof provider !== "string" || provider === "") {
    throw new ArgumentsError("provider must be a non-empty string");
  }
  return provider;
}

/** The challenge's fields as the tool answers them, built one by one, never its handle. */
function challengeJson(challenge: DeviceChallenge): JsonObject {
  return {
    user_code: challenge.userCode,
    verification_url: challenge.verificationUrl,
    description: challenge.description,
    interval_seconds: Number(challenge.interval?.seconds ?? 0n),
    expires_at: timeJson(challenge.expiresAt),
  };
}

/**
 * The `login` tool: a first call opens a listener on `127.0.0.1` and begins a login with its URI.
 * A device answer closes the listener and holds the flow's handle in memory, and each later call
 * polls with it once, until the plane grants the session, which `SignIn` adopts. A redirect
 * answer holds the listener for at most 600 seconds: the issuer's redirect with the flow's
 * `state` sends its code in `CompleteLogin` at once, and a later call answers pending until then,
 * and then adopts the grant or answers the refusal. Any other answer, or a failed `BeginLogin`,
 * closes the listener; so does a flow replaced or expired, whose grant is never adopted.
 */
export class LoginTool {
  readonly description = DESCRIPTION;
  readonly inputSchema = INPUT_SCHEMA;
  private held: HeldFlow | undefined;

  constructor(private readonly options: LoginOptions) {}

  /** Answers one call; throws `ArgumentsError` for arguments it refuses, and a call's failure. */
  async call(args: JsonObject): Promise<CallToolResult> {
    const provider = readProvider(args);
    const held = this.held;
    if (held !== undefined) {
      const expired = held.expiresAtMs !== undefined && this.options.now() >= held.expiresAtMs;
      if (!expired && (provider === undefined || provider === held.provider)) {
        return held.kind === "device" ? this.poll(held) : this.redirected(held);
      }
      this.forget(held);
    }
    return this.begin(provider);
  }

  /** Answers `held`'s outcome once `CompleteLogin` has answered, and pending until then. */
  private async redirected(held: RedirectFlow): Promise<CallToolResult> {
    const outcome = held.outcome;
    if (outcome === undefined) {
      return answer({ state: "pending", ...held.started });
    }
    this.forget(held);
    if (outcome.kind === "failed") {
      return outcome.result;
    }
    return this.adopt(outcome.grant);
  }

  /** Takes the issuer's redirect of `held`: sends its code in `CompleteLogin` and keeps the outcome. */
  private async take(held: RedirectFlow, state: string, callback: Callback): Promise<void> {
    if (callback.kind === "error") {
      held.outcome = {
        kind: "failed",
        result: failedResult(
          `the issuer did not authorise the sign-in (${JSON.stringify(callback.error)}); call login again`,
        ),
      };
      return;
    }
    try {
      const response = await this.options.auth.completeLogin({
        provider: held.provider,
        clientKind: ClientKind.CONSOLE_MCP,
        host: held.host,
        credentials: { case: "redirect", value: { code: { value: callback.code }, state } },
      });
      held.outcome =
        response.session === undefined
          ? {
              kind: "failed",
              result: failedResult("the plane granted no session; call login again"),
            }
          : { kind: "granted", grant: response.session };
    } catch (error) {
      held.outcome = { kind: "failed", result: failedResult(errorLine({ kind: "thrown", error })) };
    }
  }

  /** Adopts `grant`'s token and answers signed_in. */
  private async adopt(grant: SessionGrant): Promise<CallToolResult> {
    const token = grant.token?.value ?? "";
    if (token === "") {
      return failedResult("the plane granted a session without a token; call login again");
    }
    const kept = await this.options.signIn.adopt(token);
    return answer({
      state: "signed_in",
      session_id: grant.sessionId,
      expires_at: timeJson(grant.expiresAt),
      kept,
    });
  }

  /** Polls `held` once. */
  private async poll(held: DeviceFlow): Promise<CallToolResult> {
    let response;
    try {
      response = await this.options.auth.pollDeviceLogin({ handle: { value: held.handle } });
    } catch (error) {
      const code = ConnectError.from(error).code;
      if (!ENDING_CODES.has(code)) {
        return failedResult(errorLine({ kind: "thrown", error }));
      }
      this.forget(held);
      const line = errorLine({ kind: "thrown", error });
      return failedResult(
        code === Code.NotFound ? `${line}; the next login call starts a new login` : line,
      );
    }
    const result = response.result;
    switch (result.case) {
      case "pending":
        return answer({ state: "pending", ...held.challenge });
      case "session":
        this.forget(held);
        return this.adopt(result.value);
      default:
        return failedResult("the plane answered the poll with no result; call login again");
    }
  }

  /** Forgets `held`, unless a newer flow replaced it, and closes its listener. */
  private forget(held: HeldFlow): void {
    if (held.kind === "redirect") {
      held.loopback.close();
    }
    if (this.held === held) {
      this.held = undefined;
      if (held.kind === "redirect") {
        this.options.scheduler.disarm("login-redirect");
      }
    }
  }

  /** Begins a login with `provider`, or with the plane's only provider when undefined. */
  private async begin(named: string | undefined): Promise<CallToolResult> {
    const provider = named ?? (await this.onlyProvider());
    const host = (this.options.hostname ?? hostname)();
    const loopback = await (this.options.openLoopback ?? openLoopback)();
    let held = false;
    try {
      const response = await this.options.auth.beginLogin({
        provider,
        clientKind: ClientKind.CONSOLE_MCP,
        host,
        loopbackRedirectUri: loopback.uri,
      });
      const start = response.start;
      if (start.case === "redirect") {
        const flow = this.hold(provider, host, loopback, start.value.url);
        if (flow === undefined) {
          return failedResult("the plane's authorise URL carries no state; call login again");
        }
        held = true;
        return answer({ state: "started", ...flow.started });
      }
      return this.device(provider, start);
    } finally {
      if (!held) {
        loopback.close();
      }
    }
  }

  /** Holds a redirect flow to `url` on `loopback`; undefined when `url` carries no `state`. */
  private hold(
    provider: string,
    host: string,
    loopback: Loopback,
    url: string,
  ): RedirectFlow | undefined {
    const state = URL.canParse(url) ? new URL(url).searchParams.get("state") : null;
    if (state === null || state === "") {
      return undefined;
    }
    const expiresAtMs = this.options.now() + LOOPBACK_LIFETIME_MS;
    const flow: RedirectFlow = {
      kind: "redirect",
      provider,
      host,
      loopback,
      expiresAtMs,
      started: { authorise_url: url, expires_at: new Date(expiresAtMs).toISOString() },
      outcome: undefined,
    };
    loopback.expect(state, (callback) => {
      void this.take(flow, state, callback);
    });
    this.held = flow;
    this.options.scheduler.arm("login-redirect", LOOPBACK_LIFETIME_MS, () => {
      this.forget(flow);
      return Promise.resolve();
    });
    return flow;
  }

  /** Holds the device flow `start` begins, or refuses another start. */
  private device(provider: string, start: BeginLoginResponse["start"]): CallToolResult {
    if (start.case !== "device") {
      return failedResult(
        "the console MCP signs in only with the device flow or a browser redirect",
      );
    }
    const challenge = start.value;
    const handle = challenge.handle?.value ?? "";
    if (handle === "") {
      return failedResult("the plane began a login without a handle; call login again");
    }
    const flow: DeviceFlow = {
      kind: "device",
      provider,
      handle,
      expiresAtMs: challenge.expiresAt === undefined ? undefined : timestampMs(challenge.expiresAt),
      challenge: challengeJson(challenge),
    };
    this.held = flow;
    return answer({ state: "started", ...flow.challenge });
  }

  /** The id of the plane's only provider; throws `ArgumentsError` when it offers none or several. */
  private async onlyProvider(): Promise<string> {
    const { providers } = await this.options.auth.listProviders({});
    const [only] = providers;
    if (only !== undefined && providers.length === 1) {
      return only.id;
    }
    throw new ArgumentsError(
      providers.length === 0
        ? "the plane offers no login provider"
        : `name a provider: ${providers.map((provider) => provider.id).join(", ")}`,
    );
  }
}
