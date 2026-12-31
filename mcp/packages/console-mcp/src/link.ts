import { hostname } from "node:os";
import { toJson, type JsonObject } from "@bufbuild/protobuf";
import { timestampMs } from "@bufbuild/protobuf/wkt";
import { Code, ConnectError } from "@connectrpc/connect";
import { ClientKind, LinkSchema, type DeviceChallenge } from "@gen/mintswarm/auth/v1/auth_pb";
import type { CallToolResult } from "@modelcontextprotocol/sdk/types.js";
import { errorLine, failedResult } from "./errors.js";
import { answer, timeJson } from "./login.js";
import type { Clients } from "./plane.js";
import { ArgumentsError, type ObjectSchema } from "./tools.js";

/** The values the link tool is built from. */
export interface LinkOptions {
  readonly auth: Clients["auth"];
  /** The clock, in milliseconds since the epoch. */
  readonly now: () => number;
  /** The requesting host's name sent with `BeginLink`; `os.hostname()` when unset. */
  readonly hostname?: () => string;
}

/** A device-flow link begun and not finished: its handle and challenge, in memory only. */
interface HeldLink {
  readonly handle: string;
  /** When the challenge expires, in milliseconds since the epoch, or undefined when not said. */
  readonly expiresAtMs: number | undefined;
  /** The challenge's fields as the tool answers them, without the handle. */
  readonly challenge: JsonObject;
}

/** The poll failures that end a link or a fresh sign-in: its handle is forgotten. */
export const ENDING_CODES: ReadonlySet<Code> = new Set([
  Code.NotFound,
  Code.PermissionDenied,
  Code.AlreadyExists,
  Code.FailedPrecondition,
]);

/** The tool's description. */
const DESCRIPTION = [
  "Links the signed-in mintswarm identity to a GitHub account with the device flow, through AuthService.BeginLink and AuthService.PollDeviceLink; sign in with login first.",
  "The first call begins a link and answers user_code and verification_url: relay both to the person word for word, for them to enter the code at the URL on GitHub.",
  "Then call link again to finish: it answers pending until the person has entered the code, and linked with the GitHub login once the plane links the account.",
  "A link carries no request description; if the plane sends one, it is answered as description, to relay word for word too.",
  "Calling link again after linked begins a new link.",
].join(" ");

/** The tool's arguments' schema: none. */
const INPUT_SCHEMA: ObjectSchema = {
  type: "object",
  properties: {},
  additionalProperties: false,
};

/** Throws `ArgumentsError` for any argument in `args`. */
function readNone(args: JsonObject): void {
  for (const key of Object.keys(args)) {
    throw new ArgumentsError(`unknown argument ${key}`);
  }
}

/** The challenge's fields as the tool answers them, built one by one, never its handle. */
export function challengeJson(challenge: DeviceChallenge): JsonObject {
  const fields: JsonObject = {
    user_code: challenge.userCode,
    verification_url: challenge.verificationUrl,
    interval_seconds: Number(challenge.interval?.seconds ?? 0n),
    expires_at: timeJson(challenge.expiresAt),
  };
  return challenge.description === "" ? fields : { ...fields, description: challenge.description };
}

/**
 * The `link` tool: a first call begins a device-flow link and holds its handle in memory, and
 * each later call polls with it once, until the plane links the GitHub account.
 */
export class LinkTool {
  readonly description = DESCRIPTION;
  readonly inputSchema = INPUT_SCHEMA;
  private held: HeldLink | undefined;

  constructor(private readonly options: LinkOptions) {}

  /** Answers one call; throws `ArgumentsError` for any argument, and a call's failure. */
  async call(args: JsonObject): Promise<CallToolResult> {
    readNone(args);
    const held = this.held;
    if (held !== undefined) {
      const expired = held.expiresAtMs !== undefined && this.options.now() >= held.expiresAtMs;
      if (!expired) {
        return this.poll(held);
      }
      this.held = undefined;
    }
    return this.begin();
  }

  /** Polls `held` once. */
  private async poll(held: HeldLink): Promise<CallToolResult> {
    let response;
    try {
      response = await this.options.auth.pollDeviceLink({ handle: { value: held.handle } });
    } catch (error) {
      const code = ConnectError.from(error).code;
      const line = errorLine({ kind: "thrown", error });
      if (!ENDING_CODES.has(code)) {
        return failedResult(line);
      }
      this.forget(held);
      return failedResult(
        code === Code.NotFound ? `${line}; the next link call starts a new link` : line,
      );
    }
    const result = response.result;
    switch (result.case) {
      case "pending":
        return answer({ state: "pending", ...held.challenge });
      case "link":
        this.forget(held);
        return answer({
          state: "linked",
          link: toJson(LinkSchema, result.value, { useProtoFieldName: true }),
        });
      default:
        return failedResult("the plane answered the poll with no result; call link again");
    }
  }

  /** Forgets `held`, unless a newer link replaced it. */
  private forget(held: HeldLink): void {
    if (this.held === held) {
      this.held = undefined;
    }
  }

  /** Begins a link. */
  private async begin(): Promise<CallToolResult> {
    const response = await this.options.auth.beginLink({
      clientKind: ClientKind.CONSOLE_MCP,
      host: (this.options.hostname ?? hostname)(),
    });
    const start = response.start;
    if (start.case !== "device") {
      return failedResult("the console MCP links only with the device flow");
    }
    const challenge = start.value;
    const handle = challenge.handle?.value ?? "";
    if (handle === "") {
      return failedResult("the plane began a link without a handle; call link again");
    }
    const flow: HeldLink = {
      handle,
      expiresAtMs: challenge.expiresAt === undefined ? undefined : timestampMs(challenge.expiresAt),
      challenge: challengeJson(challenge),
    };
    this.held = flow;
    return answer({ state: "started", ...flow.challenge });
  }
}
