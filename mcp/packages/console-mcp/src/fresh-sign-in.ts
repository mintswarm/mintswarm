import type { JsonObject } from "@bufbuild/protobuf";
import { timestampMs } from "@bufbuild/protobuf/wkt";
import { Code, ConnectError } from "@connectrpc/connect";
import type { CallToolResult } from "@modelcontextprotocol/sdk/types.js";
import { z } from "zod";
import { adminWindowJson, type ConfirmPrompter } from "./confirm.js";
import { errorLine, failedResult } from "./errors.js";
import { challengeJson, ENDING_CODES } from "./link.js";
import { answer } from "./login.js";
import type { Clients } from "./plane.js";
import { advertisedSchema, parseArguments } from "./tools.js";

/** The values the fresh sign-in tool is built from. */
export interface FreshSignInOptions {
  readonly auth: Clients["auth"];
  /** The clock, in milliseconds since the epoch. */
  readonly now: () => number;
  /** The confirm prompter, told of every session the tool reads. */
  readonly prompter: ConfirmPrompter;
}

/** A device-flow fresh sign-in begun and not finished: its handle and challenge, in memory only. */
interface HeldFlow {
  readonly handle: string;
  /** When the challenge expires, in milliseconds since the epoch, or undefined when not said. */
  readonly expiresAtMs: number | undefined;
  /** The challenge's fields as the tool answers them, without the handle. */
  readonly challenge: JsonObject;
}

/** The tool's description. */
const DESCRIPTION = [
  "Opens the signed-in mintswarm session's admin window with a fresh GitHub sign-in by the device flow, through AuthService.BeginFreshSignIn and AuthService.PollFreshSignIn; call it when a confirm prompt names fresh_sign_in.",
  "The first call begins it and answers user_code and verification_url: relay both to the person word for word, for them to enter the code at the URL on GitHub with the same account.",
  "Then call fresh_sign_in again to finish: it answers pending until the person has entered the code, and opened with the admin window once the plane opens it.",
  "After opened, repeat the call that answered confirm, such as accept_owners with the same commit.",
  "A session whose provider is not a github provider opens its window by the host confirmation that the confirm prompt carries, not by this tool.",
].join(" ");

const freshSignInArguments = z.strictObject({});

/**
 * The `fresh_sign_in` tool: a first call begins a device-flow fresh sign-in with the session's own
 * provider and holds its handle in memory, and each later call polls with it once, until the plane
 * opens the session's admin window.
 */
export class FreshSignInTool {
  readonly description = DESCRIPTION;
  readonly inputSchema = advertisedSchema(freshSignInArguments);
  private held: HeldFlow | undefined;

  constructor(private readonly options: FreshSignInOptions) {}

  /** Answers one call; throws `ArgumentsError` for any argument, and a call's failure. */
  async call(args: JsonObject): Promise<CallToolResult> {
    parseArguments(freshSignInArguments, args);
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
  private async poll(held: HeldFlow): Promise<CallToolResult> {
    let response;
    try {
      response = await this.options.auth.pollFreshSignIn({ handle: { value: held.handle } });
    } catch (error) {
      const code = ConnectError.from(error).code;
      const line = errorLine({ kind: "thrown", error });
      if (!ENDING_CODES.has(code)) {
        return failedResult(line);
      }
      this.forget(held);
      return failedResult(
        code === Code.NotFound
          ? `${line}; the next fresh_sign_in call starts a new fresh sign-in`
          : line,
      );
    }
    const result = response.result;
    switch (result.case) {
      case "pending":
        return answer({ state: "pending", ...held.challenge });
      case "session":
        this.forget(held);
        this.options.prompter.observe(result.value);
        return answer({ state: "opened", admin_window: adminWindowJson(result.value.adminWindow) });
      default:
        return failedResult("the plane answered the poll with no result; call fresh_sign_in again");
    }
  }

  /** Forgets `held`, unless a newer fresh sign-in replaced it. */
  private forget(held: HeldFlow): void {
    if (this.held === held) {
      this.held = undefined;
    }
  }

  /** Begins a fresh sign-in with the session's own provider. */
  private async begin(): Promise<CallToolResult> {
    const { session } = await this.options.auth.getSession({});
    if (session === undefined) {
      return failedResult("the plane answered GetSession with no session");
    }
    this.options.prompter.observe(session);
    const response = await this.options.auth.beginFreshSignIn({ provider: session.provider });
    const start = response.start;
    if (start.case !== "device") {
      return failedResult("the console MCP signs in afresh only with the device flow");
    }
    const challenge = start.value;
    const handle = challenge.handle?.value ?? "";
    if (handle === "") {
      return failedResult(
        "the plane began a fresh sign-in without a handle; call fresh_sign_in again",
      );
    }
    const flow: HeldFlow = {
      handle,
      expiresAtMs: challenge.expiresAt === undefined ? undefined : timestampMs(challenge.expiresAt),
      challenge: challengeJson(challenge),
    };
    this.held = flow;
    return answer({ state: "started", ...flow.challenge });
  }
}
