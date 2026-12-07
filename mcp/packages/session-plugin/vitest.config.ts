import { fileURLToPath } from "node:url";
import { defineConfig } from "vitest/config";

// Vite does not read tsconfig paths, so the @gen alias of mcp/tsconfig.json is repeated here.
// The cache goes under the repository root's build/ tree, never into the source tree.
export default defineConfig({
  cacheDir: fileURLToPath(new URL("../../../build/cache/vite-session-plugin", import.meta.url)),
  resolve: {
    alias: { "@gen": fileURLToPath(new URL("../../../build/gen/es", import.meta.url)) },
  },
});
