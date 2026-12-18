// A stand-in `mintswarm-runner` for the session MCP's tests, bundled by the harness and started
// through a `#!/bin/sh` wrapper that `exec`s it, so its pid is the one the server spawned.
//
//   fake-runner.mjs --fake-state DIR --fake-version V [--fake-ready-delay-ms N]
//                   [--fake-ignore-sigterm] [--fake-hang-status] [--fake-stop-delay-ms N]
//                   [--fake-version-run fail|hang]
//                   --work-dir RUNNER_DIR run | --version
//
// It takes an exclusive lock file in RUNNER_DIR, or prints the runner's lock line and exits 1;
// serves `Status`, `ProjectFacts`, `SaveMemory` and `Recall` on RUNNER_DIR/run/tools.sock; and
// prints the runner's ready line. Once it listens it records its start (its argv after the fake's
// flags, its pid and version) in `starts.jsonl` under the state directory. It records
// each call with its binding metadata in `calls.jsonl` there. `ProjectFacts` is `UNAVAILABLE` until
// a `hello` file exists in the state directory. On SIGTERM it removes its socket and lock and exits 0,
// unless told to ignore SIGTERM; with a stop delay it closes its server and removes its socket at
// once, but keeps its lock for N ms before it exits, as a daemon that is still stopping holds the
// runner directory's lock.
//
// Before it tries the lock it records its process in `launches.jsonl`, so a test also finds a fake
// that never got the lock or never listened. `--version` prints the version and exits 0, or fails
// or hangs when told to, and is recorded only in `versions.jsonl`. Every fake exits by itself after
// 5 minutes, so an interrupted test run leaves none behind for long.
import { appendFileSync, existsSync, mkdirSync, openSync, rmSync } from "node:fs";
import { createServer } from "node:http2";
import { join } from "node:path";
import { parseArgs } from "node:util";
import { Code, ConnectError, type HandlerContext } from "@connectrpc/connect";
import { connectNodeAdapter } from "@connectrpc/connect-node";
import { JobToolsService, PlaneConnectionState } from "@gen/mintswarm/runner/local/v1/job_tools_pb";
import { processIdentity } from "../src/marker.js";

const { values, positionals } = parseArgs({
  args: process.argv.slice(2),
  strict: true,
  allowPositionals: true,
  options: {
    "fake-state": { type: "string" },
    "fake-version": { type: "string" },
    "fake-ready-delay-ms": { type: "string" },
    "fake-ignore-sigterm": { type: "boolean" },
    "fake-hang-status": { type: "boolean" },
    "fake-stop-delay-ms": { type: "string" },
    "fake-version-run": { type: "string" },
    version: { type: "boolean" },
    "work-dir": { type: "string" },
  },
});

/** Records this process in `file` under the state directory `directory`. */
function recordProcess(directory: string, file: string): void {
  mkdirSync(directory, { recursive: true });
  // A test may run the fake where no `ps` is found.
  const identity = processIdentity(process.pid) ?? { pid: process.pid, started: "" };
  appendFileSync(join(directory, file), `${JSON.stringify(identity)}\n`);
}

/** How long a fake runs at most: ten times the tests' timeout. */
const LIFE_MS = 300_000;

if (values.version === true && values["fake-state"] !== undefined) {
  recordProcess(values["fake-state"], "versions.jsonl");
  if (values["fake-version-run"] === "hang") {
    await new Promise((resolve) => setTimeout(resolve, LIFE_MS));
  }
  process.stdout.write(`mintswarm-runner ${values["fake-version"] ?? "0.0.0"}\n`);
  process.exit(values["fake-version-run"] === "fail" ? 3 : 0);
}

if (
  values["fake-state"] === undefined ||
  values["work-dir"] === undefined ||
  positionals.join(" ") !== "run"
) {
  process.stderr.write("fake-runner: usage: --fake-state DIR --work-dir DIR run\n");
  process.exit(2);
}
const state: string = values["fake-state"];
const runnerDir: string = values["work-dir"];
const version = values["fake-version"] ?? "0.0.0";

