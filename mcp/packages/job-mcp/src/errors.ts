import { Code, ConnectError } from "@connectrpc/connect";
import { MemoryRefusalReason } from "@gen/mintswarm/runner/local/v1/job_tools_pb";

/** One issue found in a tool's arguments: where it is and what is wrong. */
export interface ArgumentIssue {
  readonly path: readonly PropertyKey[];
  readonly message: string;
}

/** A failed tool call, before it is put on one line. */
export type Failure =
  | { readonly kind: "refused"; readonly reason: MemoryRefusalReason; readonly detail: string }
  | { readonly kind: "arguments"; readonly issues: readonly ArgumentIssue[] }
  | { readonly kind: "unknown-tool"; readonly name: string }
  | { readonly kind: "thrown"; readonly error: unknown; readonly socketError: Error | undefined };

/** The socket error codes that mean nothing is listening at the socket's path. */
const NOT_RUNNING_CODES: ReadonlySet<string> = new Set(["ENOENT", "ECONNREFUSED", "ENOTSOCK"]);

/** Returns `text` on one line: every run of line breaks becomes one space. */
function oneLine(text: string): string {
  return text.replace(/[\r\n]+/g, " ");
}

/** The gRPC name of a Connect code, such as `FAILED_PRECONDITION`. */
function codeName(code: Code): string {
  return Code[code].replace(/(?<=[a-z])(?=[A-Z])/g, "_").toUpperCase();
}

/** The `code` of a Node system error, such as `ENOENT`, if it has one. */
function systemCode(error: Error | undefined): string | undefined {
  if (error === undefined || !("code" in error) || typeof error.code !== "string") {
    return undefined;
  }
  return error.code;
}

/** One issue as `<field path>: <message>`, or the message alone for the arguments as a whole. */
function issueText(issue: ArgumentIssue): string {
  const path = issue.path.map((key) => String(key)).join(".");
  return path === "" ? issue.message : `${path}: ${issue.message}`;
}

/** The line for a thrown value, told apart by whether the daemon sent the status. */
function thrownLine(error: unknown, socketError: Error | undefined): string {
  const connectError = ConnectError.from(error);
  if (connectError.isWireError) {
    const message = connectError.rawMessage;
    switch (connectError.code) {
      case Code.InvalidArgument:
        return `invalid argument: ${message}`;
      case Code.FailedPrecondition:
        return `this job or step is not bound; the session must run tool job-agent: ${message}`;
      case Code.Unavailable:
        return `the runner is not connected to the plane: ${message}`;
      default:
        return `the runner failed: ${codeName(connectError.code)}: ${message}`;
    }
  }
  const socketCode = systemCode(socketError);
  if (socketError !== undefined && socketCode !== undefined && NOT_RUNNING_CODES.has(socketCode)) {
    return `the runner is not running: ${socketError.message}`;
  }
  if (socketError !== undefined) {
    return `the runner failed: ${socketCode ?? codeName(connectError.code)}: ${socketError.message}`;
  }
  return `the runner failed: ${codeName(connectError.code)}: ${connectError.rawMessage}`;
}

/** The one line a failed tool call answers with, as its `isError` result's text. */
export function errorLine(failure: Failure): string {
  switch (failure.kind) {
    case "refused": {
      const reason = (MemoryRefusalReason[failure.reason] as string | undefined) ?? "UNSPECIFIED";
      return oneLine(`refused: ${reason.toLowerCase()}: ${failure.detail}`);
    }
    case "arguments":
      return oneLine(`invalid argument: ${failure.issues.map(issueText).join("; ")}`);
    case "unknown-tool":
      return oneLine(`unknown tool: ${failure.name}`);
    case "thrown":
      return oneLine(thrownLine(failure.error, failure.socketError));
    default: {
      const unreachable: never = failure;
      throw new Error(`Unhandled: ${String(unreachable)}`);
    }
  }
}
