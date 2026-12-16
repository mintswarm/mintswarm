import { spawn, type ChildProcess } from "node:child_process";
import { randomUUID } from "node:crypto";
import { closeSync, mkdirSync, openSync, readFileSync, renameSync, rmSync } from "node:fs";
import { dirname, join } from "node:path";
import { setTimeout as sleep } from "node:timers/promises";
import { PlaneConnectionState } from "@gen/mintswarm/runner/local/v1/job_tools_pb";
import { callDaemon, type DaemonOutcome } from "@mintswarm/job-mcp/daemon";
import {
  binarySha256,
  isRunning,
  processIdentity,
  recordedDaemon,
  writeRecord,
  type ProcessIdentity,
} from "./marker.js";

/** The line the daemon writes on stderr once its socket is bound. */
const READY_PREFIX = "mintswarm-runner: running in ";

/** How often a wait on a process or its log looks again. */
const POLL_MS = 50;

/** How long a failed start waits for another server's daemon, which won the lock, to answer. */
const OTHER_DAEMON_MS = 1_000;

/** The paths a session MCP's daemon is started from and called at. */
export interface RunnerPaths {
  /** The checkout's root, the daemon's working directory. */
  readonly root: string;
  /** The checkout's built `mintswarm-runner`, resolved again on every start. */
  readonly binary: string;
  /** The runner directory the daemon runs in. */
  readonly runnerDir: string;
  /** The daemon's `run/tools.sock`. */
  readonly socket: string;
  /**
   * The daemon's record, `build/session-mcp/runner.json`, apart from the runner directory; the
   * daemon's log `runner.log` lies beside it.
   */
  readonly marker: string;
}

/** How long the lifecycle waits for each step. */
export interface RunnerTimeouts {
  /** For the ready line after a spawn. */
  readonly startTimeoutMs: number;
  /** For the exit after SIGTERM, before SIGKILL is sent, and again after SIGKILL. */
  readonly stopTimeoutMs: number;
  /** For each lifecycle `Status` call and `runner_status`. */
  readonly statusTimeoutMs: number;
  /** For the binary's `--version` run before a running daemon is replaced. */
  readonly versionTimeoutMs: number;
}

/** The daemon's status, as `runner_status`, `runner_start` and `runner_restart` answer it. */
export interface StatusAnswer {
  readonly runner_version: string;
  readonly plane_connection: string;
}

/** A process this server spawned and has not recorded: a starting daemon or a `--version` run. */
interface Child {
  readonly process: ChildProcess;
  /** The starting daemon's temporary log. */
  readonly log: string | undefined;
  spawnError: Error | undefined;
}

/** Whether `child` has exited or failed to spawn. */
function ended(child: Child): boolean {
  return (
    child.spawnError !== undefined ||
    child.process.exitCode !== null ||
    child.process.signalCode !== null
  );
}

/** Polls `check` until it holds; false when it does not within `ms`. */
async function holdsWithin(check: () => boolean, ms: number): Promise<boolean> {
  const deadline = Date.now() + ms;
  while (!check()) {
    if (Date.now() >= deadline) {
      return false;
    }
    await sleep(POLL_MS);
  }
  return true;
}

/** The lines of the log at `path` that are not blank; none when it cannot be read. */
function logLines(path: string): string[] {
  try {
    return readFileSync(path, "utf8")
      .split("\n")
      .filter((line) => line.trim() !== "");
  } catch {
    return [];
  }
}

