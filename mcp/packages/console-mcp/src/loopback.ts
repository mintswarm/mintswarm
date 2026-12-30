import { createServer, type IncomingMessage, type ServerResponse } from "node:http";
import type { AddressInfo } from "node:net";

/**
 * How long a listener waits for the issuer's redirect: a loopback pre-session's lifetime. Its
 * owner closes it then, on the scheduler.
 */
export const LOOPBACK_LIFETIME_MS = 600_000;

/** The path the issuer redirects to. */
const CALLBACK_PATH = "/callback";

/** What the issuer's redirect brought back with the flow's `state`. */
export type Callback =
  | { readonly kind: "code"; readonly code: string }
  | { readonly kind: "error"; readonly error: string };

/**
 * A listener on `127.0.0.1` for an oidc login's redirect (RFC 8252). Another path is answered
 * 404 and a `state` other than the flow's 400, both ignored; the first `code` or `error` with the
 * flow's `state` gets a short page, goes to the taker, and closes the listener.
 */
export interface Loopback {
  /** The redirect URI: `http://127.0.0.1:<port>/callback`. */
  readonly uri: string;
  /** Takes the first callback with `state` to `take`; until then every callback is refused. */
  expect(state: string, take: (callback: Callback) => void): void;
  /** Closes the listener and every connection it holds; a second call does nothing. */
  close(): void;
}

/** A short plain-text answer with `status`. */
function respond(response: ServerResponse, status: number, body: string, then?: () => void): void {
  response.writeHead(status, {
    "content-type": "text/plain; charset=utf-8",
    "cache-control": "no-store",
    connection: "close",
  });
  response.end(body, then);
}

/** Opens a listener on `127.0.0.1` at a port the system picks; it does not keep the process alive. */
export async function openLoopback(): Promise<Loopback> {
  let expected: { state: string; take: (callback: Callback) => void } | undefined;
  let closed = false;
  const server = createServer((request: IncomingMessage, response: ServerResponse) => {
    const url = new URL(request.url ?? "/", "http://127.0.0.1");
    if (request.method !== "GET" || url.pathname !== CALLBACK_PATH) {
      respond(response, 404, "Not found.");
      return;
    }
    const wanted = expected;
    if (closed || wanted?.state !== url.searchParams.get("state")) {
      respond(response, 400, "This redirect is not this sign-in's.");
      return;
    }
    const error = url.searchParams.get("error");
    const code = url.searchParams.get("code");
    let callback: Callback;
    let page: string;
    if (error !== null) {
      callback = { kind: "error", error };
      page = "The sign-in was refused. You can close this page.";
    } else if (code !== null && code !== "") {
      callback = { kind: "code", code };
      page = "Signed in to mintswarm. You can close this page.";
    } else {
      respond(response, 400, "This redirect carries no code.");
      return;
    }
    expected = undefined;
    respond(response, 200, page, close);
    wanted.take(callback);
  });
  function close(): void {
    if (closed) {
      return;
    }
    closed = true;
    expected = undefined;
    server.close();
    server.closeAllConnections();
  }
  await new Promise<void>((resolve, reject) => {
    server.once("error", reject);
    server.listen(0, "127.0.0.1", () => {
      server.off("error", reject);
      resolve();
    });
  });
  server.unref();
  const { port } = server.address() as AddressInfo;
  return {
    uri: `http://127.0.0.1:${String(port)}${CALLBACK_PATH}`,
    expect(state, take) {
      if (!closed) {
        expected = { state, take };
      }
    },
    close,
  };
}
