import { spawn, type ChildProcess } from "node:child_process";
import { closeSync, openSync, readFileSync, rmSync } from "node:fs";
import { dirname, join } from "node:path";
import { setTimeout as sleep } from "node:timers/promises";
import { PlaneConnectionState } from "@gen/mintswarm/runner/local/v1/job_tools_pb";
import { callDaemon, type DaemonOutcome } from "@mintswarm/job-mcp/daemon";
import {
  acquireLock,
  binarySha256,
  processIdentity,
  processState,
  readRecord,
  writeRecord,
  type DaemonRecord,
  type ProcessIdentity,
  type ProcessState,
} from "./marker.js";

/** The line the daemon writes on stderr once its socket is bound. */
const READY_PREFIX = "mintswarm-runner: running in ";

/** How often a wait on a process or its log looks again. */
const POLL_MS = 50;

/** How long a child whose process cannot be found gets to be reported as ended. */
const ENDED_MS = 1_000;

/** The paths a session MCP's daemon is started from and called at. */
export interface RunnerPaths {
  /** The checkout's root, the daemon's working directory. */
  readonly root: string;
  /** The resolved path of the checkout's built `mintswarm-runner`, read again on every start. */
  readonly binary: string;
  /** The runner directory the daemon runs in. */
  readonly runnerDir: string;
  /** The daemon's `run/tools.sock`. */
  readonly socket: string;
  /**
   * The daemon's record, `build/session-mcp/runner.json`, apart from the runner directory; the
   * daemon's log `runner.log` and the lifecycle's lock `runner.lock` lie beside it.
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
  /** For another session MCP's lifecycle step to end. */
  readonly lockTimeoutMs: number;
}

/** The daemon's status, as `runner_status`, `runner_start` and `runner_restart` answer it. */
export interface StatusAnswer {
  readonly runner_version: string;
  readonly plane_connection: string;
}

/** A process this server spawned and waits for: a starting daemon or a `--version` run. */
interface Child {
  readonly process: ChildProcess;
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

/** A failed outcome with its `line`. */
function failed(line: string): { readonly ok: false; readonly line: string } {
  return { ok: false, line };
}

/** The refusal of a daemon that answers and is not recorded. */
const UNRECORDED = failed(
  "the running daemon is not in build/session-mcp/runner.json, so no session MCP can stop it",
);

/**
 * The lifecycle of the runner daemon the checkout's sessions share. A daemon is started detached
 * from the checkout's built binary and recorded, by pid, start time, binary path and binary hash.
 * Any session MCP in the checkout stops, restarts or replaces the recorded daemon, and none stops
 * it on exit. `start`, `stop`, `restart` and `checkAtLaunch` each hold the checkout's one lock, so
 * the daemon and its record change in one server at a time. A replacement marks the record before
 * it stops the old daemon, so a later launch finishes one that its server's exit cut off.
 */
export class RunnerProcess {
  /** The child this server waits for, if there is one. */
  private child: Child | undefined;
  private chain: Promise<unknown> = Promise.resolve();

  constructor(
    private readonly paths: RunnerPaths,
    private readonly timeouts: RunnerTimeouts,
  ) {}

  /** Starts the daemon, or answers the status of the running one, whoever started it. */
  start(): Promise<DaemonOutcome<StatusAnswer>> {
    return this.locked(async () => {
      const running = await this.status();
      const record = readRecord(this.paths.marker);
      if (running.ok) {
        if (record !== undefined && (await this.isReplaced(record))) {
          this.write(record);
        }
        return running;
      }
      if (record?.replacing !== undefined) {
        return this.replace(record, this.paths.binary);
      }
      if (record !== undefined && processState(record) !== "gone") {
        return failed(
          `the runner did not start: process ${String(record.pid)} is the recorded daemon and does not answer: ${running.line}`,
        );
      }
      return this.launch(this.paths.binary, false);
    });
  }

  /** Stops the recorded daemon and removes its record, and a cut-off replacement's mark with it. */
  stop(): Promise<DaemonOutcome<"stopped">> {
    return this.locked(async () => {
      const record = readRecord(this.paths.marker);
      const recorded = record !== undefined && processState(record) !== "gone";
      if (recorded) {
        this.write(record);
        const end = await this.stopDaemon(record);
        if (!end.ok) {
          return end;
        }
      }
      rmSync(this.paths.marker, { force: true });
      const probe = await this.status();
      if (probe.ok) {
        return UNRECORDED;
      }
      return recorded || record?.replacing !== undefined ? { ok: true, value: "stopped" } : probe;
    });
  }

  /** Replaces the recorded daemon with this server's binary, or only starts one when none runs. */
  restart(): Promise<DaemonOutcome<StatusAnswer>> {
    return this.locked(() => this.replace(readRecord(this.paths.marker), this.paths.binary));
  }

