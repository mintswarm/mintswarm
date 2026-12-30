import type { ActionAvailabilityJson } from "@mintswarm/api";
import { act, cleanup, render, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, test, vi } from "vitest";
import { ActionControl } from "./action-control";
import { AvailabilityProvider, type ItemRef, useAvailability } from "./availability";

const WATCH = "/v1/watch/events:subscribe";

const ACT: readonly ActionAvailabilityJson[] = [
  { action: "ACTION_KIND_COMMENT", state: "AVAILABILITY_STATE_ACT" },
];
const OPEN: readonly ActionAvailabilityJson[] = [
  {
    action: "ACTION_KIND_COMMENT",
    state: "AVAILABILITY_STATE_OPEN_ON_GITHUB",
    url: "https://github.com/a/b/issues/7",
    reason: "AVAILABILITY_REASON_NO_LINK",
  },
];

const ISSUE: ItemRef = { project: "p", repository: "a/b", kind: "issue", number: 7 };
const PULL: ItemRef = { project: "p", repository: "a/b", kind: "pull", number: "9" };
const OTHER: ItemRef = { project: "p", repository: "c/d", kind: "issue", number: 3 };

const ISSUE_PATH = "/v1/projects/p/items/7";
const PULL_PATH = "/v1/projects/p/pulls/a/b/9";
const OTHER_PATH = "/v1/projects/p/items/3";

/**
 * A `fetch` whose watch route answers an NDJSON body the test writes to, one per subscription,
 * and whose item and pull routes answer `availability`. `watchReply` replaces every watch answer,
 * and `nextWatchReply` the next one only: a status and body, or `"network"` for a failed fetch.
 */
function stubFetch(availability: readonly ActionAvailabilityJson[] = OPEN) {
  const requests: Request[] = [];
  const streams: ReadableStreamDefaultController<Uint8Array>[] = [];
  let watchReply: readonly [number, unknown] | undefined;
  let nextWatchReply: readonly [number, unknown] | "network" | undefined;
  const fetch: typeof globalThis.fetch = (input, init) => {
    const request = new Request(
      new URL(input instanceof Request ? input.url : input, "http://ui.test"),
      init,
    );
    requests.push(request);
    const path = new URL(request.url).pathname;
    if (path === WATCH) {
      const next = nextWatchReply;
      nextWatchReply = undefined;
      if (next === "network") {
        return Promise.reject(new TypeError("network down"));
      }
      if (next !== undefined) {
        return Promise.resolve(new Response(JSON.stringify(next[1]), { status: next[0] }));
      }
      if (watchReply !== undefined) {
        return Promise.resolve(
          new Response(JSON.stringify(watchReply[1]), { status: watchReply[0] }),
        );
      }
      const body = new ReadableStream<Uint8Array>({
        start: (controller) => {
          streams.push(controller);
        },
      });
      return Promise.resolve(new Response(body));
    }
    return Promise.resolve(new Response(JSON.stringify({ availability })));
  };
  const send = (message: unknown) => {
    streams.at(-1)?.enqueue(new TextEncoder().encode(`${JSON.stringify(message)}\n`));
  };
  const fetched = () =>
    requests
      .map((request) => new URL(request.url).pathname)
      .filter((path) => path !== WATCH)
      .sort();
  const subscriptions = () => requests.filter((request) => new URL(request.url).pathname === WATCH);
  return {
    fetch,
    requests,
    streams,
    send,
    fetched,
    subscriptions,
    refuseWatch: (reply: readonly [number, unknown]) => {
      watchReply = reply;
    },
    refuseNextWatch: (reply: readonly [number, unknown] | "network") => {
      nextWatchReply = reply;
    },
  };
}

/** An item that shows its comment control from its availability. */
function Item({ item }: { readonly item: ItemRef }) {
  const availability = useAvailability(item, ACT);
  return (
    <div data-testid={`${item.repository}#${String(item.number)}`}>
      <ActionControl availability={availability[0]} label="Comment" onAct={vi.fn()} />
    </div>
  );
}

/** Renders the three items inside a provider over `stub`. */
function renderItems(
  stub: ReturnType<typeof stubFetch>,
  extra: { report?: (error: unknown) => void; onLinkChanged?: () => void } = {},
) {
  const report = extra.report ?? vi.fn();
  render(
    <AvailabilityProvider
      options={{ baseUrl: "", fetch: stub.fetch }}
      report={report}
      retrySeconds={0}
      wait={() => Promise.resolve()}
      {...(extra.onLinkChanged === undefined ? {} : { onLinkChanged: extra.onLinkChanged })}
    >
      <Item item={ISSUE} />
      <Item item={PULL} />
      <Item item={OTHER} />
    </AvailabilityProvider>,
  );
  return report;
}

