import { spawn, type ChildProcess } from "node:child_process";
import { createInterface } from "node:readline";
import { PlaneConnectionState } from "@gen/mintswarm/runner/local/v1/job_tools_pb";
import { callDaemon, type DaemonOutcome } from "@mintswarm/job-mcp/daemon";
import { RestartMarker, type ProcessIdentity } from "./marker.js";

/** The line the daemon writes on stderr once its socket is bound. */
const READY_PREFIX = "mintswarm-runner: running in ";

/** How long a failed start waits for the child's last stderr lines after its exit. */
const DRAIN_MS = 1_000;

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
  /** The restart record, `build/session-mcp/runner.json`, apart from the runner directory. */
  readonly marker: string;
}

/** How long the lifecycle waits for each step. */
export interface RunnerTimeouts {
  /** For the ready line after a spawn. */
  readonly startTimeoutMs: number;
  /** For the exit after SIGTERM, before SIGKILL is sent; the exit after SIGKILL is awaited. */
  readonly stopTimeoutMs: number;
  /** For each lifecycle `Status` call and `runner_status`. */
  readonly statusTimeoutMs: number;
  /** How long a start again after the server's restart keeps trying; no attempt begins after it. */
  readonly resumeTimeoutMs: number;
  /** The wait between two attempts of a start again. */
  readonly resumeRetryMs: number;
}

/** The daemon's status, as `runner_status`, `runner_start` and `runner_restart` answer it. */
export interface StatusAnswer {
  readonly runner_version: string;
  readonly plane_connection: string;
  readonly started_by_this_session: boolean;
}

/** One child daemon, from its spawn to its exit. */
interface Child {
  readonly process: ChildProcess;
  /** Resolves when the child has exited, or failed to spawn. */
  readonly exited: Promise<void>;
  /** Resolves when the child's stderr has ended. */
  readonly drained: Promise<void>;
  /** Resolves when the child has written its ready line. */
  readonly ready: Promise<void>;
  alive: boolean;
  lastLine: string;
  spawnError: Error | undefined;
  terminating: Promise<void> | undefined;
}

/** A refusal: the failure of `what`, because the session MCP is shutting down. */
function shuttingDown<T>(what: string): DaemonOutcome<T> {
  return { ok: false, line: `${what}: the session MCP is shutting down` };
}

/** A timer that resolves after `ms` unless it is cancelled first. */
function timer(ms: number): { readonly elapsed: Promise<void>; cancel(): void } {
  let handle: NodeJS.Timeout | undefined;
  const elapsed = new Promise<void>((resolve) => {
    handle = setTimeout(resolve, ms);
  });
  return {
    elapsed,
    cancel: () => {
      clearTimeout(handle);
    },
  };
}

