// Bundles the job MCP, its dependencies and the generated client into
// build/mcp/job-mcp/index.mjs. Paths are resolved from this file, so it runs from any working
// directory.
import { build } from "esbuild";
import { fileURLToPath } from "node:url";

const packageDir = fileURLToPath(new URL(".", import.meta.url));
const root = fileURLToPath(new URL("../../../", import.meta.url));

await build({
  absWorkingDir: packageDir,
  entryPoints: ["src/main.ts"],
  bundle: true,
  platform: "node",
  format: "esm",
  target: "node24",
  tsconfig: fileURLToPath(new URL("../../tsconfig.json", import.meta.url)),
  outfile: `${root}build/mcp/job-mcp/index.mjs`,
  logLevel: "warning",
});
