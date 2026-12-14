#!/usr/bin/env node
import { StdioServerTransport } from "@modelcontextprotocol/sdk/server/stdio.js";
import { createObserveClient, planeUrl } from "./plane.js";
import { createServer } from "./server.js";

/**
 * Starts the server on stdio over the plane at `MSW_PLANE_URL`, or exits with 1 and one line on
 * stderr when the address is unset or not an absolute http(s) URL. The value is never echoed.
 */
async function main(): Promise<void> {
  const url = planeUrl(process.env["MSW_PLANE_URL"]);
  if (url === null) {
    process.stderr.write("console-mcp: MSW_PLANE_URL is unset or not an absolute http(s) URL\n");
    process.exitCode = 1;
    return;
  }
  await createServer(createObserveClient(url)).connect(new StdioServerTransport());
}

await main();
