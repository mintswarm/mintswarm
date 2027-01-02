import type { JsonObject } from "@bufbuild/protobuf";
import { timestampMs } from "@bufbuild/protobuf/wkt";
import { Code, ConnectError } from "@connectrpc/connect";
import type { BeginFreshSignInResponse, Session } from "@gen/mintswarm/auth/v1/auth_pb";
import type { CallToolResult } from "@modelcontextprotocol/sdk/types.js";
import { z } from "zod";
import { adminWindowJson, type ConfirmPrompter } from "./confirm.js";
import { errorLine, failedResult } from "./errors.js";
import type { Scheduler, Slot } from "./leases.js";
import { challengeJson, ENDING_CODES } from "./link.js";
import { answer } from "./login.js";
import { LOOPBACK_LIFETIME_MS, openLoopback, type Callback, type Loopback } from "./loopback.js";
import type { Clients } from "./plane.js";
import { advertisedSchema, parseArguments } from "./tools.js";

/** The scheduler key of the timer that closes a held redirect fresh sign-in's listener. */
const REDIRECT_TIMER: Slot = "fresh-sign-in-redirect";

/** The values the fresh sign-in tool is built from. */
export interface FreshSignInOptions {
  readonly auth: Clients["auth"];
  /** The clock, in milliseconds since the epoch. */
  readonly now: () => number;
  /** The confirm prompter, told of every session the tool reads. */
  readonly prompter: ConfirmPrompter;
  /** The timer that closes a held redirect flow's listener after its lifetime. */
  readonly scheduler: Pick<Scheduler, "arm" | "disarm">;
  /** Opens the loopback listener sent with `BeginFreshSignIn`; `openLoopback` when unset. */
  readonly openLoopback?: () => Promise<Loopback>;
}

/** A device-flow fresh sign-in begun and not finished: its provider, handle and challenge, in memory only. */
interface DeviceFlow {
  readonly kind: "device";
  readonly provider: string;
  readonly handle: string;
  /** When the challenge expires, in milliseconds since the epoch, or undefined when not said. */
  readonly expiresAtMs: number | undefined;
  /** The challenge's fields as the tool answers them, without the handle. */
  readonly challenge: JsonObject;
}

/** What a redirect flow's `CompleteFreshSignIn` came to: the session, or the failed result to answer. */
type Outcome =
  | { readonly kind: "opened"; readonly session: Session }
  | { readonly kind: "failed"; readonly result: CallToolResult };

/**
 * A loopback redirect fresh sign-in begun and not finished: its provider, its listener, and once
 * the issuer's redirect has come and `CompleteFreshSignIn` has answered, its outcome, in memory only.
 */
interface RedirectFlow {
  readonly kind: "redirect";
  readonly provider: string;
  readonly loopback: Loopback;
  /** When the listener closes, in milliseconds since the epoch. */
  readonly expiresAtMs: number;
  /** The authorise URL and expiry as the tool answers them. */
  readonly started: JsonObject;
  outcome: Outcome | undefined;
}

/** A fresh sign-in begun and not finished. */
type HeldFlow = DeviceFlow | RedirectFlow;

/** The tool's description. */
const DESCRIPTION = [
  "Opens the signed-in mintswarm session's admin window with a fresh sign-in, through AuthService.BeginFreshSignIn and then AuthService.PollFreshSignIn for the device flow, or a listener on 127.0.0.1 and AuthService.CompleteFreshSignIn for an oidc provider's browser redirect; call it when a confirm prompt names fresh_sign_in, with the provider the prompt carries.",
  "The first call begins it. A device flow answers user_code and verification_url: relay both to the person word for word, for them to enter the code at the URL with the same account.",
  "A browser redirect answers authorise_url and expires_at: give the person the URL to open in a browser on this machine and sign in again there; the issuer sends the browser back to the listener.",
  "Then call fresh_sign_in again to finish: it answers pending until the person has signed in, and opened with the admin window once the plane opens it.",
  "After opened, repeat the call that answered confirm, such as accept_owners with the same commit.",
  "provider names the provider to sign in with afresh: the session's own provider when not set, or the github provider of the session's GitHub link when the prompt names it.",
  "A prompt that carries a host confirmation opens the window on the plane's host, not by this tool.",
].join(" ");

const freshSignInArguments = z.strictObject({
  provider: z
    .string()
    .min(1)
    .optional()
    .describe(
      "The provider the confirm prompt names, such as github; the session's own provider when not set.",
    ),
});

/**
 * The `fresh_sign_in` tool: a first call opens a listener on `127.0.0.1` and begins a fresh sign-in
 * with its URI and the provider named, else the session's own. A device answer closes the listener
 * and holds the flow's handle in memory, and each later call polls with it once, until the plane
 * opens the session's admin window. A redirect answer holds the listener for at most 600 seconds:
 * the issuer's redirect with the flow's `state` sends its code in `CompleteFreshSignIn` at once,
 * and a later call answers pending until then, and then the window or the refusal. Any other
 * answer, or a failed `BeginFreshSignIn`, closes the listener; so does a flow replaced or expired.
 */
