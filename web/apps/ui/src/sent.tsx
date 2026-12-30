import type { WatchEventJson } from "@mintswarm/api";
import { createContext, useCallback, useContext, useEffect, useRef, useState } from "react";

/** What a write's accepted response must carry for its action to show as sent. */
export interface WrittenAction {
  /** The id of the write's user action record, which its echo names in its action reference. */
  readonly actionId: string;
}

/**
 * The action ids the watch events name in their action reference, and who waits for each. While
 * at least one write is in flight it also records the ids it sees, so an echo that arrives before
 * its write's response still counts.
 */
export class SentActions {
  private readonly waiters = new Map<string, Set<() => void>>();
  private readonly recorded = new Set<string>();
  private inFlight = 0;

  /** Takes one watch event: calls and drops the waiters of the action id it names. */
  observe(event: WatchEventJson | undefined): void {
    const id = event?.action?.actionId;
    if (id === undefined || id === "") {
      return;
    }
    if (this.inFlight > 0) {
      this.recorded.add(id);
    }
    const waiting = this.waiters.get(id);
    this.waiters.delete(id);
    for (const done of waiting ?? []) {
      done();
    }
  }

  /** Counts a write in flight; gives the call that ends it. */
  begin(): () => void {
    this.inFlight += 1;
    let ended = false;
    return () => {
      if (ended) {
        return;
      }
      ended = true;
      this.inFlight -= 1;
      if (this.inFlight === 0) {
        this.recorded.clear();
      }
    };
  }

  /** Whether an event naming `id` arrived while a write was in flight. */
  seen(id: string): boolean {
    return this.recorded.has(id);
  }

  /** Calls `done` once an event naming `id` arrives; gives the unsubscribing call. */
  wait(id: string, done: () => void): () => void {
    let waiting = this.waiters.get(id);
    if (waiting === undefined) {
      waiting = new Set();
      this.waiters.set(id, waiting);
    }
    waiting.add(done);
    return () => {
      const current = this.waiters.get(id);
      current?.delete(done);
      if (current?.size === 0) {
        this.waiters.delete(id);
      }
    };
  }
}

/** The sent store the availability provider feeds; absent outside one. */
export const SentContext = createContext<SentActions | undefined>(undefined);

/** What {@link useSent} gives. */
export interface Sent {
  /** Whether a tracked write was accepted and its echo has not arrived. */
  readonly sent: boolean;
  /**
   * Waits for `write` and gives its result or error. An accepted response with a non-empty
   * action id enters sent until a watch event naming that id arrives, unless one already did.
   */
  readonly track: <T extends WrittenAction>(write: Promise<T>) => Promise<T>;
}

/**
 * The sent state of one control's writes, keyed only on the action id each write's response
 * carries. It ends on the matching echo or when the control unmounts, with no time limit. Outside
 * a provider nothing could end it, so `track` never enters it.
 */
export function useSent(): Sent {
  const store = useContext(SentContext);
  const [sent, setSent] = useState(false);
  const unsubscribe = useRef<(() => void) | undefined>(undefined);
  const mounted = useRef(false);
  useEffect(() => {
    mounted.current = true;
    return () => {
      mounted.current = false;
      unsubscribe.current?.();
      unsubscribe.current = undefined;
    };
  }, []);
  const track = useCallback(
    async <T extends WrittenAction>(write: Promise<T>): Promise<T> => {
      if (store === undefined) {
        return write;
      }
      const end = store.begin();
      try {
        const response = await write;
        const id: unknown = response.actionId;
        if (typeof id === "string" && id !== "" && !store.seen(id) && mounted.current) {
          unsubscribe.current?.();
          setSent(true);
          unsubscribe.current = store.wait(id, () => {
            unsubscribe.current = undefined;
            setSent(false);
          });
        }
        return response;
      } finally {
        end();
      }
    },
    [store],
  );
  return { sent, track };
}