  /**
   * The check at launch. It finishes a replacement the record is marked with, with the binary the
   * mark names, or only takes the mark off when the new daemon already answers. Otherwise it replaces a running recorded daemon that was started from this
   * server's binary when that binary's content has changed. In every other case, as when the
   * daemon has crashed or the binary cannot be read, it does nothing. A failure is one stderr line.
   */
  async checkAtLaunch(): Promise<void> {
    // With no record there is nothing to check, and no lock file to make.
    if (readRecord(this.paths.marker) === undefined) {
      return;
    }
    const outcome = await this.locked(async () => {
      const record = readRecord(this.paths.marker);
      if (record?.replacing !== undefined) {
        if ((await this.isReplaced(record)) && (await this.status()).ok) {
          this.write(record);
          return undefined;
        }
        return this.replace(record, record.replacing);
      }
      if (record?.binary !== this.paths.binary || processState(record) !== "running") {
        return undefined;
      }
      const sha256 = await binarySha256(this.paths.binary).catch(() => undefined);
      return sha256 === undefined || sha256 === record.binary_sha256
        ? undefined
        : this.replace(record, this.paths.binary);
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
   * The clean-up on the server's exit: sends SIGTERM to a child it still waits for. A daemon that
   * has written its ready line is left running.
   */
  shutdown(): void {
    this.child?.process.kill("SIGTERM");
  }

  /**
   * Runs `step` after every lifecycle step of this server before it, holding the checkout's lock.
   * A failure to take the lock, and a thrown one, is the step's failed outcome.
   */
  private locked<T>(
    step: () => Promise<T>,
  ): Promise<T | { readonly ok: false; readonly line: string }> {
    const run = this.chain.then(async () => {
      let release: (() => void) | undefined;
      try {
        release = await acquireLock(
          join(dirname(this.paths.marker), "runner.lock"),
          this.timeouts.lockTimeoutMs,
        );
        return release === undefined
          ? failed("another session MCP is still starting or stopping the runner")
          : await step();
      } catch (error) {
        return failed(`the session MCP failed to change the runner: ${messageOf(error)}`);
      } finally {
        release?.();
      }
    });
    this.chain = run;
    return run;
  }

  /**
   * Whether `record` still has its mark although it names the new daemon, as when the replacing
   * server was killed: the daemon runs, from the marked binary with the content it has now.
   */
  private async isReplaced(record: DaemonRecord): Promise<boolean> {
    return (
      record.replacing === record.binary &&
      processState(record) === "running" &&
      (await binarySha256(record.binary).catch(() => undefined)) === record.binary_sha256
    );
  }

  /** Writes `record`, marked with the `replacing` binary or with no mark. */
  private write(record: DaemonRecord, replacing?: string): void {
    const { pid, started, binary, binary_sha256 } = record;
    writeRecord(this.paths.marker, {
      pid,
      started,
      binary,
      binary_sha256,
      ...(replacing === undefined ? {} : { replacing }),
    });
  }

  /**
   * Starts `binary` in place of the daemon `record` names. While that daemon may still run, the
   * binary must first show that it runs; then the record is marked and the daemon stopped. The
   * mark goes when the daemon does not stop, and otherwise when the new one is ready. A daemon
   * that was already marked may be on its way out, so a binary that fails leaves it the time to go.
   */
  private async replace(
    record: DaemonRecord | undefined,
    binary: string,
  ): Promise<DaemonOutcome<StatusAnswer>> {
    let marked = record?.replacing !== undefined;
    if (record !== undefined && processState(record) !== "gone") {
      const why = await this.versionFailure(binary);
      if (why !== undefined) {
        const gone = () => processState(record) === "gone";
        if (!(await holdsWithin(gone, marked ? this.timeouts.stopTimeoutMs : 0))) {
          if (marked) {
            this.write(record);
          }
          return failed(`the runner was left running: ${why}`);
        }
      }
      this.write(record, binary);
      marked = true;
      const stopped = await this.stopDaemon(record);
      if (!stopped.ok) {
        this.write(record);
        return stopped;
      }
    }
    return (await this.status()).ok ? UNRECORDED : this.launch(binary, marked);
  }

  /** Why `<binary> --version` does not exit 0 in time, or undefined when it does. */
  private async versionFailure(binary: string): Promise<string | undefined> {
    const what = `${binary} --version`;
    let child: Child;
    try {
      child = this.spawnChild(binary, ["--version"]);
    } catch (error) {
      return `${what}: ${messageOf(error)}`;
    }
    const exited = await holdsWithin(() => ended(child), this.timeouts.versionTimeoutMs);
    if (!exited) {
      child.process.kill("SIGKILL");
    }
    this.child = undefined;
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

  /**
   * Spawns the daemon and records it at once, so whatever becomes of this server, the next one
   * knows the process. With `marked` the record keeps the mark until the ready line. A daemon that
   * is ready stays, also when its first `Status` call fails.
   */
  private async launch(binary: string, marked: boolean): Promise<DaemonOutcome<StatusAnswer>> {
    const log = join(dirname(this.paths.marker), "runner.log");
    let child: Child | undefined;
    try {
      const sha256 = await binarySha256(binary);
      rmSync(log, { force: true });
      child = this.spawnChild(binary, ["--work-dir", this.paths.runnerDir, "run"], log);
      const record = { ...(await this.identify(child, log)), binary, binary_sha256: sha256 };
      this.write(record, marked ? binary : undefined);
      await this.untilReady(child, log);
      this.write(record);
    } catch (error) {
      if (child !== undefined) {
        await this.endChild(child);
      }
      this.child = undefined;
      return failed(`the runner did not start: ${messageOf(error)}`);
    }
    this.child = undefined;
    const confirmed = await this.status();
    return confirmed.ok
      ? confirmed
      : failed(`the runner started and keeps running, but does not answer yet: ${confirmed.line}`);
  }

  /** Ends the starting `child`, whose daemon is not to run. */
  private async endChild(child: Child): Promise<void> {
    await this.terminate(
      () => (ended(child) ? "gone" : "running"),
      (signal) => child.process.kill(signal),
    );
  }

  /** The identity of the just spawned `child`; throws when it has ended or cannot be told. */
  private async identify(child: Child, log: string): Promise<ProcessIdentity> {
    const pid = child.process.pid;
    const identity = pid === undefined ? undefined : processIdentity(pid);
    if (identity !== undefined) {
      return identity;
    }
    throw (await holdsWithin(() => ended(child), ENDED_MS))
      ? this.endOf(child, log)
      : new Error("its process could not be identified");
  }

  /** Waits for the ready line of `child` in `log`; throws when it ends or takes too long. */
  private async untilReady(child: Child, log: string): Promise<void> {
    const isReady = () => logLines(log).some((line) => line.startsWith(READY_PREFIX));
    if (!(await holdsWithin(() => ended(child) || isReady(), this.timeouts.startTimeoutMs))) {
      throw new Error(`no ready line within ${seconds(this.timeouts.startTimeoutMs)}`);
    }
    if (ended(child)) {
      throw this.endOf(child, log);
    }
  }

  /** Why `child` ended: its failed spawn, or its last line. */
  private endOf(child: Child, log: string): Error {
    return child.spawnError ?? new Error(logLines(log).at(-1) ?? "it exited before its ready line");
  }

  /**
   * Spawns `binary` with `args` as this server's child. With a `log` it is a daemon:
   * detached, so it has its own session and process group, with its stderr in the log.
   */
  private spawnChild(binary: string, args: readonly string[], log?: string): Child {
    const stderr = log === undefined ? "ignore" : openSync(log, "wx");
    try {
      const spawned = spawn(binary, args, {
        cwd: this.paths.root,
        detached: log !== undefined,
        stdio: ["ignore", "ignore", stderr],
        env: process.env,
      });
      const child: Child = { process: spawned, spawnError: undefined };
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

  /** Stops the daemon `identity` names; no signal goes to another process with its pid. */
  private async stopDaemon(identity: ProcessIdentity): Promise<DaemonOutcome<"stopped">> {
    const end = await this.terminate(
      () => processState(identity),
      (signal) => {
        try {
          process.kill(identity.pid, signal);
        } catch {
          // It has just exited, or may not be signalled: the wait for its exit tells which.
        }
      },
    );
    if (end === "gone") {
      return { ok: true, value: "stopped" };
    }
    const pid = String(identity.pid);
    return {
      ok: false,
      line: `the runner did not stop: ${end === "running" ? `process ${pid} still runs` : `the system did not tell whether process ${pid} runs`}`,
    };
  }

  /**
   * Sends SIGTERM, then SIGKILL when the process has not gone after the stop timeout, each only
   * while `state` says that it runs. Answers the last state.
   */
  private async terminate(
    state: () => ProcessState,
    send: (signal: NodeJS.Signals) => unknown,
  ): Promise<ProcessState> {
    let last: ProcessState = "unknown";
    for (const signal of ["SIGTERM", "SIGKILL"] as const) {
      const sent = { done: false };
      const gone = () => {
        last = state();
        if (last === "running" && !sent.done) {
          sent.done = true;
          send(signal);
        }
        return last === "gone";
      };
      // SIGKILL never goes to a daemon that could not be sent SIGTERM first.
      if ((await holdsWithin(gone, this.timeouts.stopTimeoutMs)) || !sent.done) {
        break;
      }
    }
    return last;
  }
}
