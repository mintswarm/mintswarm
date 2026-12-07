import { fileURLToPath } from "node:url";
import { defineConfig } from "vitest/config";

// The cache goes under the repository root's build/ tree, never into the source tree.
export default defineConfig({
  cacheDir: fileURLToPath(new URL("../../../build/cache/vite-session-plugin", import.meta.url)),
});
