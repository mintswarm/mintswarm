import { execFileSync } from "node:child_process";
import { mkdirSync, readFileSync, renameSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";

/**
 * A process as the session record names it: its pid and its start time, so a pid reused by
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
 * elsewhere, or when `/proc` cannot be read, from `ps`; undefined when neither can tell.
 */
export function parentIdentity(pid: number = process.ppid): ProcessIdentity | undefined {
  const started = (process.platform === "linux" ? procStarted(pid) : undefined) ?? psStarted(pid);
  return started === undefined ? undefined : { pid, started };
}

/** `bytes` as canonical lower-case hyphenated UUID text. */
function uuidText(bytes: Uint8Array): string {
  const hex = Array.from(bytes, (byte) => byte.toString(16).padStart(2, "0")).join("");
  return [
    hex.slice(0, 8),
    hex.slice(8, 12),
    hex.slice(12, 16),
    hex.slice(16, 20),
    hex.slice(20, 32),
  ].join("-");
}

/** A UUIDv7 for the time `now`, in milliseconds since the epoch, with random bits from `crypto`. */
export function uuidv7(now: number = Date.now()): string {
  const bytes = crypto.getRandomValues(new Uint8Array(16));
  for (let index = 0; index < 6; index += 1) {
    bytes[index] = Math.floor(now / 2 ** (8 * (5 - index))) % 256;
  }
  bytes[6] = ((bytes[6] ?? 0) & 0x0f) | 0x70;
  bytes[8] = ((bytes[8] ?? 0) & 0x3f) | 0x80;
  return uuidText(bytes);
}

/** A fresh `request_id`: a random UUID in lower-case text. */
export function requestId(): string {
  return crypto.randomUUID();
}

/** A held lease's fence: the job, the lease's attempt and its epoch. */
export interface Fence {
  readonly job: string;
  readonly attempt: string;
  readonly leaseEpoch: bigint;
}

/** The text that tells fences apart. */
export function fenceKey(fence: Fence): string {
  return `${fence.job}/${fence.attempt}/${String(fence.leaseEpoch)}`;
}

/** What the record keeps of one held fence. */
export interface Hold {
  readonly attempt: string;
  readonly leaseEpoch: bigint;
  /** The job's kind, a `JobKind` value name, or empty when it is none. */
  readonly kind: string;
  /** When the hold limit ends, in milliseconds since the epoch. */
  readonly deadline: number;
}

/** A fence as the record stores it. */
interface StoredFence {
  readonly job: string;
  readonly attempt: string;
  readonly lease_epoch: string;
}

/** A hold as the record stores it. */
interface StoredHold {
  readonly attempt: string;
  readonly lease_epoch: string;
  readonly kind: string;
  readonly deadline: string;
}

/** The record's form on disk. */
interface StoredRecord {
  readonly session: string;
  readonly parent_pid: number;
  readonly parent_started: string;
  readonly holds: Readonly<Record<string, StoredHold>>;
  readonly given_up: readonly StoredFence[];
}

/** Canonical UUID text of any version. */
const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;

/** Whether `value` is a non-null object. */
function isObject(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

/** A stored epoch read back, or undefined when it is not decimal text. */
function readEpoch(value: unknown): bigint | undefined {
  return typeof value === "string" && /^\d+$/.test(value) ? BigInt(value) : undefined;
}

/** A stored fence read back, or undefined when it is malformed. */
function readFence(value: unknown): Fence | undefined {
  if (
    !isObject(value) ||
    typeof value["job"] !== "string" ||
    typeof value["attempt"] !== "string"
  ) {
    return undefined;
  }
  const leaseEpoch = readEpoch(value["lease_epoch"]);
  return leaseEpoch === undefined
    ? undefined
    : { job: value["job"], attempt: value["attempt"], leaseEpoch };
}

/** A stored hold read back, or undefined when it is malformed. */
function readHold(value: unknown): Hold | undefined {
  if (
    !isObject(value) ||
    typeof value["attempt"] !== "string" ||
    typeof value["kind"] !== "string" ||
    typeof value["deadline"] !== "string"
  ) {
    return undefined;
  }
  const leaseEpoch = readEpoch(value["lease_epoch"]);
  const deadline = Date.parse(value["deadline"]);
  return leaseEpoch === undefined || Number.isNaN(deadline)
    ? undefined
    : { attempt: value["attempt"], leaseEpoch, kind: value["kind"], deadline };
}

/** The parts of a record read back, or undefined when the record is malformed. */
function readRecord(
  value: unknown,
  identity: ProcessIdentity,
): { session: string; holds: Map<string, Hold>; givenUp: Fence[] } | undefined {
  if (
    !isObject(value) ||
    typeof value["session"] !== "string" ||
    !UUID.test(value["session"]) ||
    value["parent_pid"] !== identity.pid ||
    value["parent_started"] !== identity.started ||
    !isObject(value["holds"]) ||
    !Array.isArray(value["given_up"])
  ) {
    return undefined;
  }
  const holds = new Map<string, Hold>();
  for (const [job, stored] of Object.entries(value["holds"])) {
    const hold = readHold(stored);
    if (hold === undefined) {
      return undefined;
    }
    holds.set(job, hold);
  }
  const givenUp: Fence[] = [];
  for (const stored of value["given_up"] as unknown[]) {
    const fence = readFence(stored);
    if (fence === undefined) {
      return undefined;
    }
    givenUp.push(fence);
  }
  return { session: value["session"], holds, givenUp };
}

/** `started` made safe for a file name: every character outside `[A-Za-z0-9._-]` becomes `_`. */
function safeName(started: string): string {
  return started.replace(/[^A-Za-z0-9._-]/g, "_");
}

/** The record's path under `root` for `identity`. */
export function recordPath(root: string, identity: ProcessIdentity): string {
  return join(
    root,
    "build",
    "console-mcp",
    "sessions",
    `${String(identity.pid)}-${safeName(identity.started)}.json`,
  );
}

/**
 * The console MCP's session record: the `session:` identity it holds leases as, kept for the
 * Claude Code process it runs under, with each held fence's hold-limit deadline and the fences it
 * gave up. A server restarted under the same process keeps its identity; one under another process
 * gets a new one. With no parent identity there is no record, and nothing is written.
 */
export class SessionRecord {
  private constructor(
    /** The session's UUID. */
    readonly session: string,
    private readonly path: string | undefined,
    private readonly identity: ProcessIdentity | undefined,
    private readonly holdsByJob: Map<string, Hold>,
    private givenUpFences: Fence[],
  ) {}

  /**
   * The record of `identity` under `root`, loaded, or created with a new UUIDv7 and written when it
   * is missing or malformed; with no identity, a fresh UUID and no record.
   */
  static open(root: string, identity: ProcessIdentity | undefined): SessionRecord {
    if (identity === undefined) {
      return new SessionRecord(uuidv7(), undefined, undefined, new Map(), []);
    }
    const path = recordPath(root, identity);
    let stored: unknown;
    try {
      stored = JSON.parse(readFileSync(path, "utf8"));
    } catch {
      stored = undefined;
    }
    const read = readRecord(stored, identity);
    if (read !== undefined) {
      return new SessionRecord(read.session, path, identity, read.holds, read.givenUp);
    }
    const record = new SessionRecord(uuidv7(), path, identity, new Map(), []);
    record.write();
    return record;
  }

  /** The held fences' holds, by job. */
  holds(): ReadonlyMap<string, Hold> {
    return this.holdsByJob;
  }

  /** The fences given up. */
  givenUp(): readonly Fence[] {
    return this.givenUpFences;
  }

  /** Records the hold of `job` and writes the record. */
  setHold(job: string, hold: Hold): void {
    this.holdsByJob.set(job, hold);
    this.write();
  }

  /** Drops the hold of `job`, if any, and writes the record. */
  dropHold(job: string): void {
    if (this.holdsByJob.delete(job)) {
      this.write();
    }
  }

  /** Replaces the fences given up and writes the record. */
  setGivenUp(fences: readonly Fence[]): void {
    this.givenUpFences = [...fences];
    this.write();
  }

  /**
   * Writes the record through a temporary file renamed over it. A failed write is one stderr line,
   * so a restart may then miss the change, and the server goes on.
   */
  private write(): void {
    if (this.path === undefined || this.identity === undefined) {
      return;
    }
    const record: StoredRecord = {
      session: this.session,
      parent_pid: this.identity.pid,
      parent_started: this.identity.started,
      holds: Object.fromEntries(
        [...this.holdsByJob].map(([job, hold]) => [
          job,
          {
            attempt: hold.attempt,
            lease_epoch: String(hold.leaseEpoch),
            kind: hold.kind,
            deadline: new Date(hold.deadline).toISOString(),
          },
        ]),
      ),
      given_up: this.givenUpFences.map((fence) => ({
        job: fence.job,
        attempt: fence.attempt,
        lease_epoch: String(fence.leaseEpoch),
      })),
    };
    const temporary = `${this.path}.${String(process.pid)}.tmp`;
    try {
      mkdirSync(dirname(this.path), { recursive: true });
      writeFileSync(temporary, `${JSON.stringify(record)}\n`);
      renameSync(temporary, this.path);
    } catch (error) {
      process.stderr.write(
        `console-mcp: cannot write the session record: ${String(error).replace(/[\r\n]+/g, " ")}\n`,
      );
    }
  }
}
