import { createClient, type Client } from "@connectrpc/connect";
import { createGrpcTransport } from "@connectrpc/connect-node";
import { ObserveService } from "@gen/mintswarm/control/v1/observe_pb";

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

/** A Connect client for the Control API's `ObserveService`, over gRPC at `url`. */
export function createObserveClient(url: URL): Client<typeof ObserveService> {
  return createClient(ObserveService, createGrpcTransport({ baseUrl: url.href }));
}
