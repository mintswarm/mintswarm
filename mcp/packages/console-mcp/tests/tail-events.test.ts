import { create, toJson, type MessageInitShape } from "@bufbuild/protobuf";
import { timestampFromMs } from "@bufbuild/protobuf/wkt";
import { Code, ConnectError } from "@connectrpc/connect";
import {
  GapReason,
  ItemKind,
  ListWatchEventsResponseSchema,
  MarkKind,
  WatchEventSchema,
  type ListWatchEventsRequest,
  type ListWatchEventsResponse,
} from "@gen/mintswarm/watch/v1/watch_pb";
import { afterAll, beforeAll, beforeEach, describe, expect, it } from "vitest";
import { FakeObserve } from "./fake-observe.js";
import { startSession, temporaryRoot, type Session } from "./harness.js";

const REPOSITORY = "mintswarm/mintswarm";
const AT = timestampFromMs(Date.parse("2026-12-16T09:00:00Z"));
const KINDS = ["plane.item_changed", "plane.pull_changed", "plane.job_changed"];

type EventInit = MessageInitShape<typeof WatchEventSchema>;

const ITEM_EVENT: EventInit = {
  cursor: "e1.1",
  id: "1",
  at: AT,
  kind: "plane.item_changed",
  subject: { repository: REPOSITORY, itemKind: ItemKind.ISSUE, number: 1890n },
  body: { case: "planeItemChanged", value: {} },
};

const PULL_EVENT: EventInit = {
  cursor: "e1.2",
  id: "2",
  at: AT,
  kind: "plane.pull_changed",
  subject: { repository: REPOSITORY, itemKind: ItemKind.PULL_REQUEST, number: 1918n },
  body: { case: "planePullChanged", value: {} },
};

const JOB_EVENT: EventInit = {
  cursor: "e1.3",
  id: "3",
  at: AT,
  kind: "plane.job_changed",
  subject: { itemKind: ItemKind.NONE, jobId: "42" },
  body: { case: "planeJobChanged", value: { jobId: "42", logKind: "priority_changed" } },
};

/** A `ListWatchEvents` answer. */
function page(
  init: MessageInitShape<typeof ListWatchEventsResponseSchema>,
): ListWatchEventsResponse {
  return create(ListWatchEventsResponseSchema, init);
}

/** What the tool answers for `response`: its proto JSON with proto field names. */
function answered(response: ListWatchEventsResponse): unknown {
  return toJson(ListWatchEventsResponseSchema, response, { useProtoFieldName: true });
}

