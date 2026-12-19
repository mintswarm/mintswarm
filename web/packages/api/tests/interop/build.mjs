// Bundles the subscribe probe and the package's sources into build/web/api/subscribe-probe.mjs.
// Paths are resolved from this file, so it runs from any working directory.
import { join } from "node:path";
import { build } from "esbuild";

const packageDir = join(import.meta.dirname, "..", "..");

await build({
  absWorkingDir: packageDir,
  entryPoints: ["tests/interop/subscribe-probe.ts"],
  bundle: true,
  platform: "node",
  format: "esm",
  target: "node24",
  tsconfig: "tsconfig.json",
  outfile: join(packageDir, "..", "..", "..", "build", "web", "api", "subscribe-probe.mjs"),
  logLevel: "warning",
});
