import {
  observeClient,
  type ObserveClient,
  type QueryValue,
} from "@gen/openapi/mintswarm.control.v1.client";

const ERROR_INFO_TYPE = "type.googleapis.com/google.rpc.ErrorInfo";

/** Where the API listener is, and how to call it. */
export interface ClientOptions {
  /** The API listener's origin, such as `http://127.0.0.1:8788`; empty for the page's own. */
  readonly baseUrl: string;
  /** The `fetch` to call; the global one by default. */
  readonly fetch?: typeof globalThis.fetch;
  /** Sent as `x-mintswarm-client`, the client the plane's action record names. */
  readonly clientName?: string;
}

/** What the client reads of a `google.rpc.Status`; a field the body lacks is undefined. */
export interface StatusFields {
  /** The numeric gRPC code, such as 5 for `NOT_FOUND`. */
  readonly code: number | undefined;
  readonly message: string | undefined;
  /** The `reason` of the `ErrorInfo` detail, such as `ITEM_NOT_FOUND`. */
  readonly reason: string | undefined;
  /** The `state` key of the `ErrorInfo` detail's `metadata`, such as `confirm`. */
  readonly state?: string | undefined;
}

/** An answer outside `2xx`. */
export class ControlApiError extends Error {
  override readonly name = "ControlApiError";
  /** The HTTP status. */
  readonly status: number;
  /** The numeric gRPC code; undefined when the body is no `google.rpc.Status`. */
  readonly code: number | undefined;
  /** The stable upper-case name of the error, when the body carries one. */
  readonly reason: string | undefined;
  /** The refusal's state, the `state` key of the `ErrorInfo` metadata, when the body carries one. */
  readonly state: string | undefined;

  constructor(status: number, fields: StatusFields) {
    super(fields.message ?? `HTTP status ${String(status)}`);
    this.status = status;
    this.code = fields.code;
    this.reason = fields.reason;
    this.state = fields.state;
  }
}

/** Narrows `value` to an object whose fields are still unknown. */
export function isRecord(value: unknown): value is Readonly<Record<string, unknown>> {
  return typeof value === "object" && value !== null;
}

/** Reads `value` as a `google.rpc.Status` in JSON. */
export function readStatus(value: unknown): StatusFields {
  const status = isRecord(value) ? value : {};
  const { code, message, details } = status;
  const info: unknown = Array.isArray(details)
    ? details.find((detail: unknown) => isRecord(detail) && detail["@type"] === ERROR_INFO_TYPE)
    : undefined;
  const reason = isRecord(info) ? info["reason"] : undefined;
  const metadata = isRecord(info) ? info["metadata"] : undefined;
  const state = isRecord(metadata) ? metadata["state"] : undefined;
  return {
    code: typeof code === "number" ? code : undefined,
    message: typeof message === "string" ? message : undefined,
    reason: typeof reason === "string" ? reason : undefined,
    state: typeof state === "string" ? state : undefined,
  };
}

/** The header every state-changing request sends, since a cross-site form cannot. */
export const CSRF_HEADER = "x-mintswarm-csrf";

/** The methods that change no state, which send no {@link CSRF_HEADER}. */
const SAFE_METHODS: ReadonlySet<string> = new Set(["GET", "HEAD", "OPTIONS"]);

/** One request of {@link openRequest}. */
export interface RequestSpec {
  /** The HTTP method, upper case. */
  readonly method: string;
  /** The path under the base URL, already escaped. */
  readonly path: string;
  /** The query parameters; an undefined value is left out, an array repeats its name. */
  readonly query?: Readonly<Record<string, QueryValue>>;
  /** The media type to accept. */
  readonly accept: string;
  /** The request body, sent as JSON; none when undefined. */
  readonly body?: unknown;
  readonly signal?: AbortSignal | undefined;
}

/**
 * Sends `spec` and gives the `2xx` answer; any other answer throws a {@link ControlApiError}.
 *
 * Every request is sent with `credentials: "include"`, so the browser adds the edge's session
 * cookie, and every method that changes state carries {@link CSRF_HEADER}. A request with a `body`
 * sends it as JSON with `content-type: application/json`. No request carries an `authorization`
 * header: web code never holds a session token.
 */
export async function openRequest(
  { baseUrl, fetch = globalThis.fetch, clientName }: ClientOptions,
  { method, path, query = {}, accept, body, signal }: RequestSpec,
): Promise<Response> {
  const search = new URLSearchParams();
  for (const [key, value] of Object.entries(query)) {
    if (value === undefined) {
      continue;
    }
    for (const element of typeof value === "object" ? value : [value]) {
      search.append(key, String(element));
    }
  }
  const suffix = search.size > 0 ? `?${search.toString()}` : "";
  const headers: Record<string, string> = { accept };
  if (!SAFE_METHODS.has(method)) {
    headers[CSRF_HEADER] = "1";
  }
  if (clientName !== undefined) {
    headers["x-mintswarm-client"] = clientName;
  }
  if (body !== undefined) {
    headers["content-type"] = "application/json";
  }
  const response = await fetch(`${baseUrl}${path}${suffix}`, {
    method,
    headers,
    credentials: "include",
    ...(body === undefined ? {} : { body: JSON.stringify(body) }),
    ...(signal === undefined ? {} : { signal }),
  });
  if (!response.ok) {
    // A proxy in between may answer with a body that is not JSON.
    const answer: unknown = await response.json().catch(() => undefined);
    throw new ControlApiError(response.status, readStatus(answer));
  }
  return response;
}

/**
 * Sends `GET path` with `query`, accepting `accept`, and gives the `2xx` answer. Any other answer
 * throws a {@link ControlApiError}.
 */
export async function openGet(
  options: ClientOptions,
  path: string,
  query: Readonly<Record<string, QueryValue>>,
  accept: string,
  signal?: AbortSignal,
): Promise<Response> {
  return openRequest(options, { method: "GET", path, query, accept, signal });
}

/** The typed `ObserveService` reads of the Control API, one function for each route. */
export function createClient(options: ClientOptions): ObserveClient {
  return observeClient(async (path, query) => {
    const response = await openGet(options, path, query, "application/json");
    const body: unknown = await response.json();
    return body;
  });
}
