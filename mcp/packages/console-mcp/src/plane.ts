import {
  Code,
  ConnectError,
  createClient,
  type Client,
  type Interceptor,
  type Transport,
} from "@connectrpc/connect";
import { createGrpcTransport } from "@connectrpc/connect-node";
import { AuthService } from "@gen/mintswarm/auth/v1/auth_pb";
import { ControlService } from "@gen/mintswarm/control/v1/control_pb";
import { IntakeService } from "@gen/mintswarm/control/v1/intake_pb";
import { ObserveService } from "@gen/mintswarm/control/v1/observe_pb";
import { WatchService } from "@gen/mintswarm/watch/v1/watch_pb";
import type { TokenStore } from "./token-store.js";

/** The header naming the client to the plane, and its value. */
const CLIENT_HEADER = "x-mintswarm-client";
const CLIENT_NAME = "console-mcp";

/** The Control API's three clients, the watch's and the `AuthService` client, over one transport. */
export interface Clients {
  readonly auth: Client<typeof AuthService>;
  readonly observe: Client<typeof ObserveService>;
  readonly control: Client<typeof ControlService>;
  readonly intake: Client<typeof IntakeService>;
  readonly watch: Client<typeof WatchService>;
}

/**
 * The plane's address read from `value`, the value of `MSW_PLANE_URL`, or null when it counts as
 * unset: absent or empty, holding a `${` left by an unexpanded placeholder, or not an absolute
 * http(s) URL with a host.
 */
export function planeUrl(value: string | undefined): URL | null {
  if (value === undefined || value === "" || value.includes("${")) {
    return null;
  }
  let url: URL;
  try {
    url = new URL(value);
  } catch {
    return null;
  }
  if ((url.protocol !== "http:" && url.protocol !== "https:") || url.hostname === "") {
    return null;
  }
  return url;
}

/** Sets the header naming the console MCP on every call. */
const nameClient: Interceptor = (next) => (request) => {
  request.header.set(CLIENT_HEADER, CLIENT_NAME);
  return next(request);
};

/** The values a `SignIn` is built from. */
export interface SignInOptions {
  readonly store: TokenStore;
  /** The plane's origin, the store's key. */
  readonly origin: string;
  /** Writes one stderr line. */
  readonly warn: (line: string) => void;
}

/**
 * The console MCP's mintswarm session token: the current one, sent as a Bearer header, and the
 * store it is kept in under the plane's origin. No method puts the token in a `warn` line.
 */
export class SignIn {
  private current: string | undefined;

  constructor(private readonly options: SignInOptions) {}

  /** The current token, or undefined when signed out. */
  token(): string | undefined {
    return this.current;
  }

  /**
   * Takes a granted `token`: sets it current, then writes it to the store, and answers whether the
   * store kept it. A failed write is one stderr line, and the token lasts only for this process.
   */
  async adopt(token: string): Promise<boolean> {
    this.current = token;
    try {
      await this.options.store.write(this.options.origin, token);
      return true;
    } catch (error) {
      this.warn(
        "the session token could not be stored, so the session lasts only while this process runs",
        error,
      );
      return false;
    }
  }

  /** Takes `token`, read back from the store, as current; writes nothing. */
  use(token: string): void {
    this.current = token;
  }

  /**
   * Answers the plane's refusal of a call that carried `sent`, or no token when undefined:
   *
   * - `sent` is still current: clears it, removes it from the store where it is still stored, and
   *   reads the store once;
   * - `sent` was replaced or cleared since: only removes it from the store where it is still stored;
   * - nothing was sent and nothing is current: reads the store once;
   * - nothing was sent and a token is current now: does nothing.
   *
   * After a read, a found token is used only if it differs from `sent` and no token became current
   * while the store was read; nothing is ever written back. Every failure is one stderr line.
   */
  async refused(sent: string | undefined): Promise<void> {
    const current = this.current;
    if (sent !== undefined) {
      const wasCurrent = sent === current;
      if (wasCurrent) {
        this.current = undefined;
      }
      try {
        await this.options.store.removeIf(this.options.origin, sent);
      } catch (error) {
        this.warn("a refused session token could not be removed from the store", error);
      }
      if (wasCurrent) {
        await this.pickUp(sent);
      }
    } else if (current === undefined) {
      await this.pickUp(undefined);
    }
  }

  /** Reads the store once, and uses what it holds unless it is `sent` or a token is current. */
  private async pickUp(sent: string | undefined): Promise<void> {
    let found: string | undefined;
    try {
      found = await this.options.store.read(this.options.origin);
    } catch (error) {
      this.warn("the session token store could not be read", error);
      return;
    }
    if (found !== undefined && found !== sent && this.current === undefined) {
      this.current = found;
    }
  }

  /** Writes `line` and the message of `error`, which never holds a token, as one stderr line. */
  private warn(line: string, error: unknown): void {
    const message = error instanceof Error ? error.message : "failed";
    this.options.warn(`console-mcp: ${line}: ${message}`);
  }
}

/**
 * Sets `authorization: Bearer <token>` while `signIn` holds a token, and no header otherwise. On
 * an `UNAUTHENTICATED` failure it awaits `signIn.refused` with the token the call carried, then
 * rethrows the failure.
 */
function bearer(signIn: SignIn): Interceptor {
  return (next) => async (request) => {
    const sent = signIn.token();
    if (sent !== undefined) {
      request.header.set("authorization", `Bearer ${sent}`);
    }
    try {
      return await next(request);
    } catch (error) {
      if (ConnectError.from(error).code === Code.Unauthenticated) {
        await signIn.refused(sent);
      }
      throw error;
    }
  };
}

/**
 * The gRPC transport to `url`, naming the console MCP with `nameClient` and carrying `signIn`'s
 * session with `bearer`; neither it nor any call sets a deadline.
 */
function transport(url: URL, signIn: SignIn): Transport {
  return createGrpcTransport({ baseUrl: url.href, interceptors: [nameClient, bearer(signIn)] });
}

/**
 * The `ObserveService`, `ControlService`, `IntakeService`, `WatchService` and `AuthService`
 * clients, over one gRPC transport to `url` that carries `signIn`'s session.
 */
export function createClients(url: URL, signIn: SignIn): Clients {
  const shared = transport(url, signIn);
  return {
    auth: createClient(AuthService, shared),
    observe: createClient(ObserveService, shared),
    control: createClient(ControlService, shared),
    intake: createClient(IntakeService, shared),
    watch: createClient(WatchService, shared),
  };
}
