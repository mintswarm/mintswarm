import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import { createReadStream, mkdirSync, readFileSync, renameSync, writeFileSync } from "node:fs";
import { dirname } from "node:path";

/** A process by its pid and its start time, so a pid reused by another process does not match. */
export interface ProcessIdentity {
  readonly pid: number;
  /** The start time as the system reports it, compared as text. */
  readonly started: string;
}

/** The start time in `/proc/<pid>/stat`, field 22, read after the command's last `)`. */
function procStarted(pid: number): string | undefined {
  let stat: string;
  try {
    stat = readFileSync(`/proc/${String(pid)}/stat`, "utf8");
  } catch {
    return undefined;
  }
  // The fields after the command start at field 3, the state.
  const fields = stat
    .slice(stat.lastIndexOf(")") + 1)
    .trim()
    .split(/\s+/);
  const started = fields[22 - 3];
  return started === undefined || started === "" ? undefined : started;
}

/** The start time `ps -o lstart=` gives, in the C locale and in UTC, whatever the time zone is. */
function psStarted(pid: number): string | undefined {
  try {
    const started = execFileSync("ps", ["-o", "lstart=", "-p", String(pid)], {
      encoding: "utf8",
      env: { ...process.env, LC_ALL: "C", TZ: "UTC" },
      stdio: ["ignore", "pipe", "ignore"],
    }).trim();
    return started === "" ? undefined : started;
  } catch {
    return undefined;
  }
}

/**
 * The identity of process `pid`: on Linux from `/proc`, and elsewhere, or when `/proc` cannot be
 * read, from `ps`; undefined when neither can tell, as for a process that does not exist.
 */
export function processIdentity(pid: number): ProcessIdentity | undefined {
  const started = (process.platform === "linux" ? procStarted(pid) : undefined) ?? psStarted(pid);
  return started === undefined ? undefined : { pid, started };
}

/** Whether the process `identity` names still runs. */
export function isRunning(identity: ProcessIdentity): boolean {
  return processIdentity(identity.pid)?.started === identity.started;
}

/** The checkout's shared daemon, as its record names it: its process and its binary's content. */
export interface DaemonRecord extends ProcessIdentity {
  readonly binary_sha256: string;
}

/** Writes the daemon's record to `path`, through a temporary file renamed over it. */
export function writeRecord(path: string, record: DaemonRecord): void {
  mkdirSync(dirname(path), { recursive: true });
  const temporary = `${path}.${String(process.pid)}.tmp`;
  writeFileSync(temporary, `${JSON.stringify(record)}\n`);
  renameSync(temporary, path);
}

/**
 * The daemon the record at `path` names, if it still runs; a missing or malformed record, or one
 * whose process has gone, is no record.
 */
export function recordedDaemon(path: string): DaemonRecord | undefined {
  let stored: unknown;
  try {
    stored = JSON.parse(readFileSync(path, "utf8"));
  } catch {
    return undefined;
  }
  const { pid, started, binary_sha256 } = (stored ?? {}) as Partial<DaemonRecord>;
  // A pid below 1 would name a process group, or every process, when it is signalled.
  if (!Number.isInteger(pid) || pid === undefined || pid < 1) {
    return undefined;
  }
  if (typeof started !== "string" || typeof binary_sha256 !== "string") {
    return undefined;
  }
  const record = { pid, started, binary_sha256 };
  return isRunning(record) ? record : undefined;
}

/** The SHA-256 of the content of the binary at `path`, in hex; rejects when it cannot be read. */
export async function binarySha256(path: string): Promise<string> {
  const hash = createHash("sha256");
  for await (const chunk of createReadStream(path)) {
    hash.update(chunk as Buffer);
  }
  return hash.digest("hex");
}
