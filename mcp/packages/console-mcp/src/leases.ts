import { create } from "@bufbuild/protobuf";
import { timestampMs } from "@bufbuild/protobuf/wkt";
import { Code, ConnectError } from "@connectrpc/connect";
import {
  DirectiveFenceSchema,
  type DirectiveFence,
  type ReleaseDirectiveResponse,
  type RenewDirectivesResponse,
} from "@gen/mintswarm/control/v1/control_pb";
import type { Directive, JobKindRef } from "@gen/mintswarm/control/v1/resources_pb";
import { JobKindSchema } from "@gen/mintswarm/job/v1/job_pb";
import { refusalOf } from "./errors.js";
import { fenceKey, requestId, type Fence, type SessionRecord } from "./identity.js";
import { holdLimitSeconds, type Limits } from "./limits.js";
import type { Clients } from "./plane.js";

/**
 * The only timers the console MCP runs: the lease renewal, the hold limit, and the lifetime of a
 * login's and of a fresh sign-in's loopback listener.
 */
export type Slot = "renewal" | "hold-limit" | "login-redirect" | "fresh-sign-in-redirect";

/**
 * The clock and the timers. Arming a slot replaces what it held; disarming an empty slot is
 * no failure.
 */
export interface Scheduler {
  /** The time, in milliseconds since the epoch. */
  now(): number;
  arm(slot: Slot, delayMs: number, run: () => Promise<void>): void;
  disarm(slot: Slot): void;
}

/**
 * The longest delay a Node timer takes, 2^31 - 1 ms: a longer one would fire at once. A capped
 * timer fires early, and the slot's owner arms it again for what is left.
 */
const MAX_DELAY_MS = 2_147_483_647;

/** The scheduler over the system clock; its timers do not keep the process alive. */
export const systemScheduler: Scheduler = (() => {
  const timers = new Map<Slot, NodeJS.Timeout>();
  return {
    now: () => Date.now(),
    arm(slot, delayMs, run) {
      clearTimeout(timers.get(slot));
      const timer = setTimeout(
        () => {
          timers.delete(slot);
          void run();
        },
        Math.min(MAX_DELAY_MS, Math.max(0, delayMs)),
      );
      timer.unref();
      timers.set(slot, timer);
    },
    disarm(slot) {
      clearTimeout(timers.get(slot));
      timers.delete(slot);
    },
  };
})();

/**
 * A lease as the console MCP reports it: still held, answered revoked by a renewal, or unknown
 * when no renewal could tell.
 */
export type LeaseState = "held" | "revoked" | "unknown";

/** A scheduled renewal's outcome: whether the plane answered it. */
export interface RenewalOutcome {
  readonly answered: boolean;
}

/** How the hold limit's own `timed_out` release ended. */
export type HoldLimitRelease =
  | { readonly released: true; readonly response: ReleaseDirectiveResponse }
  | { readonly released: false };

/** The interval until any renewal answers one, the contract's third of a 60 s lease. */
const DEFAULT_RENEW_AFTER_SECONDS = 20;

/** The lease is this many renewal intervals, by the contract. */
const INTERVALS_PER_LEASE = 3;

/** How many times the hold limit tries its `timed_out` release. */
const TIMED_OUT_ATTEMPTS = 3;

/** One fence held. */
interface Held {
  readonly fence: Fence;
  readonly kind: string;
  /** When the hold limit ends, in milliseconds since the epoch. */
  readonly deadline: number;
  /** When the lease expires unless renewed, by the plane's last answer or the fallback. */
  expiresAt: number;
}

/** The `JobKind` value name of a job kind, or empty for an interaction kind or none. */
export function kindName(kind: JobKindRef | undefined): string {
  if (kind?.kind.case !== "jobKind") {
    return "";
  }
  const number: number = kind.kind.value;
  return JobKindSchema.values.find((value) => value.number === number)?.name ?? "";
}

/** The fence a held directive carries. */
export function fenceOf(directive: Directive): Fence {
  return {
    job: directive.job?.job ?? "",
    attempt: directive.attempt,
    leaseEpoch: directive.leaseEpoch,
  };
}

/** `fence` as the Control API takes it. */
export function fenceMessage(fence: Fence): DirectiveFence {
  return create(DirectiveFenceSchema, {
    job: fence.job,
    attempt: fence.attempt,
    leaseEpoch: fence.leaseEpoch,
  });
}

/** The fence of a message. */
function fenceFrom(message: DirectiveFence): Fence {
  return { job: message.job, attempt: message.attempt, leaseEpoch: message.leaseEpoch };
}

