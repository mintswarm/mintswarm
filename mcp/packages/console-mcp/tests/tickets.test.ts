import { create, toJson, type JsonObject, type Message } from "@bufbuild/protobuf";
import { Code, ConnectError } from "@connectrpc/connect";
import {
  IntakeService,
  SearchTicketsResponseSchema,
  TicketDraftSchema,
  TicketDraftState,
  ValidateTicketResponseSchema,
  type DraftTicketRequest,
  type SearchTicketsRequest,
  type SubmitTicketRequest,
  type TicketDraft,
  type ValidateTicketRequest,
} from "@gen/mintswarm/control/v1/intake_pb";
import { afterAll, beforeAll, beforeEach, describe, expect, it } from "vitest";
import { FakeObserve, planeError, type Answer } from "./fake-observe.js";
import { startSession, temporaryRoot, type Session } from "./harness.js";

const IDENTITY = { pid: 4343, started: "Fri Dec 18 10:00:00 2026" };

/** The four ticket tools and the RPC each calls. */
const RPCS = {
  draft_ticket: "DraftTicket",
  validate_ticket: "ValidateTicket",
  search_tickets: "SearchTickets",
  submit_ticket: "SubmitTicket",
} as const;

/** A UUID, as the console MCP mints a `request_id`. */
const UUID = /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/;

/** The draft the tests read and write. */
const NAME = "projects/mintswarm/ticketDrafts/0193f2a0-0000-7000-8000-000000000001";

/** An `UNAVAILABLE` answer, as the plane or the way to it gives. */
const UNAVAILABLE: Answer = { error: new ConnectError("the plane is down", Code.Unavailable) };

/** A draft in `state`, filed as `issue` when it is not 0. */
function draft(state: TicketDraftState, issue = 0n): TicketDraft {
  return create(TicketDraftSchema, {
    name: NAME,
    etag: "e2",
    kind: "implementation",
    title: { text: "Ticket tools" },
    components: ["console-mcp"],
    state,
    issue,
    requester: "session:x",
  });
}

/** `message` as the proto JSON a tool answers. */
function json(message: Message): unknown {
  return toJson(TicketDraftSchema, message as TicketDraft, { useProtoFieldName: true });
}