describe("tail_events", () => {
  const fake = new FakeObserve();
  let session: Session;

  /** Calls `tail_events`, which must not fail, and returns its answer. */
  async function tail(args?: Record<string, unknown>): Promise<Record<string, unknown>> {
    const result = await session.call("tail_events", args);
    expect(result.isError).toBe(false);
    return JSON.parse(result.text) as Record<string, unknown>;
  }

  /** The requests received, each checked to name exactly the three kinds and nothing more. */
  function requests(): ListWatchEventsRequest[] {
    return fake.calls.map((call) => {
      expect(call.method).toBe("listWatchEvents");
      const request = call.request as ListWatchEventsRequest;
      expect(request.filter?.kinds).toEqual(KINDS);
      expect(request.includePayload).toBe(false);
      return request;
    });
  }

  beforeAll(async () => {
    await fake.start();
    // Not started: the start renewal would be a call, and a timer, of its own.
    session = await startSession({ fake, root: temporaryRoot(), start: false });
  });

  afterAll(async () => {
    await session.close();
    await fake.close();
  });

  beforeEach(() => {
    fake.reset();
  });

  it("lists from the oldest stored event without a cursor, and answers the page as it came", async () => {
    const response = page({
      events: [ITEM_EVENT, PULL_EVENT, JOB_EVENT],
      nextCursor: "e1.3",
      headCursor: "e1.9",
    });
    fake.queue("listWatchEvents", { value: response });
    const answer = await tail();
    expect(answer).toEqual(answered(response));
    expect(answer).toMatchObject({
      events: KINDS.map((kind) => ({ kind })),
      next_cursor: "e1.3",
      head_cursor: "e1.9",
    });
    expect(answer).not.toHaveProperty("gap");
    expect(requests()).toMatchObject([{ after: "", limit: 25 }]);
  });

  it("reads on from the answer's next_cursor", async () => {
    const first = page({ events: [ITEM_EVENT], nextCursor: "e1.1", headCursor: "e1.2" });
    const second = page({ events: [PULL_EVENT], nextCursor: "e1.2", headCursor: "e1.2" });
    fake.queue("listWatchEvents", { value: first }, { value: second });
    const firstAnswer = await tail();
    const secondAnswer = await tail({ cursor: firstAnswer["next_cursor"] });
    expect(firstAnswer).toEqual(answered(first));
    expect(secondAnswer).toEqual(answered(second));
    expect(requests().map((request) => request.after)).toEqual(["", "e1.1"]);
  });

  it("starts with new events only from a first call's head_cursor", async () => {
    const first = page({ events: [ITEM_EVENT], nextCursor: "e1.1", headCursor: "e1.2" });
    const second = page({ events: [JOB_EVENT], nextCursor: "e1.3", headCursor: "e1.3" });
    fake.queue("listWatchEvents", { value: first }, { value: second });
    const firstAnswer = await tail({ limit: 1 });
    const secondAnswer = await tail({ cursor: firstAnswer["head_cursor"] });
    expect(secondAnswer).toEqual(answered(second));
    expect(requests()).toMatchObject([
      { after: "", limit: 1 },
      { after: "e1.2", limit: 25 },
    ]);
  });

  it.each([
    [
      "GAP_REASON_CURSOR_EXPIRED",
      { gapReason: GapReason.CURSOR_EXPIRED, prunedBefore: AT },
      { pruned_before: "2026-12-16T09:00:00Z" },
    ],
    ["GAP_REASON_STORE_CHANGED", { gapReason: GapReason.STORE_CHANGED }, {}],
  ])("answers a %s gap with the page's events", async (reason, gap, rest) => {
    const response = page({
      events: [ITEM_EVENT, JOB_EVENT],
      nextCursor: "e1.3",
      headCursor: "e1.3",
      gap: { kind: MarkKind.GAP, ...gap },
    });
    fake.queue("listWatchEvents", { value: response });
    const answer = await tail({ cursor: "e0.7" });
    expect(answer).toEqual(answered(response));
    expect(answer["gap"]).toEqual({ kind: "MARK_KIND_GAP", gap_reason: reason, ...rest });
    expect(answer["events"]).toHaveLength(2);
    expect(requests()).toMatchObject([{ after: "e0.7" }]);
  });

  it("makes one WatchService call in the console MCP's name and starts no timer", async () => {
    await tail();
    expect(fake.calls.map(({ method, client }) => ({ method, client }))).toEqual([
      { method: "listWatchEvents", client: "console-mcp" },
    ]);
    expect(session.scheduler.events).toEqual([]);
  });

  it.each([
    [undefined, 25],
    [0, 25],
    [500, 500],
    [1000, 1000],
  ])("sends limit %s as %i", async (limit, sent) => {
    await tail(limit === undefined ? {} : { limit });
    expect(requests().map((request) => request.limit)).toEqual([sent]);
  });

  it("sends an empty cursor as no cursor", async () => {
    await tail({ cursor: "" });
    expect(requests().map((request) => request.after)).toEqual([""]);
  });

  it.each([
    ["filter", { filter: { kinds: ["github.*"] } }],
    ["include_payload", { include_payload: true }],
    ["after", { after: "e1.1" }],
    ["a negative limit", { limit: -1 }],
    ["a fractional limit", { limit: 1.5 }],
  ])("refuses %s and makes no call", async (_, args) => {
    const result = await session.call("tail_events", args);
    expect(result.isError).toBe(true);
    expect(result.text).toMatch(/^invalid argument: /);
    expect(fake.calls).toEqual([]);
  });

  it("answers the plane's refusal of a cursor as one line", async () => {
    fake.queue("listWatchEvents", {
      error: new ConnectError("scripted refusal", Code.InvalidArgument),
    });
    const result = await session.call("tail_events", { cursor: "nonsense" });
    expect(result).toEqual({ isError: true, text: "INVALID_ARGUMENT: scripted refusal" });
    expect(requests().map((request) => request.after)).toEqual(["nonsense"]);
  });
});