/** The options `Leases` is made from. */
export interface LeasesOptions {
  readonly session: string;
  readonly record: SessionRecord;
  readonly scheduler: Scheduler;
  readonly clients: Clients;
  /** The hold limits, or null when `tool wall-clock` could not be read. */
  readonly limits: Limits | null;
}

/**
 * The directive leases this session holds. It renews them every `renew_after_seconds`, adopts
 * the fences a renewal lists as held, drops a fence a renewal answers revoked, and gives a fence
 * up past its hold limit with a `timed_out` release. A given-up fence is never renewed or
 * adopted again. Its only timers are the scheduler's two slots.
 */
export class Leases {
  private readonly session: string;
  private readonly record: SessionRecord;
  private readonly scheduler: Scheduler;
  private readonly clients: Clients;
  private readonly limits: Limits | null;
  /** The held fences, by job. */
  private readonly held = new Map<string, Held>();
  /** The given-up fences, by key. */
  private readonly givenUp = new Map<string, Fence>();
  /**
   * The hold limit's releases, by fence key. Entries stay for the life of the process, since a
   * release may ask for one after a renewal has pruned its fence. A job's lease epoch only grows,
   * so an entry never matches a later grant.
   */
  private readonly releases = new Map<string, Promise<HoldLimitRelease>>();
  private renewAfterSeconds: number | undefined;
  private waiters: ((outcome: RenewalOutcome) => void)[] = [];
  private renewalArmed = false;
  /** The deadline the hold-limit slot is armed for, or undefined when it is not armed. */
  private holdLimitAt: number | undefined;
  private stopped = false;
  /** Whether the start renewal failed and no renewal has answered since. */
  private startPending = false;

  constructor(options: LeasesOptions) {
    this.session = options.session;
    this.record = options.record;
    this.scheduler = options.scheduler;
    this.clients = options.clients;
    this.limits = options.limits;
    for (const fence of this.record.givenUp()) {
      this.givenUp.set(fenceKey(fence), fence);
    }
  }

  /** The scheduler's time, in milliseconds since the epoch. */
  now(): number {
    return this.scheduler.now();
  }

  /** Whether a directive can be held: the hold limits were read. */
  canHold(): boolean {
    return this.limits !== null;
  }

  /**
   * Makes one renewal with no fences and adopts every fence it lists as held that was not given
   * up, then arms the timers. Throws when the plane does not answer.
   */
  async start(): Promise<void> {
    let answer: RenewDirectivesResponse;
    try {
      answer = await this.renew([]);
    } catch (error) {
      // The renewal slot retries it every interval until a renewal answers.
      this.startPending = true;
      this.rearm();
      throw error;
    }
    this.started(answer);
  }

  /** Ends the start once a renewal answers: drops the record's holds the plane does not list. */
  private started(answer: RenewDirectivesResponse): void {
    this.startPending = false;
    const listed = new Set(answer.held.map((fence) => fence.job));
    for (const job of this.record.holds().keys()) {
      if (!listed.has(job) && !this.held.has(job)) {
        this.record.dropHold(job);
      }
    }
    this.rearm();
  }

  /** Stops both timers; nothing is renewed after. */
  stop(): void {
    this.stopped = true;
    this.scheduler.disarm("renewal");
    this.scheduler.disarm("hold-limit");
    this.renewalArmed = false;
    this.holdLimitAt = undefined;
    this.wake({ answered: false });
  }

  /** The fence held for `job`, or undefined when none is. */
  fence(job: string): Fence | undefined {
    return this.held.get(job)?.fence;
  }

  /** Whether `fence` is held. */
  isHeld(fence: Fence): boolean {
    const held = this.held.get(fence.job);
    return held !== undefined && fenceKey(held.fence) === fenceKey(fence);
  }

  /** When `fence`'s lease expires by the last answer, or undefined when it is not held. */
  expiresAt(fence: Fence): number | undefined {
    return this.isHeld(fence) ? this.held.get(fence.job)?.expiresAt : undefined;
  }

  /** The hold limit's release of `fence`, or undefined when the hold limit did not take it. */
  releasing(fence: Fence): Promise<HoldLimitRelease> | undefined {
    return this.releases.get(fenceKey(fence));
  }

  /** Resolves with the outcome of the next scheduled renewal, or when nothing is left to renew. */
  nextRenewal(): Promise<RenewalOutcome> {
    if (this.held.size === 0 || this.stopped) {
      return Promise.resolve({ answered: false });
    }
    return new Promise((resolve) => {
      this.waiters.push(resolve);
    });
  }

