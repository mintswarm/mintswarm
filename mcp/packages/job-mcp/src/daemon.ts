import { connect } from "node:net";
import { createClient, type Client, type Interceptor } from "@connectrpc/connect";
import { createGrpcTransport, Http2SessionManager } from "@connectrpc/connect-node";
import { JobToolsService } from "@gen/mintswarm/runner/local/v1/job_tools_pb";
import { errorLine } from "./errors.js";

/** The job and the step a job MCP is bound to, from its launch flags. */
export interface Binding {
  readonly job: string;
  readonly step: string;
}

/** The outcome of one call to the daemon: its value, or the one line its failure gives. */
export type DaemonOutcome<T> =
  { readonly ok: true; readonly value: T } | { readonly ok: false; readonly line: string };

/** Adds the binding metadata to every request the client sends. */
function bindingHeaders(binding: Binding): Interceptor {
  return (next) => async (request) => {
    request.header.set("x-mintswarm-job", binding.job);
    request.header.set("x-mintswarm-step", binding.step);
    return next(request);
  };
}

/**
 * Calls the daemon at `socket` over a connection of its own, which is closed when the call ends.
 * A bound call carries `binding` as metadata; a null binding makes an unbound call, which carries
 * none. A failure is mapped to its line with the error recorded on the socket, which tells a
 * daemon that is not running from one that answered.
 */
export async function callDaemon<T>(
  binding: Binding | null,
  socket: string,
  call: (client: Client<typeof JobToolsService>) => Promise<T>,
): Promise<DaemonOutcome<T>> {
  let socketError: Error | undefined;
  // The authority is only the :authority of the requests; createConnection opens the socket.
  const session = new Http2SessionManager("http://localhost", undefined, {
    createConnection: () => {
      const connection = connect(socket);
      connection.on("error", (error) => {
        socketError ??= error;
      });
      return connection;
    },
  });
  try {
    const client = createClient(
      JobToolsService,
      createGrpcTransport({
        baseUrl: "http://localhost",
        sessionManager: session,
        interceptors: binding === null ? [] : [bindingHeaders(binding)],
      }),
    );
    return { ok: true, value: await call(client) };
  } catch (error) {
    return { ok: false, line: errorLine({ kind: "thrown", error, socketError }) };
  } finally {
    session.abort();
  }
}
