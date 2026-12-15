// Starts one of the plugin's MCP servers for its manifest: `launch.mjs <relative path> [<project
// dir>]` runs the bundle at `<relative path>` under the plugin's own root when it is there, as in
// the plugin archive, and otherwise the one under the project directory, as in a checkout. With
// neither, or with no relative path, it writes one line on stderr and exits 1.
import { existsSync } from "node:fs";
import { join } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const relative = process.argv[2] ?? "";
const project = process.argv[3] ?? "";
const root = fileURLToPath(new URL(".", import.meta.url));
const own = relative === "" ? "" : join(root, relative);
const fallback = relative === "" || project === "" ? "" : join(project, relative);

if (own !== "" && existsSync(own)) {
  await import(pathToFileURL(own).href);
} else if (fallback !== "" && existsSync(fallback)) {
  await import(pathToFileURL(fallback).href);
} else {
  process.stderr.write(
    `mintswarm-session: no MCP bundle at ${own === "" ? "(no path given)" : own} or at ${fallback === "" ? "(no path given)" : fallback}\n`,
  );
  process.exit(1);
}
