// The session listener's reading of the runner daemon: the runner's state and the project's
// facts, over the daemon's job tools socket with the session MCP's own client. The socket is
// named relative to the checkout root, the listener's working directory, so its address stays
// within the Unix socket path limit at any depth.
import { toJson } from "@bufbuild/protobuf";
import { callDaemon } from "@mintswarm/job-mcp/daemon";
import {
  ProjectFactsResponseSchema,
  StatusResponseSchema,
  type ProjectFactsResponseJson,
  type StatusResponseJson,
} from "@gen/mintswarm/runner/local/v1/job_tools_pb";

/**
 * The runner daemon's job tools socket, relative to the checkout root: the runner's
 * `run/tools.sock` under the runner directory `build/runner`.
 */
export const RUNNER_SOCKET = "build/runner/run/tools.sock";

/** How long each call to the daemon may take, in milliseconds. */
export const RUNNER_TIMEOUT_MS = 2_000;

/** What one reading came to: the runner's state and the facts, or the one line of its failure. */
export type RunnerReading =
  | {
      readonly ok: true;
      readonly runner: StatusResponseJson;
      readonly facts: ProjectFactsResponseJson;
    }
  | {
      readonly ok: false;
      /** The runner's state, when `Status` answered before `ProjectFacts` failed. */
      readonly runner?: StatusResponseJson;
      readonly message: string;
    };

/** Reads the runner's state, then the project's facts, from the daemon at `socket`. */
export async function readRunner(socket: string): Promise<RunnerReading> {
  const status = await callDaemon(null, socket, (client) =>
    client.status({}, { timeoutMs: RUNNER_TIMEOUT_MS }),
  );
  if (!status.ok) {
    return { ok: false, message: status.line };
  }
  const runner = toJson(StatusResponseSchema, status.value);
  const facts = await callDaemon(null, socket, (client) =>
    client.projectFacts({}, { timeoutMs: RUNNER_TIMEOUT_MS }),
  );
  if (!facts.ok) {
    return { ok: false, runner, message: facts.line };
  }
  return { ok: true, runner, facts: toJson(ProjectFactsResponseSchema, facts.value) };
}
