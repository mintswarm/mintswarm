// Generates the TypeScript that the mcp/ packages import through their @gen/* alias.
//
//   node mcp/scripts/generate.mjs
//
// Runs, from the repository root, the buf pinned in web/package.json with
// api/proto/buf.gen.yaml, whose protoc-gen-es plugin, pinned in web/package.json too, writes
// mintswarm.watch.v1, the runner's local mintswarm.runner.local.v1 and the vendored
// google.api files that watch.proto's HTTP annotation imports, annotations.proto and the
// http.proto it imports, into build/gen/es/.
// web/node_modules/.bin is put first on PATH, so no global buf or protoc-gen-es is used. It
// then links build/gen/node_modules to mcp/node_modules, so the generated code resolves
// @bufbuild/protobuf by plain node resolution.
//
// This is the one place the generate command is written: the packages' scripts and the
// typescript-typecheck, typescript-lint and typescript-test gates run this file.
//
// Exits with buf's status, and 2 when web/node_modules/.bin/buf is missing: run
// .mintswarm/dogfood/web-install.sh first.
import { spawnSync } from "node:child_process";
import { existsSync, mkdirSync, rmSync, symlinkSync } from "node:fs";
import { delimiter, join } from "node:path";
import { fileURLToPath } from "node:url";

const root = fileURLToPath(new URL("../../", import.meta.url));
const bin = join(root, "web", "node_modules", ".bin");
const buf = join(bin, "buf");

if (!existsSync(buf)) {
  console.error(`generate.mjs: ${buf} is missing; run .mintswarm/dogfood/web-install.sh first`);
  process.exit(2);
}

const result = spawnSync(
  buf,
  [
    "generate",
    "api/proto",
    "--template",
    "api/proto/buf.gen.yaml",
    "--path",
    "api/proto/mintswarm/watch/v1",
    "--path",
    "api/proto/mintswarm/runner/local/v1",
    "--path",
    "api/proto/google/api",
  ],
  {
    cwd: root,
    stdio: "inherit",
    env: { ...process.env, PATH: `${bin}${delimiter}${process.env["PATH"] ?? ""}` },
  },
);

if (result.error !== undefined) {
  console.error(`generate.mjs: ${result.error.message}`);
  process.exit(2);
}
if (result.status !== 0) {
  process.exit(result.status ?? 1);
}

const gen = join(root, "build", "gen");
const link = join(gen, "node_modules");
mkdirSync(gen, { recursive: true });
rmSync(link, { recursive: true, force: true });
symlinkSync(join("..", "..", "mcp", "node_modules"), link, "dir");
