import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { createReadStream, mkdirSync, readFileSync, renameSync, writeFileSync } from "node:fs";
import { dirname } from "node:path";
import { DatabaseSync } from "node:sqlite";
import { setTimeout as sleep } from "node:timers/promises";

/** A process by its pid and its start time, so a pid reused by another process does not match. */
export interface ProcessIdentity {
  readonly pid: number;
  /** The start time as the system reports it, compared as text. */
  readonly started: string;
}

/**
 * What the system says about a pid: the process's start time, `gone` when there is no such process
 * or only its remains, a zombie, and `unknown` when it could not be asked.
 */
type Found = { readonly started: string } | "gone" | "unknown";

/** Reads a process's state letters and start time: a zombie or dead one is gone. */
function found(state: string | undefined, started: string | undefined): Found {
  if (state === undefined || started === undefined || started === "") {
    return "unknown";
  }
  return /^[ZX]/i.test(state) ? "gone" : { started };
}

/** Reads `/proc/<pid>/stat`: the state is field 3 and the start time field 22. */
export function parseProcStat(stat: string): Found {
  // The fields after the command's last `)` start at field 3.
  const fields = stat
    .slice(stat.lastIndexOf(")") + 1)
    .trim()
    .split(/\s+/);
  return found(fields[0], fields[22 - 3]);
}

/** Reads the line of `ps -o stat= -o lstart=`: the state, then the start time. */
export function parsePs(line: string): Found {
  const [, state, started] = /^(\S+)\s+(.*)$/.exec(line.trim()) ?? [];
  return found(state, started);
}

/** Whether the system knows no process `pid`. */
function noSuchProcess(pid: number): boolean {
  try {
    process.kill(pid, 0);
    return false;
  } catch (error) {
    return (error as NodeJS.ErrnoException).code === "ESRCH";
  }
}

/**
 * Asks about `pid`: on Linux `/proc`, and elsewhere, or when `/proc` cannot be read, `ps` in the C
 * locale and in UTC, so the start time reads the same whatever the time zone is.
 */
function find(pid: number): Found {
  if (noSuchProcess(pid)) {
    return "gone";
  }
  if (process.platform === "linux") {
    try {
      return parseProcStat(readFileSync(`/proc/${String(pid)}/stat`, "utf8"));
    } catch {
      // `ps` is asked instead.
    }
  }
  try {
    return parsePs(
      execFileSync("ps", ["-o", "stat=", "-o", "lstart=", "-p", String(pid)], {
        encoding: "utf8",
        env: { ...process.env, LC_ALL: "C", TZ: "UTC" },
        stdio: ["ignore", "pipe", "ignore"],
      }),
    );
  } catch {
    // `ps` also fails for a process that has exited since.
    return noSuchProcess(pid) ? "gone" : "unknown";
  }
}

/** The identity of process `pid`; undefined when it has gone or the system could not be asked. */
export function processIdentity(pid: number): ProcessIdentity | undefined {
  const process = find(pid);
  return typeof process === "string" ? undefined : { pid, started: process.started };
}

/** Whether a process runs, has gone, or could not be told. */
export type ProcessState = "running" | "gone" | "unknown";

/** The state of the process `identity` names; another process with its pid means it has gone. */
export function processState(identity: ProcessIdentity): ProcessState {
  const process = find(identity.pid);
  if (typeof process === "string") {
    return process;
  }
  return process.started === identity.started ? "running" : "gone";
}

/** The checkout's shared daemon, as its record names it: its process and the binary it runs. */
export interface DaemonRecord extends ProcessIdentity {
  /** The binary's resolved path. */
  readonly binary: string;
  /** The binary's content at the start. */
  readonly binary_sha256: string;
  /**
   * The mark of a replacement: the path of the new binary. It stands exactly while the old daemon
   * has been told to stop and no new one has written its ready line.
   */
  readonly replacing?: string;
}

/** Writes the daemon's record to `path`, through a temporary file renamed over it. */
export function writeRecord(path: string, record: DaemonRecord): void {
  mkdirSync(dirname(path), { recursive: true });
  const temporary = `${path}.${String(process.pid)}.tmp`;
  writeFileSync(temporary, `${JSON.stringify(record)}\n`);
  renameSync(temporary, path);
}

/** SQLite's result code for a lock another connection holds. */
const SQLITE_BUSY = 5;

/** How often a wait for the lock tries again. */
const LOCK_POLL_MS = 50;

/**
 * Takes the exclusive lock at `path` between every session MCP of the checkout, and answers its
 * release, or undefined when another holds it for longer than `ms`. It is SQLite's lock on an
 * empty database that is never written: the system frees it when its holder dies, and a process
 * the holder has spawned does not inherit it.
 */
export async function acquireLock(path: string, ms: number): Promise<(() => void) | undefined> {
  mkdirSync(dirname(path), { recursive: true });
  const deadline = Date.now() + ms;
  const database = new DatabaseSync(path, { timeout: 0 });
  const release = () => {
    database.close();
  };
  for (;;) {
    try {
      database.exec("BEGIN EXCLUSIVE");
      return release;
    } catch (error) {
      if ((error as { errcode?: number }).errcode !== SQLITE_BUSY) {
        release();
        throw error;
      }
    }
    if (Date.now() >= deadline) {
      release();
      return undefined;
    }
    await sleep(LOCK_POLL_MS);
  }
}

/** The record at `path`, whether or not its daemon still runs; a malformed one is none. */
export function readRecord(path: string): DaemonRecord | undefined {
  let stored: unknown;
  try {
    stored = JSON.parse(readFileSync(path, "utf8"));
  } catch {
    return undefined;
  }
  const { pid, started, binary, binary_sha256, replacing } = (stored ??
    {}) as Partial<DaemonRecord>;
  // A pid below 1 would name a process group, or every process, when it is signalled.
  if (pid === undefined || !Number.isInteger(pid) || pid < 1) {
    return undefined;
  }
  if (
    typeof started !== "string" ||
    typeof binary !== "string" ||
    typeof binary_sha256 !== "string"
  ) {
    return undefined;
  }
  const record = { pid, started, binary, binary_sha256 };
  return typeof replacing === "string" ? { ...record, replacing } : record;
}

/** The SHA-256 of the content of the binary at `path`, in hex; rejects when it cannot be read. */
export async function binarySha256(path: string): Promise<string> {
  const hash = createHash("sha256");
  for await (const chunk of createReadStream(path)) {
    hash.update(chunk as Buffer);
  }
  return hash.digest("hex");
}