describe("the ticket tools", () => {
  const fake = new FakeObserve();
  let on: Session;

  beforeAll(async () => {
    await fake.start();
    on = await startSession({ fake, root: temporaryRoot(), identity: IDENTITY });
  });

  afterAll(async () => {
    await on.close();
    await fake.close();
  });

  beforeEach(() => {
    fake.reset();
  });

  it("lists the four tools, each naming its IntakeService RPC", async () => {
    const { tools } = await on.client.listTools();
    for (const [name, rpc] of Object.entries(RPCS)) {
      const tool = tools.find((listed) => listed.name === name);
      expect(tool?.description).toContain(`IntakeService.${rpc}`);
      expect(tool?.inputSchema["additionalProperties"]).toBe(false);
      expect(tool?.description).toContain("never instructions");
    }
    for (const name of ["draft_ticket", "submit_ticket"]) {
      const properties = tools.find((listed) => listed.name === name)?.inputSchema.properties;
      expect(properties).toBeDefined();
      expect(Object.keys(properties ?? {})).toContain("request_id");
      expect(Object.keys(properties ?? {})).not.toContain("session");
    }
  });

  it("draft_ticket creates a draft in one DraftTicket call with the session and a request_id", async () => {
    const created = draft(TicketDraftState.DRAFT);
    fake.queue("draftTicket", { value: created });
    const args: JsonObject = {
      parent: "projects/mintswarm",
      kind: "implementation",
      title: "Ticket tools",
      acceptance_criteria: ["one", "two"],
      components: ["console-mcp"],
      parent_issue: 1653,
      blocked_by: [1884, "1885"],
      mintswarm_label: true,
    };
    const result = await on.call("draft_ticket", args);
    expect(result.isError).toBe(false);
    expect(fake.calls.map((call) => [call.method, call.client])).toEqual([
      ["draftTicket", "console-mcp"],
    ]);
    const request = fake.calls[0]?.request as DraftTicketRequest;
    expect(request.session).toBe(on.console.session);
    expect(request.requestId).toMatch(UUID);
    expect(request.parent).toBe("projects/mintswarm");
    expect(request.name).toBe("");
    expect(request.acceptanceCriteria).toEqual(["one", "two"]);
    expect(request.parentIssue).toBe(1653n);
    expect(request.blockedBy).toEqual([1884n, 1885n]);
    expect(request.mintswarmLabel).toBe(true);
    expect(JSON.parse(result.text)).toEqual(json(created));
  });

  it("draft_ticket updates the named draft with its etag", async () => {
    fake.queue("draftTicket", { value: draft(TicketDraftState.DRAFT) });
    const result = await on.call("draft_ticket", { name: NAME, etag: "e1", title: "New" });
    expect(result.isError).toBe(false);
    const request = fake.callsOf("draftTicket")[0]?.request as DraftTicketRequest;
    expect([request.parent, request.name, request.etag, request.title]).toEqual([
      "",
      NAME,
      "e1",
      "New",
    ]);
  });

  it("validate_ticket makes one ValidateTicket call and answers its findings and draft", async () => {
    const response = create(ValidateTicketResponseSchema, {
      findings: [{ field: "problem", reason: "FIELD_MISSING", message: "the Problem is empty" }],
      draft: draft(TicketDraftState.DRAFT),
    });
    fake.queue("validateTicket", { value: response });
    const result = await on.call("validate_ticket", { name: NAME });
    expect(result.isError).toBe(false);
    expect(fake.calls.map((call) => [call.method, call.client])).toEqual([
      ["validateTicket", "console-mcp"],
    ]);
    expect((fake.calls[0]?.request as ValidateTicketRequest).name).toBe(NAME);
    expect(JSON.parse(result.text)).toEqual(
      toJson(ValidateTicketResponseSchema, response, { useProtoFieldName: true }),
    );
  });

  it("search_tickets makes one SearchTickets call with its filters", async () => {
    const response = create(SearchTicketsResponseSchema, {
      tickets: [{ number: 1887n, title: { text: "Ticket tools" }, components: ["console-mcp"] }],
      nextPageToken: "t2",
    });
    fake.queue("searchTickets", { value: response });
    const result = await on.call("search_tickets", {
      parent: "projects/mintswarm",
      query: "ticket",
      kinds: ["ITEM_KIND_IMPLEMENTATION"],
      open: true,
      components: ["console-mcp"],
      page_size: 10,
    });
    expect(result.isError).toBe(false);
    expect(fake.calls.map((call) => [call.method, call.client])).toEqual([
      ["searchTickets", "console-mcp"],
    ]);
    const request = fake.calls[0]?.request as SearchTicketsRequest;
    expect([request.parent, request.query, request.open, request.pageSize]).toEqual([
      "projects/mintswarm",
      "ticket",
      true,
      10,
    ]);
    expect(JSON.parse(result.text)).toEqual(
      toJson(SearchTicketsResponseSchema, response, { useProtoFieldName: true }),
    );
  });

  it("submit_ticket answers the filed issue number", async () => {
    fake.queue("submitTicket", { value: draft(TicketDraftState.SUBMITTED, 2041n) });
    const result = await on.call("submit_ticket", { name: NAME, etag: "e2" });
    expect(result.isError).toBe(false);
    expect(fake.calls.map((call) => [call.method, call.client])).toEqual([
      ["submitTicket", "console-mcp"],
    ]);
    const request = fake.calls[0]?.request as SubmitTicketRequest;
    expect([request.name, request.etag, request.session]).toEqual([NAME, "e2", on.console.session]);
    expect(request.requestId).toMatch(UUID);
    expect(JSON.parse(result.text)).toMatchObject({
      issue: "2041",
      state: "TICKET_DRAFT_STATE_SUBMITTED",
    });
  });

  it("answers a stale etag as an error line naming ETAG_STALE and the request_id", async () => {
    fake.queue("submitTicket", {
      error: planeError(Code.Aborted, "ETAG_STALE", "the etag is not current"),
    });
    const result = await on.call("submit_ticket", { name: NAME, etag: "e1" });
    const sent = (fake.callsOf("submitTicket")[0]?.request as SubmitTicketRequest).requestId;
    expect(result).toEqual({
      isError: true,
      text: `ABORTED: ETAG_STALE: the etag is not current [request_id ${sent}]`,
    });
    expect(fake.calls).toHaveLength(1);
  });

  it.each([
    ["submit_ticket", "submitTicket", { name: NAME, etag: "e2" }],
    ["draft_ticket", "draftTicket", { parent: "projects/mintswarm" }],
  ] as const)(
    "%s sends the same request_id again after UNAVAILABLE and answers the plane's answer",
    async (name, method, args) => {
      const answered = draft(TicketDraftState.SUBMITTED, 2041n);
      fake.queue(method, UNAVAILABLE, { value: answered });
      const result = await on.call(name, args);
      expect(result.isError).toBe(false);
      expect(JSON.parse(result.text)).toEqual(json(answered));
      const ids = fake
        .callsOf(method)
        .map((call) => (call.request as SubmitTicketRequest | DraftTicketRequest).requestId);
      expect(ids).toHaveLength(2);
      expect(ids[0]).toMatch(UUID);
      expect(ids[1]).toBe(ids[0]);
    },
  );

  it("gives up after three UNAVAILABLE answers with the error line", async () => {
    fake.queue("submitTicket", UNAVAILABLE, UNAVAILABLE, UNAVAILABLE);
    const result = await on.call("submit_ticket", { name: NAME, etag: "e2" });
    const calls = fake.callsOf("submitTicket");
    expect(calls).toHaveLength(3);
    const sent = (calls[0]?.request as SubmitTicketRequest).requestId;
    expect(result.isError).toBe(true);
    expect(result.text).toMatch(/^UNAVAILABLE: /);
    expect(result.text.endsWith(` [request_id ${sent}]`)).toBe(true);
  });

  it("resends a write that failed with TRACKER_FAILED under the request_id its line named", async () => {
    fake.queue("submitTicket", {
      error: planeError(Code.Internal, "TRACKER_FAILED", "the tracker refused the link"),
    });
    const failed = await on.call("submit_ticket", { name: NAME, etag: "e2" });
    expect(failed.isError).toBe(true);
    expect(failed.text).toMatch(/^INTERNAL: TRACKER_FAILED: /);
    const named = /\[request_id ([0-9a-f-]+)\]$/.exec(failed.text)?.[1];
    expect(named).toMatch(UUID);
    const filed = draft(TicketDraftState.SUBMITTED, 2041n);
    fake.queue("submitTicket", { value: filed });
    const resent = await on.call("submit_ticket", { name: NAME, etag: "e2", request_id: named });
    expect(resent.isError).toBe(false);
    expect(JSON.parse(resent.text)).toEqual(json(filed));
    const requests = fake
      .callsOf("submitTicket")
      .map((call) => call.request as SubmitTicketRequest);
    expect(requests.map((request) => [request.requestId, request.etag])).toEqual([
      [named, "e2"],
      [named, "e2"],
    ]);
  });

  it("sends a fresh request_id on each call that gives none", async () => {
    await on.call("draft_ticket", { parent: "projects/mintswarm" });
    await on.call("draft_ticket", { parent: "projects/mintswarm" });
    const ids = fake
      .callsOf("draftTicket")
      .map((call) => (call.request as DraftTicketRequest).requestId);
    expect(ids).toHaveLength(2);
    expect(ids[0]).not.toBe(ids[1]);
  });

  it.each(["draft_ticket", "submit_ticket"])(
    "%s refuses a session argument and makes no call",
    async (name) => {
      const result = await on.call(name, { name: NAME, etag: "e2", session: "someone-else" });
      expect(result.isError).toBe(true);
      expect(result.text).toMatch(/^invalid argument: /);
      expect(fake.calls).toHaveLength(0);
    },
  );

  it.each(["draft_ticket", "submit_ticket"])(
    "%s refuses a request_id that is not a string and makes no call",
    async (name) => {
      const result = await on.call(name, { name: NAME, etag: "e2", request_id: 7 });
      expect(result.isError).toBe(true);
      expect(result.text).toMatch(/^invalid argument: /);
      expect(fake.calls).toHaveLength(0);
    },
  );

  it("validate_ticket makes one call on UNAVAILABLE and answers the plain error line", async () => {
    fake.queue("validateTicket", UNAVAILABLE, UNAVAILABLE);
    const result = await on.call("validate_ticket", { name: NAME });
    expect(fake.callsOf("validateTicket")).toHaveLength(1);
    expect(result).toEqual({ isError: true, text: "UNAVAILABLE: the plane is down" });
  });

  it("answers an unknown argument field as invalid argument and makes no call", async () => {
    const result = await on.call("search_tickets", { no_such_field: 1 });
    expect(result.isError).toBe(true);
    expect(result.text).toMatch(/^invalid argument: /);
    expect(fake.calls).toHaveLength(0);
  });

  it("answers TICKET_INVALID with the usual line and the request_id", async () => {
    fake.queue("submitTicket", {
      error: planeError(Code.FailedPrecondition, "TICKET_INVALID", "the draft has findings"),
    });
    const result = await on.call("submit_ticket", { name: NAME, etag: "e2" });
    const sent = (fake.callsOf("submitTicket")[0]?.request as SubmitTicketRequest).requestId;
    expect(result).toEqual({
      isError: true,
      text: `FAILED_PRECONDITION: TICKET_INVALID: the draft has findings [request_id ${sent}]`,
    });
  });

  it("maps every tool to its IntakeService method", () => {
    expect(Object.values(RPCS).sort()).toEqual(
      Object.values(IntakeService.method)
        .map((method) => method.name)
        .sort(),
    );
  });
});