  /**
   * Holds the fence of `directive`, granted by an acknowledgement. A fence already held keeps its
   * deadline, and a given-up one is not taken back. A new fence is renewed at once, which gives
   * its expiry and the interval; when that fails, it expires three intervals after its grant.
   */
  async take(directive: Directive): Promise<void> {
    const fence = fenceOf(directive);
    const key = fenceKey(fence);
    if (this.isHeld(fence) || this.givenUp.has(key) || this.limits === null) {
      return;
    }
    const kind = kindName(directive.job?.kind);
    const now = this.scheduler.now();
    const granted = directive.grantedAt === undefined ? now : timestampMs(directive.grantedAt);
    this.hold({
      fence,
      kind,
      deadline: now + holdLimitSeconds(this.limits, kind) * 1000,
      expiresAt: granted + this.fallbackLeaseMs(),
    });
    this.rearm();
    try {
      await this.renew([fence]);
    } catch {
      // The fallback expiry stands until a renewal answers.
    }
  }

  /** The lease state of `fence` by one renewal of it, or unknown when the renewal fails. */
  async freshState(fence: Fence): Promise<LeaseState> {
    let answer: RenewDirectivesResponse;
    try {
      answer = await this.renew([fence]);
    } catch {
      return "unknown";
    }
    const key = fenceKey(fence);
    const state = answer.leases.find(
      (lease) => lease.fence !== undefined && fenceKey(fenceFrom(lease.fence)) === key,
    )?.state.case;
    if (state === "renewed") {
      return "held";
    }
    return state === "revoked" ? "revoked" : "unknown";
  }

  /** Gives up `fence` after a release of it succeeded. */
  released(fence: Fence): void {
    this.giveUp(fence);
    this.rearm();
  }

  /** The lease while no interval is known: three of the last interval, or of the default. */
  private fallbackLeaseMs(): number {
    return (this.renewAfterSeconds ?? DEFAULT_RENEW_AFTER_SECONDS) * INTERVALS_PER_LEASE * 1000;
  }

  /** Holds `held` and records it. */
  private hold(held: Held): void {
    this.held.set(held.fence.job, held);
    this.record.setHold(held.fence.job, {
      attempt: held.fence.attempt,
      leaseEpoch: held.fence.leaseEpoch,
      kind: held.kind,
      deadline: held.deadline,
    });
  }

  /** Drops `fence` from the held set and the record, when it is the held fence of its job. */
  private drop(fence: Fence): void {
    if (this.isHeld(fence)) {
      this.held.delete(fence.job);
      this.record.dropHold(fence.job);
    }
  }

  /** Drops `fence` and adds it to the given-up set. */
  private giveUp(fence: Fence): void {
    this.drop(fence);
    this.givenUp.set(fenceKey(fence), fence);
    this.record.setGivenUp([...this.givenUp.values()]);
  }

  /** One `RenewDirectives` call with `fences`, its answer applied. */
  private async renew(fences: readonly Fence[]): Promise<RenewDirectivesResponse> {
    const answer = await this.clients.control.renewDirectives({
      session: this.session,
      fences: fences.map(fenceMessage),
    });
    await this.apply(answer);
    return answer;
  }

  /** Applies a renewal's answer: revoked drops, renewed expiries, adoption and pruning. */
  private async apply(answer: RenewDirectivesResponse): Promise<void> {
    if (answer.renewAfterSeconds > 0) {
      this.renewAfterSeconds = answer.renewAfterSeconds;
    }
    for (const lease of answer.leases) {
      if (lease.fence === undefined) {
        continue;
      }
      const fence = fenceFrom(lease.fence);
      if (lease.state.case === "revoked") {
        this.drop(fence);
      } else if (lease.state.case === "renewed" && this.isHeld(fence)) {
        const held = this.held.get(fence.job);
        const expiresAt = lease.state.value.expiresAt;
        if (held !== undefined && expiresAt !== undefined) {
          held.expiresAt = timestampMs(expiresAt);
        }
      }
    }
    const listed = new Set(answer.held.map((message) => fenceKey(fenceFrom(message))));
    const pruned = [...this.givenUp].filter(([key]) => !listed.has(key));
    if (pruned.length > 0) {
      for (const [key] of pruned) {
        this.givenUp.delete(key);
      }
      this.record.setGivenUp([...this.givenUp.values()]);
    }
    for (const message of answer.held) {
      const fence = fenceFrom(message);
      if (!this.isHeld(fence) && !this.givenUp.has(fenceKey(fence))) {
        await this.adopt(fence);
      }
    }
    this.rearm();
  }

