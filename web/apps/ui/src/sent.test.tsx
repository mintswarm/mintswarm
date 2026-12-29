import type { ActionAvailabilityJson } from "@mintswarm/api";
import { act, cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, test, vi } from "vitest";
import { ActionControl } from "./action-control";
import { AvailabilityProvider, type ItemRef, useAvailability } from "./availability";
import { useSent, type WrittenAction } from "./sent";

const WATCH = "/v1/watch/events:subscribe";
const ACT: readonly ActionAvailabilityJson[] = [
  { action: "ACTION_KIND_COMMENT", state: "AVAILABILITY_STATE_ACT" },
];
const ISSUE: ItemRef = { project: "p", repository: "a/b", kind: "issue", number: 7 };

/** A `fetch` whose watch route answers an NDJSON body per subscription, and items answer `ACT`. */
function stubFetch() {
  const streams: ReadableStreamDefaultController<Uint8Array>[] = [];
  const fetch: typeof globalThis.fetch = (input) => {
    const url = new URL(input instanceof Request ? input.url : input, "http://ui.test");
    if (url.pathname === WATCH) {
      const body = new ReadableStream<Uint8Array>({
        start: (controller) => {
          streams.push(controller);
        },
      });
      return Promise.resolve(new Response(body));
    }
    return Promise.resolve(new Response(JSON.stringify({ availability: ACT })));
  };
  // Gives the stream's reader time to hand the message on before the test looks.
  const send = (message: unknown) =>
    act(async () => {
      streams.at(-1)?.enqueue(new TextEncoder().encode(`${JSON.stringify(message)}\n`));
      await new Promise((resolve) => setTimeout(resolve, 10));
    });
  const opened = (count = 1) =>
    waitFor(() => {
      expect(streams.length).toBe(count);
    });
  return { fetch, streams, send, opened };
}

/** A write the test settles by hand. */
function deferred<T>() {
  let resolve: (value: T) => void = () => undefined;
  let reject: (error: unknown) => void = () => undefined;
  const promise = new Promise<T>((yes, no) => {
    resolve = yes;
    reject = no;
  });
  return { promise, resolve, reject };
}

/** The comment control of `ISSUE`, whose action tracks the write `write` gives. */
function Written({
  write,
  tracked,
}: {
  readonly write: () => Promise<WrittenAction>;
  readonly tracked: Promise<WrittenAction>[];
}) {
  const availability = useAvailability(ISSUE, ACT);
  const { sent, track } = useSent();
  return (
    <ActionControl
      availability={availability[0]}
      label="Comment"
      sent={sent}
      onAct={() => {
        const result = track(write());
        result.catch(() => undefined);
        tracked.push(result);
      }}
    />
  );
}

/** An item without writes, which keeps the stream open. */
function Plain() {
  const availability = useAvailability(ISSUE, ACT);
  return <ActionControl availability={availability[0]} label="Plain" onAct={vi.fn()} />;
}

/** Renders `Written` over a fresh stub, opens its stream and clicks once; gives the handles. */
async function clicked<T extends WrittenAction>() {
  const stub = stubFetch();
  const write = deferred<T>();
  const tracked: Promise<WrittenAction>[] = [];
  const view = render(
    <AvailabilityProvider
      options={{ baseUrl: "", fetch: stub.fetch }}
      report={vi.fn()}
      retrySeconds={0}
      wait={() => Promise.resolve()}
    >
      <Written write={() => write.promise} tracked={tracked} />
    </AvailabilityProvider>,
  );
  await stub.opened();
  fireEvent.click(screen.getByRole("button", { name: "Comment" }));
  return { stub, write, tracked, view };
}

/** Settles `promise`'s callbacks inside `act`. */
async function settle(promise: Promise<unknown>) {
  await act(async () => {
    await promise.catch(() => undefined);
  });
}

const echo = (actionId: string, kind = "github.webhook") => ({
  event: { kind, subject: {}, action: { actionId } },
});

afterEach(cleanup);

