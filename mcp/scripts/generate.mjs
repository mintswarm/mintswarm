// Generates the TypeScript that the mcp/ packages import through their @gen/* alias, and
// web/packages/api through @gen/es/*, its watch.v1 JSON types.
//
//   node mcp/scripts/generate.mjs
//
// Runs, from the repository root, the buf pinned in web/package.json with
// api/proto/buf.gen.yaml, whose protoc-gen-es plugin, pinned in web/package.json too, writes
// into build/gen/es/:
// - mintswarm.watch.v1 and the runner's local mintswarm.runner.local.v1;
// - the Control API's mintswarm.control.v1 and its import closure: mintswarm.job.v1, the
//   auth.v1 availability.proto, the runner's events.proto and the artefact.proto it imports,
//   and the vendored opentelemetry collector logs and trace services with the logs, trace,
//   common and resource protos beneath them;
// - the console MCP's login client: the auth.v1 auth.proto and the common.v1 secret.proto it
//   imports; it also imports the auth.v1 availability.proto and the watch.v1 github.proto,
//   which their own paths already generate;
// - the vendored google.api files that the HTTP annotations import, annotations.proto and the
//   http.proto it imports, and google/rpc/error_details.proto, whose ErrorInfo carries a
//   Control API error's reason.
// The google.protobuf well-known types get no path: buf supplies them, and the generated code
// imports them from @bufbuild/protobuf.
// web/node_modules/.bin is put first on PATH, so no global buf or protoc-gen-es is used. It
// then links build/gen/node_modules to mcp/node_modules, so the generated code resolves
// @bufbuild/protobuf by plain node resolution.
//
// This is the one place the generate command is written: the mcp/ packages' scripts,
// web/packages/api's scripts and every gate that needs build/gen/es run this file.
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
    "api/proto/mintswarm/control/v1",
    "--path",
    "api/proto/mintswarm/job/v1",
    "--path",
    "api/proto/mintswarm/auth/v1/availability.proto",
    "--path",
    "api/proto/mintswarm/auth/v1/auth.proto",
    "--path",
    "api/proto/mintswarm/common/v1/secret.proto",
    "--path",
    "api/proto/mintswarm/runner/v1/events.proto",
    "--path",
    "api/proto/mintswarm/runner/v1/artefact.proto",
    "--path",
    "api/proto/opentelemetry/proto/collector/logs/v1",
    "--path",
    "api/proto/opentelemetry/proto/collector/trace/v1",
    "--path",
    "api/proto/opentelemetry/proto/logs/v1",
    "--path",
    "api/proto/opentelemetry/proto/trace/v1",
    "--path",
    "api/proto/opentelemetry/proto/common/v1",
    "--path",
    "api/proto/opentelemetry/proto/resource/v1",
    "--path",
    "api/proto/google/api",
    "--path",
    "api/proto/google/rpc/error_details.proto",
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