export class FreshSignInTool {
  readonly description = DESCRIPTION;
  readonly inputSchema = advertisedSchema(freshSignInArguments);
  private held: HeldFlow | undefined;

  constructor(private readonly options: FreshSignInOptions) {}

  /** Answers one call; throws `ArgumentsError` for arguments it refuses, and a call's failure. */
  async call(args: JsonObject): Promise<CallToolResult> {
    const { provider } = parseArguments(freshSignInArguments, args);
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

  /** Answers `held`'s outcome once `CompleteFreshSignIn` has answered, and pending until then. */
  private redirected(held: RedirectFlow): CallToolResult {
    const outcome = held.outcome;
    if (outcome === undefined) {
      return answer({ state: "pending", ...held.started });
    }
    this.forget(held);
    return outcome.kind === "failed" ? outcome.result : this.opened(outcome.session);
  }

  /** Takes the issuer's redirect of `held`: sends its code in `CompleteFreshSignIn` and keeps the outcome. */
  private async take(held: RedirectFlow, state: string, callback: Callback): Promise<void> {
    if (callback.kind === "error") {
      held.outcome = {
        kind: "failed",
        result: failedResult(
          `the issuer did not authorise the fresh sign-in (${JSON.stringify(callback.error)}); call fresh_sign_in again`,
        ),
      };
      return;
    }
    try {
      const response = await this.options.auth.completeFreshSignIn({
        provider: held.provider,
        redirect: { code: { value: callback.code }, state },
      });
      held.outcome =
        response.session === undefined
          ? {
              kind: "failed",
              result: failedResult(
                "the plane answered the fresh sign-in with no session; call fresh_sign_in again",
              ),
            }
          : { kind: "opened", session: response.session };
    } catch (error) {
      held.outcome = { kind: "failed", result: failedResult(errorLine({ kind: "thrown", error })) };
    }
  }

  /** Tells the prompter of `session` and answers opened with its window. */
  private opened(session: Session): CallToolResult {
    this.options.prompter.observe(session);
    return answer({ state: "opened", admin_window: adminWindowJson(session.adminWindow) });
  }

  /** Polls `held` once. */
  private async poll(held: DeviceFlow): Promise<CallToolResult> {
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
        return this.opened(result.value);
      default:
        return failedResult("the plane answered the poll with no result; call fresh_sign_in again");
    }
  }

  /** Forgets `held`, unless a newer fresh sign-in replaced it, and closes its listener. */
  private forget(held: HeldFlow): void {
    if (held.kind === "redirect") {
      held.loopback.close();
    }
    if (this.held === held) {
      this.held = undefined;
      if (held.kind === "redirect") {
        this.options.scheduler.disarm(REDIRECT_TIMER);
      }
    }
  }

  /** Begins a fresh sign-in with `named`, or with the session's own provider when undefined. */
  private async begin(named: string | undefined): Promise<CallToolResult> {
    const { session } = await this.options.auth.getSession({});
    if (session === undefined) {
      return failedResult("the plane answered GetSession with no session");
    }
    this.options.prompter.observe(session);
    const provider = named ?? session.provider;
    const loopback = await (this.options.openLoopback ?? openLoopback)();
    let held = false;
    try {
      const response = await this.options.auth.beginFreshSignIn({
        provider,
        loopbackRedirectUri: loopback.uri,
      });
      const start = response.start;
      if (start.case === "redirect") {
        const flow = this.hold(provider, loopback, start.value.url);
        if (flow === undefined) {
          return failedResult(
            "the plane's authorise URL carries no state; call fresh_sign_in again",
          );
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
  private hold(provider: string, loopback: Loopback, url: string): RedirectFlow | undefined {
    const state = URL.canParse(url) ? new URL(url).searchParams.get("state") : null;
    if (state === null || state === "") {
      return undefined;
    }
    const expiresAtMs = this.options.now() + LOOPBACK_LIFETIME_MS;
    const flow: RedirectFlow = {
      kind: "redirect",
      provider,
      loopback,
      expiresAtMs,
      started: { authorise_url: url, expires_at: new Date(expiresAtMs).toISOString() },
      outcome: undefined,
    };
    loopback.expect(state, (callback) => {
      void this.take(flow, state, callback);
    });
    this.held = flow;
    this.options.scheduler.arm(REDIRECT_TIMER, LOOPBACK_LIFETIME_MS, () => {
      this.forget(flow);
      return Promise.resolve();
    });
    return flow;
  }

  /** Holds the device flow `start` begins, or refuses another start. */
  private device(provider: string, start: BeginFreshSignInResponse["start"]): CallToolResult {
    if (start.case !== "device") {
      return failedResult(
        "the console MCP signs in afresh only with the device flow or a browser redirect",
      );
    }
    const challenge = start.value;
    const handle = challenge.handle?.value ?? "";
    if (handle === "") {
      return failedResult(
        "the plane began a fresh sign-in without a handle; call fresh_sign_in again",
      );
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
}
