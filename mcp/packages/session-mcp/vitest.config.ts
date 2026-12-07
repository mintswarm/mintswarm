import { fileURLToPath } from "node:url";
import { defineConfig } from "vitest/config";

// Vite does not read tsconfig paths, so the @gen alias of mcp/tsconfig.json is repeated here.
// The cache goes under the repository root's build/ tree, never into the source tree.
export default defineConfig({
  cacheDir: fileURLToPath(new URL("../../../build/cache/vite-session-mcp", import.meta.url)),
  resolve: {
    alias: { "@gen": fileURLToPath(new URL("../../../build/gen/es", import.meta.url)) },
  },
  // The test files build the same bundle and the same fake runner, and start daemons that a
  // second file running at once would slow down, so they run one at a time. A test starts and
  // stops processes several times, so each gets 30 s.
  test: { fileParallelism: false, hookTimeout: 40_000, testTimeout: 30_000 },
});
