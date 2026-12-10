// Starts the session MCP for the plugin's manifest: the bundle under the plugin's own root when it
// is there, as in the plugin archive, and otherwise the bundle its argument names, the checkout's
// build/mcp/session-mcp/index.mjs. With neither, it writes one line on stderr and exits 1.
import { existsSync } from "node:fs";
import { fileURLToPath, pathToFileURL } from "node:url";

const own = fileURLToPath(new URL("./build/mcp/session-mcp/index.mjs", import.meta.url));
const fallback = process.argv[2];

if (existsSync(own)) {
  await import(pathToFileURL(own).href);
} else if (fallback !== undefined && fallback !== "" && existsSync(fallback)) {
  await import(pathToFileURL(fallback).href);
} else {
  process.stderr.write(
    `mintswarm-session: no session MCP bundle at ${own} or at ${fallback ?? "(no path given)"}\n`,
  );
  process.exit(1);
}
