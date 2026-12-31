import type { JsonObject, JsonValue } from "@bufbuild/protobuf";
import { timestampMs } from "@bufbuild/protobuf/wkt";
import { ProviderKind, type AdminWindow, type Session } from "@gen/mintswarm/auth/v1/auth_pb";
import { ActionKind, ActionKindSchema } from "@gen/mintswarm/auth/v1/availability_pb";
import { errorLine } from "./errors.js";
import { timeJson } from "./login.js";
import type { Clients } from "./plane.js";

/** The name of the tool a `github` session's confirm prompt names. */
export const FRESH_SIGN_IN = "fresh_sign_in";

/** The host command a host confirmation's code is entered with, before the code. */
const HOST_COMMAND = "mintswarm-server confirm";

/** The proto name of `action`, such as `ACTION_KIND_ACCEPT_OWNERS`. */
export function actionName(action: ActionKind): string {
  const number: number = action;
  return ActionKindSchema.values.find((value) => value.number === number)?.name ?? String(action);
}

/**
 * The admin window as the tools answer it: `{ "open": false }` when it is closed or unset, and
 * `{ "open": true, "closes_at" }` when it is open, with `purpose` only when a host confirmation
 * opened it for one.
 */
export function adminWindowJson(window: AdminWindow | undefined): JsonObject {
  if (!window?.open) {
    return { open: false };
  }
  const open: JsonObject = { open: true, closes_at: timeJson(window.closesAt) };
  return window.purpose === ActionKind.UNSPECIFIED
    ? open
    : { ...open, purpose: actionName(window.purpose) };
}

/** The values the prompter is built from. */
export interface ConfirmOptions {
  readonly auth: Clients["auth"];
  /** The clock, in milliseconds since the epoch. */
  readonly now: () => number;
}

/** A host confirmation's code, held until it expires. */
interface HeldCode {
  readonly code: string;
  /** When it expires, in milliseconds since the epoch. */
  readonly expiresAtMs: number;
  /** The code's expiry as the prompt answers it, RFC 3339 text, or null when not said. */
  readonly expiresAt: JsonValue;
}

/**
 * The prompt of a `confirm` state, chosen by the kind of the session's provider: a `github`
 * session's names the `fresh_sign_in` tool, and any other's carries a host confirmation's code
 * and the host command. It holds at most one session's codes, the session `id` it last read and,
 * for that id, the unexpired code per purpose, in process memory only.
 */
export class ConfirmPrompter {
  /** The session `id` the held codes are of, or undefined before any read. */
  private sessionId: string | undefined;
  private readonly codes = new Map<ActionKind, HeldCode>();

  constructor(private readonly options: ConfirmOptions) {}

  /**
   * Takes a `GetSession` read: a session `id` other than the held one drops every held code and
   * holds the new id, and an open window forgets the codes it covers, its purpose's or, open with
   * no purpose, every one, since a window that is open has spent its code.
   */
  observe(session: Session): void {
    if (session.id !== this.sessionId) {
      this.codes.clear();
      this.sessionId = session.id;
      return;
    }
    const window = session.adminWindow;
    if (!window?.open) {
      return;
    }
    if (window.purpose === ActionKind.UNSPECIFIED) {
      this.codes.clear();
    } else {
      this.codes.delete(window.purpose);
    }
  }

  /**
   * The prompt for `action`, after one `GetSession` and one `ListProviders`: `fresh_sign_in` on a
   * `github` provider, else a host confirmation, its code held or from one `BeginHostConfirm`,
   * and `unavailable` with the error line when a call fails.
   */
  async prompt(action: ActionKind): Promise<JsonObject> {
    try {
      const { session } = await this.options.auth.getSession({});
      if (session === undefined) {
        return { kind: "unavailable", error: "the plane answered GetSession with no session" };
      }
      this.observe(session);
      const { providers } = await this.options.auth.listProviders({});
      const provider = providers.find((listed) => listed.id === session.provider);
      if (provider?.kind === ProviderKind.GITHUB) {
        return { kind: "fresh_sign_in", tool: FRESH_SIGN_IN, provider: session.provider };
      }
      const held = await this.code(session.id, action);
      return {
        kind: "host_confirmation",
        purpose: actionName(action),
        code: held.code,
        expires_at: held.expiresAt,
        command: `${HOST_COMMAND} ${held.code}`,
      };
    } catch (error) {
      return { kind: "unavailable", error: errorLine({ kind: "thrown", error }) };
    }
  }

  /**
   * The held unexpired code for `action`, else one from `BeginHostConfirm`, held under `sessionId`
   * while that is still the held id and the answer says when it expires.
   */
  private async code(sessionId: string, action: ActionKind): Promise<HeldCode> {
    const held = this.codes.get(action);
    if (held !== undefined && this.options.now() < held.expiresAtMs) {
      return held;
    }
    this.codes.delete(action);
    const response = await this.options.auth.beginHostConfirm({ purpose: action });
    const expiresAt = response.expiresAt;
    const minted: HeldCode = {
      code: response.code,
      expiresAtMs: expiresAt === undefined ? 0 : timestampMs(expiresAt),
      expiresAt: timeJson(expiresAt),
    };
    if (expiresAt !== undefined && this.sessionId === sessionId) {
      this.codes.set(action, minted);
    }
    return minted;
  }
}
