import {
  type ActionAvailabilityJson,
  type ClientOptions,
  ControlApiError,
  createClient,
  isUnauthenticated,
  type ItemKindJson,
  subscribe,
  type SubscribeResponseJson,
} from "@mintswarm/api";
import { createContext, type ReactNode, useContext, useEffect, useRef, useState } from "react";
import { SentActions, SentContext } from "./sent";

/** The watch kinds that tell a client an item's availability may be stale. */
const INVALIDATIONS = [
  "availability.link_changed",
  "availability.role_changed",
  "availability.item_changed",
];

/** The kinds the stream asks for: the invalidations, and the webhook events that echo writes. */
const KINDS = [...INVALIDATIONS, "github.webhook"];

/** Whether `error` refuses a subscription's `after` cursor as malformed. */
function refusesCursor(error: unknown): boolean {
  return (
    error instanceof ControlApiError &&
    (error.code === 3 || (error.code === undefined && error.status === 400))
  );
}

/** An item whose availability is shown: an issue by its number, or a pull in its repository. */
export interface ItemRef {
  readonly project: string;
  /** The repository, `owner/name`. */
  readonly repository: string;
  readonly kind: "issue" | "pull";
  readonly number: string | number;
}

/** The watch's item kind for each kind of {@link ItemRef}. */
const ITEM_KINDS: Readonly<Record<ItemRef["kind"], ItemKindJson>> = {
  issue: "ITEM_KIND_ISSUE",
  pull: "ITEM_KIND_PULL_REQUEST",
};

/** One registered item, and where its refetched availability goes. */
interface Entry {
  readonly ref: ItemRef;
  readonly set: (availability: readonly ActionAvailabilityJson[]) => void;
}

/** `value` with only `A` to `Z` folded to lower case, as repositories compare. */
function fold(value: string | undefined): string {
  return (value ?? "").replace(/[A-Z]/g, (letter) => letter.toLowerCase());
}

/** What {@link AvailabilityProvider} takes. */
export interface AvailabilityProviderProps {
  readonly options: ClientOptions;
  /** Gets an error a stream or a refetch met. */
  readonly report: (error: unknown) => void;
  /** Called on each `availability.link_changed`. */
  readonly onLinkChanged?: () => void;
  /** How long to wait before subscribing again after the stream ends. */
  readonly retrySeconds?: number;
  readonly wait?: (seconds: number) => Promise<void>;
  readonly children?: ReactNode;
}

/** Waits `seconds`. */
const sleep = (seconds: number) =>
  new Promise<void>((resolve) => {
    setTimeout(resolve, seconds * 1000);
  });

/**
 * The registered items and the one watch stream that refreshes them. The stream runs while at
 * least one item is registered.
 */
class Store {
  /** The sent store every event of the stream goes to. */
  readonly sent = new SentActions();
  private readonly entries = new Set<Entry>();
  private controller: AbortController | undefined;
  private stopping = false;
  /** The last cursor the stream handled, which a reconnect resumes after. */
  private cursor: string | undefined;

  constructor(private props: AvailabilityProviderProps) {}

  /** Takes the provider's latest props. */
  update(props: AvailabilityProviderProps): void {
    this.props = props;
  }

  /** Registers `entry`, starting the stream for the first one; gives the unregistering call. */
  register(entry: Entry): () => void {
    this.entries.add(entry);
    this.stopping = false;
    if (this.controller === undefined) {
      this.start();
    }
    return () => {
      this.entries.delete(entry);
      if (this.entries.size === 0) {
        // An item that registers again in the same commit keeps the stream open.
        this.stopping = true;
        queueMicrotask(() => {
          if (this.stopping) {
            this.stop();
          }
        });
      }
    };
  }

  /** Aborts the stream. */
  stop(): void {
    this.stopping = false;
    this.controller?.abort();
    this.controller = undefined;
  }

  private start(): void {
    const controller = new AbortController();
    this.controller = controller;
    // A new stream starts at the live end.
    this.cursor = undefined;
    void this.run(controller);
  }

  private async run(controller: AbortController): Promise<void> {
    const { signal } = controller;
    // A function, since the stream's end can abort the signal between the checks.
    const aborted = () => signal.aborted;
    let first = true;
    while (!aborted()) {
      const { options, report, retrySeconds = 5, wait = sleep } = this.props;
      const after = this.cursor;
      let received = false;
      try {
        if (!first) {
          this.refetch(() => true, controller);
        }
        first = false;
        const start = after === undefined ? {} : { after };
        for await (const message of subscribe({ ...options, kinds: KINDS, ...start, signal })) {
          received = true;
          this.handle(message, controller);
        }
      } catch (error) {
        if (aborted()) {
          return;
        }
        if (isUnauthenticated(error)) {
          report(error);
          this.end(controller);
          return;
        }
        // Only a refused cursor is dropped, so the next try starts at the live end; any other
        // failure resumes after it.
        if (after !== undefined && !received && refusesCursor(error)) {
          this.cursor = undefined;
        }
      }
      if (aborted()) {
        return;
      }
      await wait(retrySeconds);
    }
  }