/** Waits for the stream to be open. */
async function opened(stub: ReturnType<typeof stubFetch>, count = 1) {
  await waitFor(() => {
    expect(stub.streams.length).toBe(count);
  });
}

afterEach(cleanup);

test("the subscription asks for the three invalidation kinds and github.webhook, at the live end", async () => {
  const stub = stubFetch();
  renderItems(stub);
  await opened(stub);

  expect(stub.subscriptions()).toHaveLength(1);
  const query = new URL(stub.subscriptions()[0]?.url ?? "").searchParams;
  expect(query.getAll("filter.kinds")).toEqual([
    "availability.link_changed",
    "availability.role_changed",
    "availability.item_changed",
    "github.webhook",
  ]);
  expect(query.has("after")).toBe(false);
  expect(query.has("start_at")).toBe(false);
});

test("an item_changed fetches only that item, and its control follows", async () => {
  const stub = stubFetch();
  renderItems(stub);
  await opened(stub);
  expect(screen.getAllByRole("button", { name: "Comment" })).toHaveLength(3);

  act(() => {
    stub.send({
      event: {
        kind: "availability.item_changed",
        subject: { repository: "A/B", itemKind: "ITEM_KIND_ISSUE", number: "7" },
      },
    });
  });

  const issue = await screen.findByTestId("a/b#7");
  await waitFor(() => {
    expect(issue.querySelector("a")?.textContent).toBe("Open on GitHub");
  });
  expect(stub.fetched()).toEqual([ISSUE_PATH]);
  expect(screen.getAllByRole("button", { name: "Comment" })).toHaveLength(2);
});

test("a role_changed fetches the items of that repository only", async () => {
  const stub = stubFetch();
  renderItems(stub);
  await opened(stub);

  act(() => {
    stub.send({ event: { kind: "availability.role_changed", subject: { repository: "a/b" } } });
  });

  await waitFor(() => {
    expect(stub.fetched()).toEqual([ISSUE_PATH, PULL_PATH].sort());
  });
});

test("a link_changed fetches every item and calls onLinkChanged", async () => {
  const stub = stubFetch();
  const onLinkChanged = vi.fn();
  renderItems(stub, { onLinkChanged });
  await opened(stub);

  act(() => {
    stub.send({ event: { kind: "availability.link_changed", subject: {} } });
  });

  await waitFor(() => {
    expect(stub.fetched()).toEqual([ISSUE_PATH, OTHER_PATH, PULL_PATH].sort());
  });
  expect(onLinkChanged).toHaveBeenCalledOnce();
});

test("a gap mark fetches every item", async () => {
  const stub = stubFetch();
  renderItems(stub);
  await opened(stub);

  act(() => {
    stub.send({ mark: { kind: "MARK_KIND_GAP" } });
  });

  await waitFor(() => {
    expect(stub.fetched()).toEqual([ISSUE_PATH, OTHER_PATH, PULL_PATH].sort());
  });
});

/** The `after` of the `index`th subscription, or `null` when it has none. */
function afterOf(stub: ReturnType<typeof stubFetch>, index: number) {
  return new URL(stub.subscriptions()[index]?.url ?? "").searchParams.get("after");
}

/** Sends an event with cursor `c-1` and a mark with cursor `c-2`, then closes the stream. */
function handleAndClose(stub: ReturnType<typeof stubFetch>) {
  act(() => {
    stub.send({ event: { cursor: "c-1", kind: "github.webhook", subject: {} } });
    stub.send({ mark: { kind: "MARK_KIND_CAUGHT_UP", cursor: "c-2" } });
  });
  act(() => {
    stub.streams.at(-1)?.close();
  });
}

test("a reconnect subscribes again after the last cursor and fetches every item", async () => {
  const stub = stubFetch();
  renderItems(stub);
  await opened(stub);

  handleAndClose(stub);

  await opened(stub, 2);
  await waitFor(() => {
    expect(stub.fetched()).toEqual([ISSUE_PATH, OTHER_PATH, PULL_PATH].sort());
  });
  expect(afterOf(stub, 1)).toBe("c-2");
});

test("a resume refused as a malformed cursor drops it, and the next try starts at the live end", async () => {
  const stub = stubFetch();
  renderItems(stub);
  await opened(stub);

  stub.refuseNextWatch([400, { code: 3, message: "bad cursor" }]);
  handleAndClose(stub);

  await opened(stub, 2);
  expect(stub.subscriptions()).toHaveLength(3);
  expect(afterOf(stub, 1)).toBe("c-2");
  expect(afterOf(stub, 2)).toBeNull();
});

