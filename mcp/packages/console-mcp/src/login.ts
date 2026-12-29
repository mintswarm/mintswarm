import { hostname } from "node:os";
import type { JsonObject, JsonValue } from "@bufbuild/protobuf";
import { timestampDate, timestampMs, type Timestamp } from "@bufbuild/protobuf/wkt";
import { Code, ConnectError } from "@connectrpc/connect";
import { ClientKind, type DeviceChallenge } from "@gen/mintswarm/auth/v1/auth_pb";
import type { CallToolResult } from "@modelcontextprotocol/sdk/types.js";
import { errorLine, failedResult } from "./errors.js";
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
}

/** A device flow begun and not finished: its provider, handle and challenge, in memory only. */
interface HeldFlow {
  readonly provider: string;
  readonly handle: string;
  /** When the challenge expires, in milliseconds since the epoch, or undefined when not said. */
  readonly expiresAtMs: number | undefined;
  /** The challenge's fields as the tool answers them, without the handle. */
  readonly challenge: JsonObject;
}

/** The poll failures that end the flow: its handle is forgotten. */
const ENDING_CODES: ReadonlySet<Code> = new Set([
  Code.NotFound,
  Code.PermissionDenied,
  Code.FailedPrecondition,
]);

/** The tool's description. */
const DESCRIPTION = [
  "Signs this console MCP in to the plane with the device flow, through AuthService.BeginLogin and AuthService.PollDeviceLogin.",
  "The first call begins a login and answers user_code, verification_url and description: relay all three to the person word for word, and have the person check that the description names their own client, host and time before entering the code at the URL.",
  "Then call login again to finish: it answers pending until the person has entered the code, and signed_in once the plane grants the session.",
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
 * The `login` tool: a first call begins a device-flow login and holds its handle in memory, and
 * each later call polls with it once, until the plane grants the session, which `SignIn` adopts.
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
        return this.poll(held);
      }
      this.held = undefined;
    }
    return this.begin(provider);
  }

  /** Polls `held` once. */
  private async poll(held: HeldFlow): Promise<CallToolResult> {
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
      case "session": {
        const grant = result.value;
        const token = grant.token?.value ?? "";
        this.forget(held);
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
      default:
        return failedResult("the plane answered the poll with no result; call login again");
    }
  }

  /** Forgets `held`, unless a newer flow replaced it. */
  private forget(held: HeldFlow): void {
    if (this.held === held) {
      this.held = undefined;
    }
  }

  /** Begins a login with `provider`, or with the plane's only provider when undefined. */
  private async begin(named: string | undefined): Promise<CallToolResult> {
    const provider = named ?? (await this.onlyProvider());
    const response = await this.options.auth.beginLogin({
      provider,
      clientKind: ClientKind.CONSOLE_MCP,
      host: (this.options.hostname ?? hostname)(),
    });
    const start = response.start;
    if (start.case !== "device") {
      return failedResult("the console MCP signs in only with the device flow");
    }
    const challenge = start.value;
    const handle = challenge.handle?.value ?? "";
    if (handle === "") {
      return failedResult("the plane began a login without a handle; call login again");
    }
    const flow: HeldFlow = {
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