/** Never resolves until the call is aborted, then rejects. */
function untilAborted(context: HandlerContext): Promise<never> {
  return new Promise((_, reject) => {
    context.signal.addEventListener("abort", () => {
      reject(new ConnectError("the call was aborted"));
    });
  });
}

/** Records one call with its binding metadata. */
function record(method: string, context: HandlerContext): void {
  const call = {
    method,
    job: context.requestHeader.get("x-mintswarm-job"),
    step: context.requestHeader.get("x-mintswarm-step"),
  };
  appendFileSync(join(state, "calls.jsonl"), `${JSON.stringify(call)}\n`);
}

const socket = join(runnerDir, "run", "tools.sock");
const lock = join(runnerDir, "fake-runner.lock");

const stopDelayMs = Number(values["fake-stop-delay-ms"] ?? "0");

/** Removes the lock and exits 0. */
function release(): void {
  rmSync(lock, { force: true });
  process.exit(0);
}

/**
 * Closes the server and removes the socket, then releases the lock after the stop delay. A signal
 * is handled only once the module's synchronous code has run, so the server exists by then.
 */
function stop(): void {
  server.close();
  rmSync(socket, { force: true });
  if (stopDelayMs > 0) {
    setTimeout(release, stopDelayMs);
  } else {
    release();
  }
}

process.on("SIGTERM", values["fake-ignore-sigterm"] === true ? () => undefined : stop);

mkdirSync(join(runnerDir, "run"), { recursive: true });
recordProcess(state, "launches.jsonl");
setTimeout(release, LIFE_MS).unref();
try {
  openSync(lock, "wx");
} catch {
  process.stderr.write(
    `mintswarm-runner: the runner directory ${runnerDir} is locked by another runner\n`,
  );
  process.exit(1);
}
// The runner's own arguments come after the fake's flags.
const argv = process.argv.slice(process.argv.indexOf("--work-dir"));

rmSync(socket, { force: true });
const server = createServer(
  connectNodeAdapter({
    routes: (router) => {
      router.service(JobToolsService, {
        status: async (_, context) => {
          record("status", context);
          if (values["fake-hang-status"] === true) {
            await untilAborted(context);
          }
          return {
            runnerVersion: version,
            planeConnection: existsSync(join(state, "hello"))
              ? PlaneConnectionState.CONNECTED
              : PlaneConnectionState.DISCONNECTED,
          };
        },
        projectFacts: (_, context) => {
          record("projectFacts", context);
          if (!existsSync(join(state, "hello"))) {
            throw new ConnectError("no HelloAccepted yet", Code.Unavailable);
          }
          return {
            repositories: [
              { repoKey: "mintswarm", ownerName: "mintswarm/mintswarm", workBranch: "master" },
            ],
          };
        },
        saveMemory: (_, context) => {
          record("saveMemory", context);
          return { outcome: { case: "accepted", value: { path: "memories/project/a.md" } } };
        },
        recall: (_, context) => {
          record("recall", context);
          return {
            matches: [
              {
                path: "memories/project/a.md",
                title: "A lesson",
                appliesWhen: "always",
                scope: { scope: { case: "project", value: {} } },
                text: "The body.\n",
                sha256: "0".repeat(64),
              },
            ],
          };
        },
      });
    },
  }),
);
server.listen(socket, () => {
  // Written only now, so a line in `starts.jsonl` proves that the fake answers.
  appendFileSync(
    join(state, "starts.jsonl"),
    `${JSON.stringify({ pid: process.pid, version, argv })}\n`,
  );
  const ready = () => {
    process.stderr.write(`mintswarm-runner: running in ${runnerDir}\n`);
  };
  setTimeout(ready, Number(values["fake-ready-delay-ms"] ?? "0"));
});
