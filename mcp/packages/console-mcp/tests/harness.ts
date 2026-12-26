import {
  chmodSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { join } from "node:path";
import { fileURLToPath } from "node:url";
import { create } from "@bufbuild/protobuf";
import { timestampFromMs } from "@bufbuild/protobuf/wkt";
import {
  DirectiveFenceSchema,
  LeaseStateSchema,
  RenewDirectivesResponseSchema,
  type DirectiveFence,
  type LeaseState as LeaseStateMessage,
  type RenewDirectivesResponse,
} from "@gen/mintswarm/control/v1/control_pb";
import {
  DirectiveSchema,
  DirectiveState,
  type Directive,
} from "@gen/mintswarm/control/v1/resources_pb";
import { JobKind } from "@gen/mintswarm/job/v1/job_pb";
import { Client } from "@modelcontextprotocol/sdk/client/index.js";
import { InMemoryTransport } from "@modelcontextprotocol/sdk/inMemory.js";
import type { ProcessIdentity } from "../src/identity.js";
import type { Scheduler, Slot } from "../src/leases.js";
import type { Limits } from "../src/limits.js";
import { createClients, SignIn } from "../src/plane.js";
import { startConsole, type Console } from "../src/server.js";
import { createTokenStore, type TokenStore } from "../src/token-store.js";
import type { FakeObserve } from "./fake-observe.js";

/** The repository root, whose `build/` the tests write under. */
const repositoryRoot = fileURLToPath(new URL("../../../../", import.meta.url));

/** The directory the tests' roots go under. */
export const TEST_DIR = join(repositoryRoot, "build", "cache", "console-mcp-test");

/** A fresh, empty root under `build/cache/console-mcp-test/`. */
export function temporaryRoot(): string {
  mkdirSync(TEST_DIR, { recursive: true });
  return mkdtempSync(join(TEST_DIR, "root-"));
}

/**
 * Writes a fake `mintswarm-runner` into `dir`: it prints `limits` as one JSON line, or, when
 * `limits` is null, one `wall-clock: ` stderr line and exits 2. It writes its arguments, one per
 * line, to `<dir>/runner-args`.
 */
export function fakeRunner(dir: string, limits: Readonly<Record<string, number>> | null): string {
  mkdirSync(dir, { recursive: true });
  const path = join(dir, "mintswarm-runner");
  const body =
    limits === null
      ? "echo 'wall-clock: no runner.yaml' >&2\nexit 2\n"
      : `printf '%s\\n' '${JSON.stringify(limits)}'\n`;
  writeFileSync(path, `#!/bin/sh\nprintf '%s\\n' "$@" > '${join(dir, "runner-args")}'\n${body}`);
  chmodSync(path, 0o755);
  return path;
}

/** Writes `line` to stderr as one line, as the console MCP's own `warn` does. */
export function warnLine(line: string): void {
  process.stderr.write(`${line.replace(/[\r\n]+/g, " ")}\n`);
}

/**
 * A token store that records its writes and can hold its reads or fail its writes, over another
 * store.
 */
export class RecordingStore implements TokenStore {
  /** How many `write` calls were made, failed ones included. */
  writes = 0;
  /** How many `read` calls were made. */
  reads = 0;
  /** Whether `write` throws instead of writing. */
  failWrites = false;
  private gate: Promise<void> | undefined;
  private reached: (() => void) | undefined;

  constructor(readonly inner: TokenStore) {}

  /**
   * Holds every `read` until `release` is called: `reached` settles once a read is held, and the
   * held read then reads the inner store as it is at the release.
   */
  holdReads(): { readonly reached: Promise<void>; readonly release: () => void } {
    let release = (): void => undefined;
    this.gate = new Promise<void>((resolve) => {
      release = () => {
        this.gate = undefined;
        resolve();
      };
    });
    const reached = new Promise<void>((resolve) => {
      this.reached = resolve;
    });
    return { reached, release };
  }

  async read(origin: string): Promise<string | undefined> {
    this.reads += 1;
    const gate = this.gate;
    if (gate !== undefined) {
      this.reached?.();
      await gate;
    }
    return this.inner.read(origin);
  }

  async write(origin: string, token: string): Promise<void> {
    this.writes += 1;
    if (this.failWrites) {
      throw new Error("the recording store refuses the write");
    }
    await this.inner.write(origin, token);
  }

  removeIf(origin: string, token: string): Promise<void> {
    return this.inner.removeIf(origin, token);
  }
}

/**
 * A file-only token store under `root`: its config directory is `<root>/config`, and its tool
 * path an empty `<root>/empty-bin`, so no keychain tool is ever found.
 */
export function fileStore(root: string): TokenStore {
  const empty = join(root, "empty-bin");
  mkdirSync(empty, { recursive: true });
  return createTokenStore({
    platform: process.platform,
    path: empty,
    configDir: join(root, "config"),
    warn: warnLine,
  });
}

/** The start every fake keychain tool shares: it records the call, then sleeps or fails if told. */
function fakeToolPrelude(state: string): string {
  return [
    "#!/bin/sh",
    `state='${state}'`,
    'call=$(mktemp "$state/calls/call.XXXXXX")',
    'printf \'%s\\n\' "$@" > "$call.argv"',
    'cat > "$call.stdin"',
    "key_of() { printf '%s' \"$1\" | od -An -tx1 | tr -d ' \\n'; }",
    'if [ -e "$state/sleep" ]; then exec sleep 30; fi',
    'hold() { if [ -e "$state/hold-lookup" ]; then : > "$state/held"; while [ -e "$state/hold-lookup" ]; do sleep 0.05; done; fi; }',
    'if [ -e "$state/fail" ]; then exit 1; fi',
    "",
  ].join("\n");
}

/** A fake `security`: `-i` reads its command from stdin, and entries are files by account. */
const FAKE_SECURITY = `
case "$1" in
  -i) set -- $(cat "$call.stdin") ;;
esac
cmd=$1
shift
account=""
secret=""
while [ $# -gt 0 ]; do
  case "$1" in
    -a) account=$2; shift 2 ;;
    -w) if [ $# -ge 2 ]; then secret=$2; shift 2; else shift; fi ;;
    -s) shift 2 ;;
    *) shift ;;
  esac
done
entry="$state/entries/$(key_of "$account")"
case "$cmd" in
  add-generic-password) printf '%s' "$secret" > "$entry" ;;
  find-generic-password) [ -e "$entry" ] || exit 44; out=$(cat "$entry"); hold; printf '%s\\n' "$out" ;;
  delete-generic-password) [ -e "$entry" ] || exit 44; rm "$entry" ;;
  *) exit 2 ;;
esac
`;

/** A fake `secret-tool`: `store` takes its stdin as the secret, and entries are files by origin. */
const FAKE_SECRET_TOOL = `
cmd=$1
shift
origin=""
while [ $# -gt 0 ]; do
  case "$1" in
    --label) shift 2 ;;
    origin) origin=$2; shift 2 ;;
    *) shift ;;
  esac
done
entry="$state/entries/$(key_of "$origin")"
case "$cmd" in
  store) cp "$call.stdin" "$entry" ;;
  lookup) [ -e "$entry" ] || exit 1; out=$(cat "$entry"); hold; printf '%s\\n' "$out" ;;
  clear) rm -f "$entry" ;;
  *) exit 2 ;;
esac
`;

/** One recorded call of a fake keychain tool. */
export interface ToolCall {
  readonly argv: readonly string[];
  readonly stdin: string;
}

/**
 * Fake `security` and `secret-tool` in `bin`, keeping their entries and the record of each call
 * under `state`. A `sleep` file in `state` makes every call sleep, and a `fail` file every call
 * exit 1, each after it is recorded. A `hold-lookup` file holds a lookup after it has read its
 * entry and before it prints it, until the file is removed.
 */
export class FakeKeychain {
  constructor(
    readonly bin: string,
    readonly state: string,
  ) {
    mkdirSync(bin, { recursive: true });
    mkdirSync(join(state, "calls"), { recursive: true });
    mkdirSync(join(state, "entries"), { recursive: true });
    for (const [name, body] of [
      ["security", FAKE_SECURITY],
      ["secret-tool", FAKE_SECRET_TOOL],
    ] as const) {
      writeFileSync(join(bin, name), fakeToolPrelude(state) + body);
      chmodSync(join(bin, name), 0o755);
    }
  }

  /** Makes every later call sleep past any limit, or stops that. */
  sleep(on: boolean): void {
    this.toggle("sleep", on);
  }

  /** Makes every later call exit 1, or stops that. */
  fail(on: boolean): void {
    this.toggle("fail", on);
  }

  /** Holds every later lookup after it reads its entry, until `releaseLookups`. */
  holdLookups(): void {
    this.toggle("hold-lookup", true);
  }

  /** Whether a lookup has been held since `holdLookups`. */
  heldLookup(): boolean {
    return existsSync(join(this.state, "held"));
  }

  /** Lets the held lookups print what they read. */
  releaseLookups(): void {
    this.toggle("hold-lookup", false);
  }

  /** The recorded calls, in no particular order. */
  calls(): ToolCall[] {
    const dir = join(this.state, "calls");
    return readdirSync(dir)
      .filter((name) => name.endsWith(".argv"))
      .map((name) => {
        const base = join(dir, name.slice(0, -".argv".length));
        const argv = readFileSync(`${base}.argv`, "utf8").split("\n").slice(0, -1);
        const stdin = existsSync(`${base}.stdin`) ? readFileSync(`${base}.stdin`, "utf8") : "";
        return { argv, stdin };
      });
  }

  /** The entry the fakes keep for `key`, the origin, or undefined when they keep none. */
  entry(key: string): string | undefined {
    const name = Buffer.from(key, "utf8").toString("hex");
    const path = join(this.state, "entries", name);
    return existsSync(path) ? readFileSync(path, "utf8") : undefined;
  }

  private toggle(name: string, on: boolean): void {
    const path = join(this.state, name);
    if (on) {
      writeFileSync(path, "");
    } else if (existsSync(path)) {
      rmSync(path);
    }
  }
}

/** A recorded arm or disarm of a slot. */
export type SchedulerEvent =
  | { readonly action: "arm"; readonly slot: Slot; readonly delayMs: number }
  | { readonly action: "disarm"; readonly slot: Slot };

/** A scheduler driven by hand: a settable clock, and slots fired by `fire`. */
export class ManualScheduler implements Scheduler {
  /** The clock, in milliseconds since the epoch. */
  time = Date.parse("2026-12-15T10:00:00Z");
  /** Every arm and disarm, in order. */
  readonly events: SchedulerEvent[] = [];
  private readonly armed = new Map<Slot, { delayMs: number; run: () => Promise<void> }>();

  now(): number {
    return this.time;
  }

  arm(slot: Slot, delayMs: number, run: () => Promise<void>): void {
    this.events.push({ action: "arm", slot, delayMs });
    this.armed.set(slot, { delayMs, run });
  }

  disarm(slot: Slot): void {
    this.events.push({ action: "disarm", slot });
    this.armed.delete(slot);
  }

  /** The delay `slot` is armed with, or undefined when it is not armed. */
  delay(slot: Slot): number | undefined {
    return this.armed.get(slot)?.delayMs;
  }

  /** Runs what `slot` is armed with, and waits for it; throws when it is not armed. */
  async fire(slot: Slot): Promise<void> {
    const armed = this.armed.get(slot);
    if (armed === undefined) {
      throw new Error(`${slot} is not armed`);
    }
    this.armed.delete(slot);
    await armed.run();
  }
}

/** The limits the tests hold with unless they say otherwise. */
export const LIMITS: Limits = {
  stages: new Map([
    ["implement", 30],
    ["review", 600],
  ]),
  default: 3600,
};

/** A started console MCP with an MCP client connected to it. */
export interface Session {
  readonly console: Console;
  /** The session token the console MCP holds. */
  readonly signIn: SignIn;
  /** The recording store over the root's file-only store. */
  readonly store: RecordingStore;
  readonly client: Client;
  readonly scheduler: ManualScheduler;
  /** Calls `name` and returns its one text block and whether it is an error. */
  call(name: string, args?: Record<string, unknown>): Promise<{ isError: boolean; text: string }>;
  /** Stops the leases and closes the client. */
  close(): Promise<void>;
}

/** The options a session starts with. */
export interface SessionOptions {
  readonly fake: FakeObserve;
  readonly root: string;
  readonly identity?: ProcessIdentity | undefined;
  readonly limits?: Limits | null;
  readonly scheduler?: ManualScheduler;
  /** The token store under the recorder; the root's file-only store unless set. */
  readonly store?: TokenStore;
  /** Whether to await `leases.start()`; true unless set. */
  readonly start?: boolean;
}

/** Starts a console MCP through `startConsole` on the fake, with an injected identity. */
export async function startSession(options: SessionOptions): Promise<Session> {
  const scheduler = options.scheduler ?? new ManualScheduler();
  const store = new RecordingStore(options.store ?? fileStore(options.root));
  const signIn = new SignIn({ store, origin: options.fake.url.origin, warn: warnLine });
  const composed = startConsole({
    root: options.root,
    identity: options.identity,
    scheduler,
    clients: createClients(options.fake.url, signIn),
    signIn,
    limits: options.limits === undefined ? LIMITS : options.limits,
  });
  const client = new Client({ name: "harness", version: "0.0.0" });
  const [clientSide, serverSide] = InMemoryTransport.createLinkedPair();
  await composed.mcp.connect(serverSide);
  await client.connect(clientSide);
  if (options.start !== false) {
    await composed.leases.start();
  }
  return {
    console: composed,
    signIn,
    store,
    client,
    scheduler,
    async call(name, args) {
      const result = await client.callTool(
        args === undefined ? { name } : { name, arguments: args },
      );
      const content = result.content as { type: string; text?: string }[];
      if (content.length !== 1 || content[0]?.type !== "text") {
        throw new Error(`${name} answered ${JSON.stringify(content)}`);
      }
      return { isError: result.isError === true, text: content[0].text ?? "" };
    },
    async close() {
      composed.leases.stop();
      await client.close();
    },
  };
}

/** A fence message. */
export function fence(job: string, attempt: string, leaseEpoch: bigint): DirectiveFence {
  return create(DirectiveFenceSchema, { job, attempt, leaseEpoch });
}

/** A held directive of `job` under `attempt` and `leaseEpoch`, of job kind `kind`. */
export function heldDirective(
  job: string,
  attempt: string,
  leaseEpoch: bigint,
  kind: JobKind,
  grantedAtMs: number,
): Directive {
  return create(DirectiveSchema, {
    job: { job, project: "mintswarm", kind: { kind: { case: "jobKind", value: kind } } },
    state: DirectiveState.HELD,
    attempt,
    leaseEpoch,
    grantedAt: timestampFromMs(grantedAtMs),
  });
}

/** A renewal answer: each lease renewed until `expiresAtMs` or revoked, and the held fences. */
export function renewal(options: {
  readonly renewed?: readonly DirectiveFence[];
  readonly revoked?: readonly DirectiveFence[];
  readonly held?: readonly DirectiveFence[];
  readonly expiresAtMs?: number;
  readonly renewAfterSeconds?: number;
}): RenewDirectivesResponse {
  const expiresAt = timestampFromMs(options.expiresAtMs ?? Date.parse("2026-12-15T11:00:00Z"));
  const leases: LeaseStateMessage[] = [
    ...(options.renewed ?? []).map((renewed) =>
      create(LeaseStateSchema, {
        fence: renewed,
        state: { case: "renewed", value: { expiresAt } },
      }),
    ),
    ...(options.revoked ?? []).map((revoked) =>
      create(LeaseStateSchema, { fence: revoked, state: { case: "revoked", value: {} } }),
    ),
  ];
  return create(RenewDirectivesResponseSchema, {
    leases,
    held: [...(options.held ?? [])],
    renewAfterSeconds: options.renewAfterSeconds ?? 20,
  });
}