/** Whether `promise` settles within `ms`. */
async function within(promise: Promise<void>, ms: number): Promise<boolean> {
  const limit = timer(ms);
  try {
    return await Promise.race([promise.then(() => true), limit.elapsed.then(() => false)]);
  } finally {
    limit.cancel();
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

/**
 * The runner daemon a session MCP owns: at most one child, started from the checkout's built
 * binary and stopped with SIGTERM, then SIGKILL. `start`, `stop`, `restart` and `resume` run one
 * at a time; `shutdown` bypasses them, refuses every pending and later one, and stops the child
 * at once. The server acts only on its own child: the runner itself still records no pid.
 *
 * The restart record names the process the server runs under, its parent, by pid and start time.
 * A start or restart that leaves this server's child running writes it, and a stop deletes it;
 * a shutdown leaves it, so a server restarted under the same parent, as on a plugin reload,
 * finds it at `resume` and starts the session's daemon again. A new session has another parent
 * and starts nothing.
 */
export class RunnerProcess {
  private child: Child | undefined;
  private chain: Promise<unknown> = Promise.resolve();
  private closing = false;
  private shutdownDone: Promise<void> | undefined;
  private readonly shutdownStarted: Promise<void>;
  private beginShutdown: () => void = () => undefined;

  private readonly marker: RestartMarker;

  constructor(
    private readonly paths: RunnerPaths,
    private readonly timeouts: RunnerTimeouts,
    private readonly identity?: ProcessIdentity,
  ) {
    this.marker = new RestartMarker(paths.marker);
    this.shutdownStarted = new Promise((resolve) => {
      this.beginShutdown = resolve;
    });
  }

  /** The pid of this server's running child, if it has one. */
  get pid(): number | undefined {
    return this.child?.process.pid;
  }

  /** Starts the daemon, or answers the status of this server's running one. */
  start(): Promise<DaemonOutcome<StatusAnswer>> {
    return this.serialise("the runner did not start", async () =>
      this.recorded(await this.startNow()),
    );
  }

  /**
   * Stops this server's daemon. When the restart record names this server's parent, it is
   * deleted first, whatever the outcome; a record another session wrote is left alone.
   */
  stop(): Promise<DaemonOutcome<"stopped">> {
    return this.serialise("the runner did not stop", () => {
      this.forget();
      return this.stopNow();
    });
  }

  /**
   * Starts the daemon again after this server's restart, when the restart record names its
   * parent: answers nothing when it does not. It tries until a start succeeds, a shutdown begins,
   * or the resume timeout has passed since it began, waiting between attempts while a daemon this
   * server did not start still answers, as the old server's daemon does while it stops, and after
   * any failed start, as on the lock that daemon still holds. No attempt begins after the timeout;
   * the last failure is then one stderr line, and the record stays.
   */
  resume(): Promise<DaemonOutcome<StatusAnswer> | undefined> {
    const what = "the session MCP did not start the runner again";
    if (this.closing) {
      return Promise.resolve(shuttingDown(what));
    }
    const run = this.chain.then(() =>
      this.closing ? shuttingDown<StatusAnswer>(what) : this.resumeNow(what),
    );
    this.chain = run.catch(() => undefined);
    return run;
  }

  /** Stops this server's daemon, if one runs, and starts the binary again. */
  restart(): Promise<DaemonOutcome<StatusAnswer>> {
    return this.serialise("the runner did not restart", async () => {
      const own = this.child;
      if (own === undefined) {
        const probe = await this.callStatus();
        if (probe.ok) {
          return { ok: false, line: "the running daemon was not started by this session" };
        }
      } else {
        await this.terminate(own);
      }
      // A shutdown that began while the old daemon stopped or the socket was probed wins.
      if (this.closing) {
        return shuttingDown("the runner did not restart");
      }
      return this.recorded(await this.startNow());
    });
  }

  /** The status of whatever daemon answers on the socket. */
  async status(): Promise<DaemonOutcome<StatusAnswer>> {
    const outcome = await this.callStatus();
    if (!outcome.ok) {
      return outcome;
    }
    return {
      ok: true,
      value: {
        runner_version: outcome.value.runner_version,
        plane_connection: outcome.value.plane_connection,
        started_by_this_session: this.child !== undefined,
      },
    };
  }

  /**
   * Refuses every pending and later lifecycle call and stops the child, whether it runs or still
   * waits for its ready line: SIGTERM, then SIGKILL after the stop timeout. It runs once, whoever
   * calls it, and makes no `Status` call.
   */
  shutdown(): Promise<void> {
    this.shutdownDone ??= (async () => {
      this.closing = true;
      this.beginShutdown();
      const child = this.child;
      if (child !== undefined) {
        await this.terminate(child);
      }
    })();
    return this.shutdownDone;
  }

  /** Sends SIGTERM to the child at once, if it is alive: the last resort on the process's exit. */
  killNow(): void {
    const child = this.child;
    if (child?.alive === true) {
      child.process.kill("SIGTERM");
    }
  }

  /**
   * Whether a shutdown has begun. A method, so a check after an `await` reads the flag afresh
   * rather than a value narrowed before it.
   */
  private isClosing(): boolean {
    return this.closing;
  }

  /** The loop of `resume`, run in turn with the other lifecycle calls. */
  private async resumeNow(what: string): Promise<DaemonOutcome<StatusAnswer> | undefined> {
    if (!this.marker.matches(this.identity)) {
      return undefined;
    }
    const begun = Date.now();
    let last: string;
    for (;;) {
      const probe = await this.callStatus();
      if (this.isClosing()) {
        return shuttingDown(what);
      }
      if (probe.ok && this.child === undefined) {
        last = "the running daemon was not started by this session";
      } else {
        const started = this.recorded(await this.startNow());
        if (started.ok || this.isClosing()) {
          return started.ok ? started : shuttingDown(what);
        }
        last = started.line;
      }
      const pause = timer(this.timeouts.resumeRetryMs);
      const event = await Promise.race([
        pause.elapsed.then(() => "retry" as const),
        this.shutdownStarted.then(() => "shutdown" as const),
      ]);
      pause.cancel();
      if (event === "shutdown") {
        return shuttingDown(what);
      }
      if (Date.now() - begun >= this.timeouts.resumeTimeoutMs) {
        const line = `${what}: ${last}`;
        process.stderr.write(`${line}\n`);
        return { ok: false, line };
      }
    }
  }

  /** Writes the restart record after a start that left this server's child running. */
  private recorded(outcome: DaemonOutcome<StatusAnswer>): DaemonOutcome<StatusAnswer> {
    if (outcome.ok && outcome.value.started_by_this_session && this.identity !== undefined) {
      try {
        this.marker.write(this.identity);
      } catch (error) {
        process.stderr.write(
          `the session MCP could not write its restart record ${this.paths.marker}: ${messageOf(error)}\n`,
        );
      }
    }
    return outcome;
  }

  /** Deletes the restart record when it names this server's parent; a failure is one stderr line. */
  private forget(): void {
    if (!this.marker.matches(this.identity)) {
      return;
    }
    try {
      this.marker.remove();
    } catch (error) {
      process.stderr.write(
        `the session MCP could not delete its restart record ${this.paths.marker}: ${messageOf(error)}\n`,
      );
    }
  }

  /** Runs `step` after every lifecycle call before it, refusing it once shutting down. */
  private serialise<T>(
    what: string,
    step: () => Promise<DaemonOutcome<T>>,
  ): Promise<DaemonOutcome<T>> {
    if (this.closing) {
      return Promise.resolve(shuttingDown(what));
    }
    const run = this.chain.then(() => (this.closing ? shuttingDown<T>(what) : step()));
    this.chain = run.catch(() => undefined);
    return run;
  }

  /** One lifecycle `Status` call, bound by the Status deadline. */
  private async callStatus(): Promise<
    DaemonOutcome<{ runner_version: string; plane_connection: string }>
  > {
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

  private async startNow(): Promise<DaemonOutcome<StatusAnswer>> {
    // Checked right before the spawn, so no daemon is spawned once a shutdown has begun.
    if (this.closing) {
      return shuttingDown("the runner did not start");
    }
    if (this.child !== undefined) {
      return this.status();
    }
    const child = this.spawnChild();
    const limit = timer(this.timeouts.startTimeoutMs);
    const event = await Promise.race([
      child.ready.then(() => "ready" as const),
      child.exited.then(() => "exited" as const),
      limit.elapsed.then(() => "timeout" as const),
      this.shutdownStarted.then(() => "shutdown" as const),
    ]);
    limit.cancel();
    switch (event) {
      case "shutdown":
        return shuttingDown("the runner did not start");
      case "exited": {
        if (child.spawnError !== undefined) {
          return { ok: false, line: `the runner did not start: ${child.spawnError.message}` };
        }
        await within(child.drained, DRAIN_MS);
        const why = child.lastLine === "" ? "it exited before its ready line" : child.lastLine;
        return { ok: false, line: `the runner did not start: ${why}` };
      }
      case "timeout":
        await this.terminate(child);
        return {
          ok: false,
          line: `the runner did not start: no ready line within ${seconds(this.timeouts.startTimeoutMs)}`,
        };
      case "ready":
        break;
      default: {
        const unreachable: never = event;
        throw new Error(`Unhandled: ${String(unreachable)}`);
      }
    }
    const confirmed = await this.callStatus();
    if (this.isClosing()) {
      return shuttingDown("the runner did not start");
    }
    if (!confirmed.ok) {
      await this.terminate(child);
      return confirmed;
    }
    return { ok: true, value: { ...confirmed.value, started_by_this_session: true } };
  }

  private async stopNow(): Promise<DaemonOutcome<"stopped">> {
    const own = this.child;
    if (own === undefined) {
      const probe = await this.callStatus();
      if (probe.ok) {
        return { ok: false, line: "the running daemon was not started by this session" };
      }
      return probe;
    }
    await this.terminate(own);
    if (this.closing) {
      return shuttingDown("the runner did not stop");
    }
    const confirm = await this.callStatus();
    if (confirm.ok) {
      return { ok: false, line: "the runner did not stop: another daemon answers on the socket" };
    }
    return { ok: true, value: "stopped" };
  }

  /** Spawns the binary in the runner directory and makes it this server's child. */
  private spawnChild(): Child {
    const spawned = spawn(this.paths.binary, ["--work-dir", this.paths.runnerDir, "run"], {
      cwd: this.paths.root,
      stdio: ["ignore", "ignore", "pipe"],
      env: process.env,
    });
    let exit: () => void = () => undefined;
    let drain: () => void = () => undefined;
    let isReady: () => void = () => undefined;
    const child: Child = {
      process: spawned,
      exited: new Promise((resolve) => {
        exit = resolve;
      }),
      drained: new Promise((resolve) => {
        drain = resolve;
      }),
      ready: new Promise((resolve) => {
        isReady = resolve;
      }),
      alive: true,
      lastLine: "",
      spawnError: undefined,
      terminating: undefined,
    };
    const ended = () => {
      child.alive = false;
      if (this.child === child) {
        this.child = undefined;
      }
      exit();
    };
    spawned.once("exit", ended);
    spawned.on("error", (error) => {
      if (spawned.pid === undefined) {
        child.spawnError = error;
        drain();
        ended();
      }
    });
    const lines = createInterface({ input: spawned.stderr });
    lines.on("line", (line) => {
      process.stderr.write(`${line}\n`);
      child.lastLine = line;
      if (line.startsWith(READY_PREFIX)) {
        isReady();
      }
    });
    lines.once("close", drain);
    this.child = child;
    return child;
  }

  /** Stops `child`: SIGTERM, then SIGKILL when it is still alive after the stop timeout. */
  private terminate(child: Child): Promise<void> {
    child.terminating ??= (async () => {
      if (!child.alive) {
        return;
      }
      child.process.kill("SIGTERM");
      if (await within(child.exited, this.timeouts.stopTimeoutMs)) {
        return;
      }
      child.process.kill("SIGKILL");
      await child.exited;
    })();
    return child.terminating;
  }
}