  /**
   * Adopts `fence`, held by this session on the plane: its kind and deadline from the record
   * when it has the fence, otherwise the kind from `GetJob` and the deadline counted from now.
   * Without hold limits, the fence is given up at once.
   */
  private async adopt(fence: Fence): Promise<void> {
    const now = this.scheduler.now();
    const stored = this.record.holds().get(fence.job);
    const recorded =
      stored?.attempt === fence.attempt && stored.leaseEpoch === fence.leaseEpoch
        ? stored
        : undefined;
    let kind = recorded?.kind ?? "";
    if (recorded === undefined) {
      try {
        kind = kindName((await this.clients.observe.getJob({ job: fence.job })).kind);
      } catch {
        // The kind stays unknown, so the job takes the default limit.
      }
    }
    if (this.isHeld(fence) || this.givenUp.has(fenceKey(fence))) {
      return;
    }
    const deadline =
      recorded?.deadline ??
      now + (this.limits === null ? 0 : holdLimitSeconds(this.limits, kind)) * 1000;
    this.hold({ fence, kind, deadline, expiresAt: now + this.fallbackLeaseMs() });
    if (this.limits === null) {
      this.expire(fence);
    }
  }

  /**
   * Arms the timers: renewal while any fence is held, left as it is when already armed so other
   * calls never put it off, and the hold limit at the earliest deadline.
   */
  private rearm(): void {
    if (this.stopped) {
      return;
    }
    if (this.held.size === 0 && !this.startPending) {
      this.scheduler.disarm("renewal");
      this.scheduler.disarm("hold-limit");
      this.renewalArmed = false;
      this.holdLimitAt = undefined;
      this.wake({ answered: true });
      return;
    }
    if (!this.renewalArmed) {
      const intervalMs = (this.renewAfterSeconds ?? DEFAULT_RENEW_AFTER_SECONDS) * 1000;
      this.renewalArmed = true;
      this.scheduler.arm("renewal", intervalMs, () => this.tick());
    }
    if (this.held.size === 0) {
      return;
    }
    const next = Math.min(...[...this.held.values()].map((held) => held.deadline));
    if (next !== this.holdLimitAt) {
      this.holdLimitAt = next;
      this.scheduler.arm("hold-limit", next - this.scheduler.now(), () => {
        this.holdLimitAt = undefined;
        this.expireDue();
        return Promise.resolve();
      });
    }
  }

  /** The scheduled renewal of every held fence; its outcome wakes the waiters. */
  private async tick(): Promise<void> {
    this.renewalArmed = false;
    if (this.stopped) {
      return;
    }
    const fences = [...this.held.values()].map((held) => held.fence);
    let answered = true;
    try {
      const answer = await this.renew(fences);
      if (this.startPending) {
        this.started(answer);
      }
    } catch {
      answered = false;
    }
    this.rearm();
    this.wake({ answered });
  }

  /** Resolves every waiter of `nextRenewal`. */
  private wake(outcome: RenewalOutcome): void {
    const waiters = this.waiters;
    this.waiters = [];
    for (const resolve of waiters) {
      resolve(outcome);
    }
  }

  /** Gives up every fence past its deadline. */
  private expireDue(): void {
    const now = this.scheduler.now();
    const due = [...this.held.values()].filter((held) => held.deadline <= now);
    for (const held of due) {
      this.expire(held.fence);
    }
    this.rearm();
    if (due.length > 0) {
      // A release waiting on a fence just given up reports its hold-limit release now, and not
      // after the next renewal.
      this.wake({ answered: false });
    }
  }

  /** Gives `fence` up and starts its `timed_out` release. */
  private expire(fence: Fence): void {
    this.giveUp(fence);
    this.releases.set(fenceKey(fence), this.releaseTimedOut(fence));
  }

  /**
   * Releases `fence` `timed_out`, tried at once up to three times with one `request_id` while the
   * plane answers `UNAVAILABLE`. A release that fails is one stderr line; the plane's lease expiry
   * then ends the attempt.
   */
  private async releaseTimedOut(fence: Fence): Promise<HoldLimitRelease> {
    const id = requestId();
    let failure: unknown;
    for (let attempt = 0; attempt < TIMED_OUT_ATTEMPTS; attempt += 1) {
      try {
        const response = await this.clients.control.releaseDirective({
          job: fence.job,
          session: this.session,
          attempt: fence.attempt,
          leaseEpoch: fence.leaseEpoch,
          requestId: id,
          result: { case: "timedOut", value: {} },
        });
        return { released: true, response };
      } catch (error) {
        failure = error;
        if (ConnectError.from(error).code !== Code.Unavailable) {
          break;
        }
      }
    }
    const { code, reason, message } = refusalOf(failure);
    const said = (
      reason === undefined ? `${code}: ${message}` : `${code}: ${reason}: ${message}`
    ).replace(/[\r\n]+/g, " ");
    process.stderr.write(
      `console-mcp: the timed_out release of job ${fence.job} failed, so its lease expires: ${said}\n`,
    );
    return { released: false };
  }
}