test.each<[string, readonly [number, unknown] | "network"]>([
  ["a 429", [429, { code: 8, message: "busy" }]],
  ["a failed fetch", "network"],
])("a resume that meets %s keeps the cursor for the next try", async (_, reply) => {
  const stub = stubFetch();
  renderItems(stub);
  await opened(stub);

  stub.refuseNextWatch(reply);
  handleAndClose(stub);

  await opened(stub, 2);
  expect(stub.subscriptions()).toHaveLength(3);
  expect(afterOf(stub, 1)).toBe("c-2");
  expect(afterOf(stub, 2)).toBe("c-2");
});

test("an UNAUTHENTICATED subscribe answer reaches report and ends the stream", async () => {
  const stub = stubFetch();
  stub.refuseWatch([401, { code: 16, message: "no session" }]);
  const report = vi.fn();
  renderItems(stub, { report });

  await waitFor(() => {
    expect(report).toHaveBeenCalledOnce();
  });
  expect(report.mock.calls[0]?.[0]).toMatchObject({ status: 401, code: 16 });
  expect(stub.subscriptions()).toHaveLength(1);
});

test("with no item registered no subscription is made", async () => {
  const stub = stubFetch();
  render(
    <AvailabilityProvider options={{ baseUrl: "", fetch: stub.fetch }} report={vi.fn()}>
      <p>nothing to refresh</p>
    </AvailabilityProvider>,
  );

  await screen.findByText("nothing to refresh");
  await new Promise((resolve) => setTimeout(resolve, 10));
  expect(stub.requests).toHaveLength(0);
});

test("the stream closes when the last item unmounts", async () => {
  const stub = stubFetch();
  const { rerender } = render(
    <AvailabilityProvider options={{ baseUrl: "", fetch: stub.fetch }} report={vi.fn()}>
      <Item item={ISSUE} />
    </AvailabilityProvider>,
  );
  await opened(stub);
  const signal = stub.subscriptions()[0]?.signal;

  rerender(<AvailabilityProvider options={{ baseUrl: "", fetch: stub.fetch }} report={vi.fn()} />);

  await waitFor(() => {
    expect(signal?.aborted).toBe(true);
  });
});

/** An item that passes a new, empty initial list on each render, as `item.availability ?? []`. */
function InlineItem({ item }: { readonly item: ItemRef }) {
  const availability = useAvailability(item, []);
  return (
    <div data-testid="inline">
      <ActionControl availability={availability[0]} label="Comment" onAct={vi.fn()} />
    </div>
  );
}

test("an item passing a new initial list on each render registers once and shows its refetch", async () => {
  const stub = stubFetch();
  const { rerender } = render(
    <AvailabilityProvider options={{ baseUrl: "", fetch: stub.fetch }} report={vi.fn()}>
      <InlineItem item={ISSUE} />
    </AvailabilityProvider>,
  );
  await opened(stub);
  expect(screen.getByTestId("inline").innerHTML).toBe("");

  rerender(
    <AvailabilityProvider options={{ baseUrl: "", fetch: stub.fetch }} report={vi.fn()}>
      <InlineItem item={ISSUE} />
    </AvailabilityProvider>,
  );
  act(() => {
    stub.send({
      event: {
        kind: "availability.item_changed",
        subject: { repository: "a/b", itemKind: "ITEM_KIND_ISSUE", number: "7" },
      },
    });
  });

  await waitFor(() => {
    expect(screen.getByTestId("inline").querySelector("a")?.textContent).toBe("Open on GitHub");
  });
  expect(stub.fetched()).toEqual([ISSUE_PATH]);
  expect(stub.subscriptions()).toHaveLength(1);
});

test("an item given a new ref with an equal initial list shows the initial list, not the old refetch", async () => {
  const stub = stubFetch();
  const { rerender } = render(
    <AvailabilityProvider options={{ baseUrl: "", fetch: stub.fetch }} report={vi.fn()}>
      <InlineItem item={ISSUE} />
    </AvailabilityProvider>,
  );
  await opened(stub);
  act(() => {
    stub.send({
      event: {
        kind: "availability.item_changed",
        subject: { repository: "a/b", itemKind: "ITEM_KIND_ISSUE", number: "7" },
      },
    });
  });
  await waitFor(() => {
    expect(screen.getByTestId("inline").querySelector("a")?.textContent).toBe("Open on GitHub");
  });

  rerender(
    <AvailabilityProvider options={{ baseUrl: "", fetch: stub.fetch }} report={vi.fn()}>
      <InlineItem item={OTHER} />
    </AvailabilityProvider>,
  );
  expect(screen.getByTestId("inline").innerHTML).toBe("");
});