test("(a) a written action shows as sent until the echo naming its action id arrives", async () => {
  const { stub, write, tracked } = await clicked();
  write.resolve({ actionId: "a-1" });
  await settle(tracked[0] ?? Promise.resolve());
  expect(screen.getByRole("status").textContent).toBe("Sent");

  await stub.send(echo("a-2"));
  await stub.send({ event: { kind: "github.webhook", subject: {} } });
  expect(screen.getByRole("status").textContent).toBe("Sent");
  expect(screen.queryByRole("button")).toBeNull();

  await stub.send(echo("a-1"));
  await screen.findByRole("button", { name: "Comment" });
  expect(screen.queryByRole("status")).toBeNull();
});

test("(b) an echo of another kind ends it too: matching is by the envelope", async () => {
  const { stub, write, tracked } = await clicked();
  write.resolve({ actionId: "a-1" });
  await settle(tracked[0] ?? Promise.resolve());
  expect(screen.getByRole("status").textContent).toBe("Sent");

  await stub.send({
    event: {
      kind: "availability.item_changed",
      subject: { repository: "a/b", itemKind: "ITEM_KIND_ISSUE", number: "7" },
      action: { actionId: "a-1" },
    },
  });

  await screen.findByRole("button", { name: "Comment" });
});

test("(c) an echo that arrives before the write's response counts", async () => {
  const { stub, write, tracked } = await clicked();
  await stub.send(echo("a-1"));

  write.resolve({ actionId: "a-1" });
  await settle(tracked[0] ?? Promise.resolve());

  expect(screen.queryByRole("status")).toBeNull();
  expect(screen.getByRole("button", { name: "Comment" })).not.toBeNull();
});

test("(d) only the response's action id ends it, not another field of the response", async () => {
  const { stub, write, tracked } = await clicked<WrittenAction & { requestId: string }>();
  write.resolve({ actionId: "a-1", requestId: "r-1" });
  await settle(tracked[0] ?? Promise.resolve());

  await stub.send(echo("r-1"));
  expect(screen.getByRole("status").textContent).toBe("Sent");

  await stub.send(echo("a-1"));
  await screen.findByRole("button", { name: "Comment" });
});

test("(e) a response with an empty action id never shows sent", async () => {
  const { write, tracked } = await clicked();
  write.resolve({ actionId: "" });
  await settle(tracked[0] ?? Promise.resolve());

  expect(screen.queryByRole("status")).toBeNull();
  expect(screen.getByRole("button", { name: "Comment" })).not.toBeNull();
});

test("(f) a rejected write never shows sent, and track rejects with its error", async () => {
  const { write, tracked } = await clicked();
  const refused = new Error("refused");
  write.reject(refused);
  await settle(tracked[0] ?? Promise.resolve());

  await expect(tracked[0]).rejects.toBe(refused);
  expect(screen.queryByRole("status")).toBeNull();
  expect(screen.getByRole("button", { name: "Comment" })).not.toBeNull();
});

test("(g) after a reconnect the resumed stream's echo ends it", async () => {
  const { stub, write, tracked } = await clicked();
  write.resolve({ actionId: "a-1" });
  await settle(tracked[0] ?? Promise.resolve());
  expect(screen.getByRole("status").textContent).toBe("Sent");

  act(() => {
    stub.streams[0]?.close();
  });
  await stub.opened(2);
  expect(screen.getByRole("status").textContent).toBe("Sent");

  await stub.send(echo("a-1"));
  await screen.findByRole("button", { name: "Comment" });
});

test("(h) an echo after a sent control unmounts raises no error", async () => {
  const errors = vi.spyOn(console, "error").mockImplementation(() => undefined);
  const { stub, write, tracked, view } = await clicked();
  write.resolve({ actionId: "a-1" });
  await settle(tracked[0] ?? Promise.resolve());
  expect(screen.getByRole("status").textContent).toBe("Sent");

  view.rerender(
    <AvailabilityProvider
      options={{ baseUrl: "", fetch: stub.fetch }}
      report={vi.fn()}
      retrySeconds={0}
      wait={() => Promise.resolve()}
    >
      <Plain />
    </AvailabilityProvider>,
  );
  expect(screen.queryByRole("status")).toBeNull();

  await expect(stub.send(echo("a-1"))).resolves.toBeUndefined();
  expect(errors).not.toHaveBeenCalled();
  errors.mockRestore();
});
