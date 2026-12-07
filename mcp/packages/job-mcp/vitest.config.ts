import { fileURLToPath } from "node:url";
import { defineConfig } from "vitest/config";

// Vite does not read tsconfig paths, so the @gen alias of mcp/tsconfig.json is repeated here.
// The cache goes under the repository root's build/ tree, never into the source tree.
export default defineConfig({
  cacheDir: fileURLToPath(new URL("../../../build/cache/vite-job-mcp", import.meta.url)),
  resolve: {
    alias: { "@gen": fileURLToPath(new URL("../../../build/gen/es", import.meta.url)) },
  },
  // The interop test's beforeAll waits up to 30 s for the stub's ready line, longer than
  // vitest's default hook timeout of 10 s. The server tests start the bundle and a daemon's
  // socket several times in one test, so each test gets 20 s.
  test: { hookTimeout: 40_000, testTimeout: 20_000 },
});