/** A failure's message. */
function messageOf(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

/** `ms` as seconds, such as `30 s`. */
function seconds(ms: number): string {
  return `${String(ms / 1000)} s`;
}

/** A plane connection state as its lower-case name without the enum's prefix. */
function planeConnection(state: PlaneConnectionState): string {
  return ((PlaneConnectionState[state] as string | undefined) ?? "UNSPECIFIED").toLowerCase();
}

/** The failure of a start, for `why`. */
function notStarted(why: string): { readonly ok: false; readonly line: string } {
  return { ok: false, line: `the runner did not start: ${why}` };
}

/**
 * The lifecycle of the runner daemon the checkout's sessions share. A daemon is started detached
 * from the checkout's built binary and recorded, by pid, start time and binary hash, once it has
 * written its ready line, so it holds the runner directory's lock. Any session MCP in the checkout
 * stops, restarts or replaces the recorded daemon, and none stops it on exit. `start`, `stop`,
 * `restart` and `replaceRebuilt` run one at a time.
 */
export class RunnerProcess {
  /** The one child that is not recorded, if there is one. */
  private child: Child | undefined;
  private chain: Promise<unknown> = Promise.resolve();

  constructor(
    private readonly paths: RunnerPaths,
    private readonly timeouts: RunnerTimeouts,
  ) {}

  /** Starts the daemon, or answers the status of the running one, whoever started it. */
  start(): Promise<DaemonOutcome<StatusAnswer>> {
    return this.serialise(() => this.startNow());
  }

  /** Stops the recorded daemon; a running daemon that is not recorded is refused. */
  stop(): Promise<DaemonOutcome<"stopped">> {
    return this.serialise(async () => {
      const daemon = recordedDaemon(this.paths.marker);
      if (daemon !== undefined) {
        return this.stopDaemon(daemon);
      }
      const probe = await this.status();
      return probe.ok ? this.unrecorded() : probe;
    });
  }

  /** Replaces the recorded daemon, or only starts one when none runs. */
  restart(): Promise<DaemonOutcome<StatusAnswer>> {
    return this.serialise(async () => {
      const daemon = recordedDaemon(this.paths.marker);
      if (daemon !== undefined) {
        return this.replace(daemon);
      }
      const probe = await this.status();
      return probe.ok ? this.unrecorded() : this.startNow();
    });
  }

  /**
   * The check at launch: replaces the recorded daemon when the binary at its path now has another
   * content than the one it was started from, and otherwise, as when the binary cannot be read,
   * does nothing. A failed replacement is one stderr line.
   */
  async replaceRebuilt(): Promise<void> {
    const outcome = await this.serialise(async () => {
      const daemon = recordedDaemon(this.paths.marker);
      if (daemon === undefined) {
        return undefined;
      }
      const sha256 = await binarySha256(this.paths.binary).catch(() => undefined);
      return sha256 === undefined || sha256 === daemon.binary_sha256
        ? undefined
        : this.replace(daemon);
    });
    if (outcome?.ok === false) {
      process.stderr.write(`${outcome.line}\n`);
    }
  }

  /** The status of whatever daemon answers on the socket, bound by the Status deadline. */
  async status(): Promise<DaemonOutcome<StatusAnswer>> {
    const outcome = await callDaemon(null, this.paths.socket, (client) =>
      client.status({}, { timeoutMs: this.timeouts.statusTimeoutMs }),
    );
    if (!outcome.ok) {
      return outcome;
    }
    return {
      ok: true,
      value: {
        runner_version: outcome.value.runnerVersion,
        plane_connection: planeConnection(outcome.value.planeConnection),
      },
    };
  }

  /**
   * The clean-up on the server's exit: sends SIGTERM to a child that is not recorded and removes
   * its temporary log. A recorded daemon is left running.
   */
  shutdown(): void {
    const child = this.child;
    if (child !== undefined) {
      child.process.kill("SIGTERM");
      this.discard(child);
    }
  }

  /** Runs `step` after every lifecycle step before it. */
  private serialise<T>(step: () => Promise<T>): Promise<T> {
    const run = this.chain.then(step);
    this.chain = run.catch(() => undefined);
    return run;
  }

  /** The refusal of a daemon that answers and is not recorded. */
  private unrecorded(): { readonly ok: false; readonly line: string } {
    return {
      ok: false,
      line: "the running daemon is not in build/session-mcp/runner.json, so no session MCP can stop it",
    };
  }

  /**
   * Replaces `daemon`, the process its caller has read, once the binary has shown that it runs.
   * The record is not read again, so a daemon another server has just started is never signalled.
   */
  private async replace(daemon: ProcessIdentity): Promise<DaemonOutcome<StatusAnswer>> {
    const why = await this.versionFailure();
    if (why !== undefined) {
      return { ok: false, line: `the runner was left running: ${why}` };
    }
    const stopped = await this.stopDaemon(daemon);
    return stopped.ok ? this.startNow() : stopped;
  }

  /** Why `<binary> --version` does not exit 0 in time, or undefined when it does. */
  private async versionFailure(): Promise<string | undefined> {
    const what = `${this.paths.binary} --version`;
    let child: Child;
    try {
      child = this.spawnChild(["--version"]);
    } catch (error) {
      return `${what}: ${messageOf(error)}`;
    }
    const exited = await holdsWithin(() => ended(child), this.timeouts.versionTimeoutMs);
    if (!exited) {
      child.process.kill("SIGKILL");
    }
    this.discard(child);
    if (!exited) {
      return `${what} did not exit within ${seconds(this.timeouts.versionTimeoutMs)}`;
    }
    if (child.spawnError !== undefined) {
      return `${what}: ${child.spawnError.message}`;
    }
    const { exitCode, signalCode } = child.process;
    return exitCode === 0
      ? undefined
      : `${what} ended with ${signalCode ?? `exit code ${String(exitCode)}`}`;
  }

  /** Starts a daemon unless one answers, and takes another server's daemon that won the lock. */
  private async startNow(): Promise<DaemonOutcome<StatusAnswer>> {
    const running = await this.status();
    if (running.ok) {
      return running;
    }
    const launched = await this.launch();
    if (launched.ok) {
      return launched;
    }
    await sleep(OTHER_DAEMON_MS);
    const other = await this.status();
    return other.ok ? other : launched;
  }

  /** Spawns the daemon, records it at its ready line, and confirms it with one `Status` call. */
  private async launch(): Promise<DaemonOutcome<StatusAnswer>> {
    const directory = dirname(this.paths.marker);
    const log = join(directory, `runner.${randomUUID()}.log`);
    let sha256: string;
    let child: Child;
    try {
      sha256 = await binarySha256(this.paths.binary);
      mkdirSync(directory, { recursive: true });
      child = this.spawnChild(["--work-dir", this.paths.runnerDir, "run"], log);
    } catch (error) {
      rmSync(log, { force: true });
      return notStarted(messageOf(error));
    }
    const isReady = () => logLines(log).some((line) => line.startsWith(READY_PREFIX));
    const settled = await holdsWithin(
      () => ended(child) || isReady(),
      this.timeouts.startTimeoutMs,
    );
    const identity = settled && !ended(child) ? this.record(child, sha256) : undefined;
    if (identity === undefined || typeof identity === "string") {
      const why =
        identity ??
        (settled
          ? (child.spawnError?.message ?? logLines(log).at(-1) ?? "it exited before its ready line")
          : `no ready line within ${seconds(this.timeouts.startTimeoutMs)}`);
      await this.terminate(
        (signal) => child.process.kill(signal),
        () => ended(child),
      );
      this.discard(child);
      return notStarted(why);
    }
    try {
      renameSync(log, join(directory, "runner.log"));
    } catch (error) {
      process.stderr.write(`the runner's log stays at ${log}: ${messageOf(error)}\n`);
    }
    const confirmed = await this.status();
    if (!confirmed.ok) {
      await this.stopDaemon(identity);
    }
    return confirmed;
  }

  /**
   * Records the ready `child`, which is then no longer this server's to stop on exit. Answers its
   * identity, or why it could not be recorded.
   */
  private record(child: Child, sha256: string): ProcessIdentity | string {
    const pid = child.process.pid;
    const identity = pid === undefined ? undefined : processIdentity(pid);
    if (identity === undefined) {
      return "its process could not be identified";
    }
    try {
      writeRecord(this.paths.marker, { ...identity, binary_sha256: sha256 });
    } catch (error) {
      return `${this.paths.marker} could not be written: ${messageOf(error)}`;
    }
    this.child = undefined;
    return identity;
  }

  /**
   * Spawns the binary with `args` as this server's unrecorded child. With a `log` it is a daemon:
   * detached, so it has its own session and process group, with its stderr in the log.
   */
  private spawnChild(args: readonly string[], log?: string): Child {
    const stderr = log === undefined ? "ignore" : openSync(log, "wx");
    try {
      const spawned = spawn(this.paths.binary, args, {
        cwd: this.paths.root,
        detached: log !== undefined,
        stdio: ["ignore", "ignore", stderr],
        env: process.env,
      });
      const child: Child = { process: spawned, log, spawnError: undefined };
      spawned.on("error", (error) => {
        // A signal that cannot be sent is an error too, and no failed spawn.
        if (spawned.pid === undefined) {
          child.spawnError = error;
        }
      });
      spawned.unref();
      this.child = child;
      return child;
    } finally {
      if (typeof stderr === "number") {
        closeSync(stderr);
      }
    }
  }

  /** Forgets the unrecorded `child` and removes its temporary log. */
  private discard(child: Child): void {
    this.child = undefined;
    if (child.log !== undefined) {
      rmSync(child.log, { force: true });
    }
  }

  /** Stops the daemon `identity` names; no signal goes to another process with its pid. */
  private async stopDaemon(identity: ProcessIdentity): Promise<DaemonOutcome<"stopped">> {
    const gone = await this.terminate(
      (signal) => {
        try {
          if (isRunning(identity)) {
            process.kill(identity.pid, signal);
          }
        } catch {
          // It has just exited, or may not be signalled: the wait for its exit tells which.
        }
      },
      () => !isRunning(identity),
    );
    return gone
      ? { ok: true, value: "stopped" }
      : { ok: false, line: `the runner did not stop: process ${String(identity.pid)} still runs` };
  }

  /**
   * Sends SIGTERM, then SIGKILL when the process has not gone after the stop timeout. Answers
   * whether it has gone.
   */
  private async terminate(
    send: (signal: NodeJS.Signals) => unknown,
    gone: () => boolean,
  ): Promise<boolean> {
    for (const signal of ["SIGTERM", "SIGKILL"] as const) {
      if (gone()) {
        return true;
      }
      send(signal);
      if (await holdsWithin(gone, this.timeouts.stopTimeoutMs)) {
        return true;
      }
    }
    return false;
  }
}
