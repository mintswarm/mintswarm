import { createClient, type Client, type Interceptor, type Transport } from "@connectrpc/connect";
import { createGrpcTransport } from "@connectrpc/connect-node";
import { ControlService } from "@gen/mintswarm/control/v1/control_pb";
import { IntakeService } from "@gen/mintswarm/control/v1/intake_pb";
import { ObserveService } from "@gen/mintswarm/control/v1/observe_pb";
import { WatchService } from "@gen/mintswarm/watch/v1/watch_pb";

/** The header naming the client to the plane, and its value. */
const CLIENT_HEADER = "x-mintswarm-client";
const CLIENT_NAME = "console-mcp";

/** The Control API's three clients and the watch's, over one transport. */
export interface Clients {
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

/** The gRPC transport to `url`, naming the console MCP; neither it nor any call sets a deadline. */
function transport(url: URL): Transport {
  return createGrpcTransport({ baseUrl: url.href, interceptors: [nameClient] });
}

/**
 * The `ObserveService`, `ControlService`, `IntakeService` and `WatchService` clients, over one gRPC
 * transport to `url`.
 */
export function createClients(url: URL): Clients {
  const shared = transport(url);
  return {
    observe: createClient(ObserveService, shared),
    control: createClient(ControlService, shared),
    intake: createClient(IntakeService, shared),
    watch: createClient(WatchService, shared),
  };
}
