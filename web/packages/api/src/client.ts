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

  constructor(status: number, fields: StatusFields) {
    super(fields.message ?? `HTTP status ${String(status)}`);
    this.status = status;
    this.code = fields.code;
    this.reason = fields.reason;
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
  return {
    code: typeof code === "number" ? code : undefined,
    message: typeof message === "string" ? message : undefined,
    reason: typeof reason === "string" ? reason : undefined,
  };
}

/**
 * Sends `GET path` with `query`, accepting `accept`, and gives the `2xx` answer. Any other answer
 * throws a {@link ControlApiError}.
 */
export async function openGet(
  { baseUrl, fetch = globalThis.fetch, clientName }: ClientOptions,
  path: string,
  query: Readonly<Record<string, QueryValue>>,
  accept: string,
  signal?: AbortSignal,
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
  if (clientName !== undefined) {
    headers["x-mintswarm-client"] = clientName;
  }
  const response = await fetch(`${baseUrl}${path}${suffix}`, {
    headers,
    ...(signal === undefined ? {} : { signal }),
  });
  if (!response.ok) {
    // A proxy in between may answer with a body that is not JSON.
    const body: unknown = await response.json().catch(() => undefined);
    throw new ControlApiError(response.status, readStatus(body));
  }
  return response;
}

/** The typed `ObserveService` reads of the Control API, one function for each route. */
export function createClient(options: ClientOptions): ObserveClient {
  return observeClient(async (path, query) => {
    const response = await openGet(options, path, query, "application/json");
    const body: unknown = await response.json();
    return body;
  });
}