  /** Ends the stream `controller` runs, when it is still the current one. */
  private end(controller: AbortController): void {
    controller.abort();
    if (this.controller === controller) {
      this.controller = undefined;
    }
  }

  private handle(message: SubscribeResponseJson, controller: AbortController): void {
    this.sent.observe(message.event);
    const cursor = message.event?.cursor ?? message.mark?.cursor;
    if (cursor !== undefined && cursor !== "") {
      this.cursor = cursor;
    }
    if (message.mark?.kind === "MARK_KIND_GAP") {
      this.refetch(() => true, controller);
      return;
    }
    const event = message.event;
    const subject = event?.subject;
    switch (event?.kind) {
      case "availability.link_changed":
        this.refetch(() => true, controller);
        this.props.onLinkChanged?.();
        return;
      case "availability.role_changed":
        this.refetch((ref) => fold(ref.repository) === fold(subject?.repository), controller);
        return;
      case "availability.item_changed":
        this.refetch(
          (ref) =>
            fold(ref.repository) === fold(subject?.repository) &&
            ITEM_KINDS[ref.kind] === subject?.itemKind &&
            String(ref.number) === String(subject.number),
          controller,
        );
        return;
    }
  }

  /** Fetches the availability of every registered item `matches` accepts. */
  private refetch(matches: (ref: ItemRef) => boolean, controller: AbortController): void {
    for (const entry of [...this.entries]) {
      if (matches(entry.ref)) {
        void this.fetchOne(entry, controller);
      }
    }
  }

  private async fetchOne(entry: Entry, controller: AbortController): Promise<void> {
    const { options, report } = this.props;
    const client = createClient(options);
    const { project, repository, kind } = entry.ref;
    const number = String(entry.ref.number);
    try {
      let availability;
      if (kind === "issue") {
        availability = (await client.getItem({ project, number })).availability;
      } else {
        const slash = repository.indexOf("/");
        const owner = repository.slice(0, slash);
        const repo = repository.slice(slash + 1);
        availability = (await client.getPull({ project, owner, repo, number })).availability;
      }
      if (this.entries.has(entry)) {
        entry.set(availability ?? []);
      }
    } catch (error) {
      if (isUnauthenticated(error)) {
        report(error);
        this.end(controller);
      }
      // Any other error keeps the last availability.
    }
  }
}

const StoreContext = createContext<Store | undefined>(undefined);

/**
 * Keeps the availability of the items its children show fresh: while at least one is registered
 * it holds one watch stream, opened at the live end, on the three availability invalidations and
 * `github.webhook`, and fetches again the items each invalidation affects. It hands every event
 * to the sent store its children's `useSent` reads. A reconnect resumes after the last cursor
 * handled, dropping it only when the server refuses it as malformed. A gap mark or a reconnect
 * fetches every item again.
 */
export function AvailabilityProvider(props: AvailabilityProviderProps) {
  const [store] = useState(() => new Store(props));
  useEffect(() => {
    store.update(props);
  });
  useEffect(
    () => () => {
      store.stop();
    },
    [store],
  );
  return (
    <StoreContext.Provider value={store}>
      <SentContext.Provider value={store.sent}>{props.children}</SentContext.Provider>
    </StoreContext.Provider>
  );
}

/**
 * The availability of `ref`: `initial` until an invalidation's refetch replaces it, and `initial`
 * again whenever `ref` or the content of `initial` changes. Only the content counts, so a caller
 * may pass a new ref or array on each render. Outside an {@link AvailabilityProvider} it is `initial`.
 */
export function useAvailability(
  ref: ItemRef,
  initial: readonly ActionAvailabilityJson[],
): readonly ActionAvailabilityJson[] {
  const store = useContext(StoreContext);
  const { project, repository, kind, number } = ref;
  // The ref is in the key, so a refetch for one item never shows for the next one.
  const key = JSON.stringify([project, repository, kind, String(number), initial]);
  const current = useRef(key);
  useEffect(() => {
    current.current = key;
  });
  const [fetched, setFetched] = useState<{
    readonly key: string;
    readonly value: readonly ActionAvailabilityJson[];
  }>();
  useEffect(() => {
    if (store === undefined) {
      return;
    }
    return store.register({
      ref: { project, repository, kind, number },
      set: (value) => {
        setFetched({ key: current.current, value });
      },
    });
  }, [store, project, repository, kind, number]);
  return fetched?.key === key ? fetched.value : initial;
}
