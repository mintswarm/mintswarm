import { Code, ConnectError } from "@connectrpc/connect";
import { ErrorInfoSchema } from "@gen/google/rpc/error_details_pb";
import { ActionRefusalSchema } from "@gen/mintswarm/auth/v1/availability_pb";
import type { CallToolResult } from "@modelcontextprotocol/sdk/types.js";

/** The `ErrorInfo` domain of the Control API's errors. */
export const ERROR_DOMAIN = "mintswarm.dev";

/** A failed tool call, before it is put on one line. */
export type Failure =
  | { readonly kind: "arguments"; readonly message: string }
  | { readonly kind: "unknown-tool"; readonly name: string }
  | { readonly kind: "thrown"; readonly error: unknown };

/** Returns `text` on one line: every run of line breaks becomes one space. */
function oneLine(text: string): string {
  return text.replace(/[\r\n]+/g, " ");
}

/** The gRPC names of the sixteen non-OK status codes, by Connect code. */
const CODE_NAMES: Readonly<Record<Code, string>> = {
  [Code.Canceled]: "CANCELLED",
  [Code.Unknown]: "UNKNOWN",
  [Code.InvalidArgument]: "INVALID_ARGUMENT",
  [Code.DeadlineExceeded]: "DEADLINE_EXCEEDED",
  [Code.NotFound]: "NOT_FOUND",
  [Code.AlreadyExists]: "ALREADY_EXISTS",
  [Code.PermissionDenied]: "PERMISSION_DENIED",
  [Code.ResourceExhausted]: "RESOURCE_EXHAUSTED",
  [Code.FailedPrecondition]: "FAILED_PRECONDITION",
  [Code.Aborted]: "ABORTED",
  [Code.OutOfRange]: "OUT_OF_RANGE",
  [Code.Unimplemented]: "UNIMPLEMENTED",
  [Code.Internal]: "INTERNAL",
  [Code.Unavailable]: "UNAVAILABLE",
  [Code.DataLoss]: "DATA_LOSS",
  [Code.Unauthenticated]: "UNAUTHENTICATED",
};

/** The gRPC name of a Connect code, such as `FAILED_PRECONDITION` or `CANCELLED`. */
export function codeName(code: Code): string {
  return CODE_NAMES[code];
}

/** Whether `error` is the plane, or the way to it, being unavailable. */
export function isUnavailable(error: unknown): boolean {
  return ConnectError.from(error).code === Code.Unavailable;
}

/** The reason of the first `ErrorInfo` in the Control API's domain that `error` carries. */
function reason(error: ConnectError): string | undefined {
  return error.findDetails(ErrorInfoSchema).find((info) => info.domain === ERROR_DOMAIN)?.reason;
}

/** A refusal's fields: the gRPC code's name, the plane's reason when it sent one, and the message. */
export interface Refusal {
  readonly code: string;
  readonly reason?: string;
  readonly message: string;
}

/**
 * The refusal a thrown value carries: its code's name and message, with the reason of a status the
 * plane sent; a failure of the call itself, or a status with no reason, has none.
 */
export function refusalOf(error: unknown): Refusal {
  const connectError = ConnectError.from(error);
  const code = codeName(connectError.code);
  const found = connectError.isWireError ? reason(connectError) : undefined;
  return found === undefined
    ? { code, message: connectError.rawMessage }
    : { code, reason: found, message: connectError.rawMessage };
}

/** The `ErrorInfo` reason of a refused write, which carries an `ActionRefusal` detail. */
export const ACTION_REFUSED = "ACTION_REFUSED";

/**
 * The fallback URL of a refused write: the `url` of the first `ActionRefusal` detail of a
 * `PERMISSION_DENIED` status the plane sent with the reason `ACTION_REFUSED`, when it is not
 * empty; undefined for any other thrown value.
 */
export function fallbackUrl(error: unknown): string | undefined {
  const connectError = ConnectError.from(error);
  if (
    !connectError.isWireError ||
    connectError.code !== Code.PermissionDenied ||
    reason(connectError) !== ACTION_REFUSED
  ) {
    return undefined;
  }
  const url = connectError.findDetails(ActionRefusalSchema)[0]?.url ?? "";
  return url === "" ? undefined : url;
}

/** The `ErrorInfo` metadata key that names a refusal's state, and its value for `confirm`. */
const STATE_KEY = "state";
const STATE_CONFIRM = "confirm";

/**
 * Whether `error` is a `confirm` refusal: a `PERMISSION_DENIED` status the plane sent whose
 * `ErrorInfo` in the Control API's domain has the reason `ACTION_REFUSED` and the metadata `state`
 * `confirm`, the session's admin window being closed.
 */
export function isConfirmRefusal(error: unknown): boolean {
  const connectError = ConnectError.from(error);
  if (!connectError.isWireError || connectError.code !== Code.PermissionDenied) {
    return false;
  }
  const info = connectError
    .findDetails(ErrorInfoSchema)
    .find((found) => found.domain === ERROR_DOMAIN);
  return info?.reason === ACTION_REFUSED && info.metadata[STATE_KEY] === STATE_CONFIRM;
}

/** What a result says when the plane refused the call's session: an `UNAUTHENTICATED` failure. */
export const LOGIN_HINT = "log in again with the login tool";

/**
 * The line for a thrown value: `CODE: REASON: message` for a status the plane sent, with the
 * reason left out when it carries none, and `CODE: message` for a failure of the call itself. An
 * `UNAUTHENTICATED` line ends with `; ` and `LOGIN_HINT`, and a refused write's with
 * `; fallback URL ` and its `fallbackUrl`.
 */
function thrownLine(error: unknown): string {
  const { code, reason: found, message } = refusalOf(error);
  const line = found === undefined ? `${code}: ${message}` : `${code}: ${found}: ${message}`;
  if (ConnectError.from(error).code === Code.Unauthenticated) {
    return `${line}; ${LOGIN_HINT}`;
  }
  const url = fallbackUrl(error);
  return url === undefined ? line : `${line}; fallback URL ${url}`;
}

/** A failed result: one `isError` text block. */
export function failedResult(line: string): CallToolResult {
  return { content: [{ type: "text", text: line }], isError: true };
}

/** The one line a failed tool call answers with, as its `isError` result's text. */
export function errorLine(failure: Failure): string {
  switch (failure.kind) {
    case "arguments":
      return oneLine(`invalid argument: ${failure.message}`);
    case "unknown-tool":
      return oneLine(`unknown tool: ${failure.name}`);
    case "thrown":
      return oneLine(thrownLine(failure.error));
    default: {
      const unreachable: never = failure;
      throw new Error(`Unhandled: ${String(unreachable)}`);
    }
  }
}
