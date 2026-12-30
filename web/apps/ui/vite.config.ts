import { fileURLToPath } from "node:url";
import { defineConfig } from "vitest/config";

// Paths are relative to the Vite root, web/apps/ui: build output and caches go under the
// repository root's build/ tree, never into the source tree. Vite does not read tsconfig paths,
// so the @gen alias of web/tsconfig.json is repeated here.
export default defineConfig({
  resolve: {
    alias: { "@gen": fileURLToPath(new URL("../../../build/gen", import.meta.url)) },
  },
  cacheDir: "../../../build/cache/vite",
  esbuild: { jsx: "automatic" },
  build: { outDir: "../../../build/web/ui", emptyOutDir: true },
  test: { environment: "jsdom" },
});
