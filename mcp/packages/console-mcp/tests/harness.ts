import { chmodSync, mkdirSync, mkdtempSync, writeFileSync } from "node:fs";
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
import { createClients } from "../src/plane.js";
import { startConsole, type Console } from "../src/server.js";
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
  /** Whether to await `leases.start()`; true unless set. */
  readonly start?: boolean;
}

/** Starts a console MCP through `startConsole` on the fake, with an injected identity. */
export async function startSession(options: SessionOptions): Promise<Session> {
  const scheduler = options.scheduler ?? new ManualScheduler();
  const composed = startConsole({
    root: options.root,
    identity: options.identity,
    scheduler,
    clients: createClients(options.fake.url),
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
