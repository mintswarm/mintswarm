// Bundles the session listener, its dependencies and the generated client into
// build/mcp/session-plugin/listener.mjs. Paths are resolved from this file, so it runs from any
// working directory.
import { build } from "esbuild";
import { fileURLToPath } from "node:url";

const packageDir = fileURLToPath(new URL(".", import.meta.url));
const root = fileURLToPath(new URL("../../../", import.meta.url));

await build({
  absWorkingDir: packageDir,
  entryPoints: ["listener/main.ts"],
  bundle: true,
  platform: "node",
  format: "esm",
  target: "node24",
  tsconfig: fileURLToPath(new URL("../../tsconfig.json", import.meta.url)),
  outfile: `${root}build/mcp/session-plugin/listener.mjs`,
  logLevel: "warning",
});
