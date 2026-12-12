import { execFileSync } from "node:child_process";
import { mkdirSync, readFileSync, renameSync, rmSync, writeFileSync } from "node:fs";
import { dirname } from "node:path";

/**
 * A process as the restart record names it: its pid and its start time, so a pid reused by
 * another process does not match.
 */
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

/** The start time `ps -o lstart=` gives, in the C locale. */
function psStarted(pid: number): string | undefined {
  try {
    const started = execFileSync("ps", ["-o", "lstart=", "-p", String(pid)], {
      encoding: "utf8",
      env: { ...process.env, LC_ALL: "C" },
      stdio: ["ignore", "pipe", "ignore"],
    }).trim();
    return started === "" ? undefined : started;
  } catch {
    return undefined;
  }
}

/**
 * The identity of process `pid`, by default this process's parent: on Linux from `/proc`, and
 * elsewhere, or when `/proc` cannot be read, from `ps`; undefined when neither can tell, as for a
 * process that does not exist.
 */
export function parentIdentity(pid: number = process.ppid): ProcessIdentity | undefined {
  const started = (process.platform === "linux" ? procStarted(pid) : undefined) ?? psStarted(pid);
  return started === undefined ? undefined : { pid, started };
}

/** The record's form on disk. */
interface StoredRecord {
  readonly parent_pid: number;
  readonly parent_started: string;
}

/**
 * The session MCP's restart record: the process this server runs under, written when it started
 * the session's daemon, so a server restarted under the same process starts it again.
 */
export class RestartMarker {
  constructor(private readonly path: string) {}

  /** Writes the record for `identity`, through a temporary file renamed over it. */
  write(identity: ProcessIdentity): void {
    mkdirSync(dirname(this.path), { recursive: true });
    const temporary = `${this.path}.${String(process.pid)}.tmp`;
    const record: StoredRecord = { parent_pid: identity.pid, parent_started: identity.started };
    writeFileSync(temporary, `${JSON.stringify(record)}\n`);
    renameSync(temporary, this.path);
  }

  /** Deletes the record; a missing one is no failure. */
  remove(): void {
    rmSync(this.path, { force: true });
  }

  /** Whether the record names `identity`; a missing or malformed record, or no identity, does not. */
  matches(identity: ProcessIdentity | undefined): boolean {
    if (identity === undefined) {
      return false;
    }
    let record: unknown;
    try {
      record = JSON.parse(readFileSync(this.path, "utf8"));
    } catch {
      return false;
    }
    const { parent_pid: pid, parent_started: started } = (record ?? {}) as Partial<StoredRecord>;
    return pid === identity.pid && started === identity.started;
  }
}
