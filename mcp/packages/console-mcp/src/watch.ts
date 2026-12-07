import { createClient, type Client } from "@connectrpc/connect";
import { createGrpcTransport } from "@connectrpc/connect-node";
import { WatchService } from "@gen/mintswarm/watch/v1/watch_pb";

/** A Connect client for the control plane's `WatchService`, over gRPC at `baseUrl`. */
export function createWatchClient(baseUrl: string): Client<typeof WatchService> {
  return createClient(WatchService, createGrpcTransport({ baseUrl }));
}
