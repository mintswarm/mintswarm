import { create, type JsonObject, type Message } from "@bufbuild/protobuf";
import {
  ActionKind,
  AvailabilityReason,
  AvailabilityState,
  type ActionAvailability,
} from "@gen/mintswarm/auth/v1/availability_pb";
import {
  ListItemsResponseSchema,
  ListPullsResponseSchema,
} from "@gen/mintswarm/control/v1/observe_pb";
import { ItemSchema, PullSchema } from "@gen/mintswarm/control/v1/resources_pb";
import { afterAll, beforeAll, beforeEach, describe, expect, it } from "vitest";
import { findTool } from "../src/tools.js";
import { FakeObserve, type Method } from "./fake-observe.js";
import { startSession, temporaryRoot, type Session } from "./harness.js";

/*
 * Every list below is one that `decide` in crates/core/src/availability.rs gives one caller, over
 * the role rows of crates/core/src/action_endpoints.rs: every action an item or pull request lists,
 * in its order, with the URL of `urls::fallback_url` for `open_on_github`.
 */

/** The issue the item lists are of. */
const ISSUE = "https://github.com/mintswarm/mintswarm/issues/673";

/** The pull request the pull lists are of. */
const PULL = "https://github.com/mintswarm/mintswarm/pull/1830";

/** One entry as `decide` builds it: `act` and `confirm` carry no reason and no url. */
function entry(
  action: ActionKind,
  state: AvailabilityState,
  reason: AvailabilityReason = AvailabilityReason.UNSPECIFIED,
  url = "",
): Omit<ActionAvailability, "$typeName"> {
  return { action, state, reason, url };
}

/** An `open_on_github` entry of `action` for `reason` at `url`. */
function open(
  action: ActionKind,
  reason: AvailabilityReason,
  url: string,
): Omit<ActionAvailability, "$typeName"> {
  return entry(action, AvailabilityState.OPEN_ON_GITHUB, reason, url);
}

/** One availability case: the plane's list and the proto JSON the tool answers for it. */
interface Case {
  readonly plane: Omit<ActionAvailability, "$typeName">[];
  readonly json: JsonObject[];
}

/**
 * A pull request for a caller with write: comment, the labels and review need at most triage and
 * pass; add label confirms; merge needs write and is never offered to a person, so not trusted.
 */
const PULL_WRITE: Case = {
  plane: [
    entry(ActionKind.COMMENT, AvailabilityState.ACT),
    entry(ActionKind.ADD_LABEL, AvailabilityState.CONFIRM),
    entry(ActionKind.REMOVE_LABEL, AvailabilityState.ACT),
    entry(ActionKind.REVIEW, AvailabilityState.ACT),
    open(ActionKind.MERGE, AvailabilityReason.NOT_TRUSTED, PULL),
  ],
  json: [
    { action: "ACTION_KIND_COMMENT", state: "AVAILABILITY_STATE_ACT" },
    { action: "ACTION_KIND_ADD_LABEL", state: "AVAILABILITY_STATE_CONFIRM" },
    { action: "ACTION_KIND_REMOVE_LABEL", state: "AVAILABILITY_STATE_ACT" },
    { action: "ACTION_KIND_REVIEW", state: "AVAILABILITY_STATE_ACT" },
    {
      action: "ACTION_KIND_MERGE",
      state: "AVAILABILITY_STATE_OPEN_ON_GITHUB",
      url: PULL,
      reason: "AVAILABILITY_REASON_NOT_TRUSTED",
    },
  ],
};

/**
 * An item for a caller with triage, under approval rows that do not count them: comment and the
 * labels pass, set field confirms, update artefact needs write, and the approvals are not trusted.
 */
const ITEM_TRIAGE: Case = {
  plane: [
    entry(ActionKind.COMMENT, AvailabilityState.ACT),
    entry(ActionKind.ADD_LABEL, AvailabilityState.ACT),
    entry(ActionKind.REMOVE_LABEL, AvailabilityState.ACT),
    entry(ActionKind.SET_FIELD, AvailabilityState.CONFIRM),
    open(ActionKind.UPDATE_ARTEFACT, AvailabilityReason.INSUFFICIENT_ROLE, ISSUE),
    open(ActionKind.APPROVE_DESIGN, AvailabilityReason.NOT_TRUSTED, ISSUE),
    open(ActionKind.APPROVE_PLAN, AvailabilityReason.NOT_TRUSTED, ISSUE),
    open(ActionKind.APPROVE_DECOMPOSITION, AvailabilityReason.NOT_TRUSTED, ISSUE),
  ],
  json: [
    { action: "ACTION_KIND_COMMENT", state: "AVAILABILITY_STATE_ACT" },
    { action: "ACTION_KIND_ADD_LABEL", state: "AVAILABILITY_STATE_ACT" },
    { action: "ACTION_KIND_REMOVE_LABEL", state: "AVAILABILITY_STATE_ACT" },
    { action: "ACTION_KIND_SET_FIELD", state: "AVAILABILITY_STATE_CONFIRM" },
    {
      action: "ACTION_KIND_UPDATE_ARTEFACT",
      state: "AVAILABILITY_STATE_OPEN_ON_GITHUB",
      url: ISSUE,
      reason: "AVAILABILITY_REASON_INSUFFICIENT_ROLE",
    },
    {
      action: "ACTION_KIND_APPROVE_DESIGN",
      state: "AVAILABILITY_STATE_OPEN_ON_GITHUB",
      url: ISSUE,
      reason: "AVAILABILITY_REASON_NOT_TRUSTED",
    },
    {
      action: "ACTION_KIND_APPROVE_PLAN",
      state: "AVAILABILITY_STATE_OPEN_ON_GITHUB",
      url: ISSUE,
      reason: "AVAILABILITY_REASON_NOT_TRUSTED",
    },
    {
      action: "ACTION_KIND_APPROVE_DECOMPOSITION",
      state: "AVAILABILITY_STATE_OPEN_ON_GITHUB",
      url: ISSUE,
      reason: "AVAILABILITY_REASON_NOT_TRUSTED",
    },
  ],
};

/** The actions an item lists, in `decide`'s order, by enum value and by name. */
const ITEM_ACTIONS: [ActionKind, string][] = [
  [ActionKind.COMMENT, "ACTION_KIND_COMMENT"],
  [ActionKind.ADD_LABEL, "ACTION_KIND_ADD_LABEL"],
  [ActionKind.REMOVE_LABEL, "ACTION_KIND_REMOVE_LABEL"],
  [ActionKind.SET_FIELD, "ACTION_KIND_SET_FIELD"],
  [ActionKind.UPDATE_ARTEFACT, "ACTION_KIND_UPDATE_ARTEFACT"],
  [ActionKind.APPROVE_DESIGN, "ACTION_KIND_APPROVE_DESIGN"],
  [ActionKind.APPROVE_PLAN, "ACTION_KIND_APPROVE_PLAN"],
  [ActionKind.APPROVE_DECOMPOSITION, "ACTION_KIND_APPROVE_DECOMPOSITION"],
];

/** The actions a pull request lists, in `decide`'s order, with each one's fallback URL. */
const PULL_ACTIONS: [ActionKind, string, string][] = [
  [ActionKind.COMMENT, "ACTION_KIND_COMMENT", PULL],
  [ActionKind.ADD_LABEL, "ACTION_KIND_ADD_LABEL", PULL],
  [ActionKind.REMOVE_LABEL, "ACTION_KIND_REMOVE_LABEL", PULL],
  [ActionKind.REVIEW, "ACTION_KIND_REVIEW", `${PULL}/files`],
  [ActionKind.MERGE, "ACTION_KIND_MERGE", PULL],
];

/** No link: the link check comes before every check made per action. */
const ITEM_NO_LINK: Case = {
  plane: ITEM_ACTIONS.map(([action]) => open(action, AvailabilityReason.NO_LINK, ISSUE)),
  json: ITEM_ACTIONS.map(([, action]) => ({
    action,
    state: "AVAILABILITY_STATE_OPEN_ON_GITHUB",
    url: ISSUE,
    reason: "AVAILABILITY_REASON_NO_LINK",
  })),
};

/** No link on a pull request, each action at its own fallback URL. */
const PULL_NO_LINK: Case = {
  plane: PULL_ACTIONS.map(([action, , url]) => open(action, AvailabilityReason.NO_LINK, url)),
  json: PULL_ACTIONS.map(([, action, url]) => ({
    action,
    state: "AVAILABILITY_STATE_OPEN_ON_GITHUB",
    url,
    reason: "AVAILABILITY_REASON_NO_LINK",
  })),
};

/** A hidden entry of `action`, for a non-interactive session: no url. */
function hidden(action: ActionKind): Omit<ActionAvailability, "$typeName"> {
  return entry(action, AvailabilityState.HIDDEN, AvailabilityReason.NON_INTERACTIVE_SESSION);
}

/** A non-interactive session on an item. */
const ITEM_HIDDEN: Case = {
  plane: ITEM_ACTIONS.map(([action]) => hidden(action)),
  json: ITEM_ACTIONS.map(([, action]) => ({
    action,
    state: "AVAILABILITY_STATE_HIDDEN",
    reason: "AVAILABILITY_REASON_NON_INTERACTIVE_SESSION",
  })),
};

/** A non-interactive session on a pull request. */
const PULL_HIDDEN: Case = {
  plane: PULL_ACTIONS.map(([action]) => hidden(action)),
  json: PULL_ACTIONS.map(([, action]) => ({
    action,
    state: "AVAILABILITY_STATE_HIDDEN",
    reason: "AVAILABILITY_REASON_NON_INTERACTIVE_SESSION",
  })),
};

/** An item answer with `availability`. */
function item(availability: Case["plane"]): Message {
  return create(ItemSchema, { project: "mintswarm", number: 673n, availability });
}

/** A pull request answer with `availability`. */
function pull(availability: Case["plane"]): Message {
  return create(PullSchema, {
    project: "mintswarm",
    repository: "mintswarm/mintswarm",
    number: 1830n,
    availability,
  });
}

/** One tool's way of answering an item or pull request: its RPC, arguments and answer shapes. */
interface ToolShape {
  readonly method: Method;
  readonly args: JsonObject;
  readonly value: (availability: Case["plane"]) => Message;
  readonly availability: (answer: JsonObject) => unknown;
}

const ITEM_TOOLS: Record<string, ToolShape> = {
  get_item: {
    method: "getItem",
    args: { project: "mintswarm", number: 673 },
    value: item,
    availability: (answer) => answer["availability"],
  },
  list_items: {
    method: "listItems",
    args: { project: "mintswarm" },
    value: (availability) =>
      create(ListItemsResponseSchema, {
        items: [{ project: "mintswarm", number: 673n, availability }],
      }),
    availability: (answer) => (answer["items"] as JsonObject[])[0]?.["availability"],
  },
};

const PULL_TOOLS: Record<string, ToolShape> = {
  get_pull: {
    method: "getPull",
    args: { project: "mintswarm", owner: "mintswarm", repo: "mintswarm", number: 1830 },
    value: pull,
    availability: (answer) => answer["availability"],
  },
  list_pulls: {
    method: "listPulls",
    args: { project: "mintswarm" },
    value: (availability) =>
      create(ListPullsResponseSchema, {
        pulls: [
          { project: "mintswarm", repository: "mintswarm/mintswarm", number: 1830n, availability },
        ],
      }),
    availability: (answer) => (answer["pulls"] as JsonObject[])[0]?.["availability"],
  },
};

describe("availability in item and pull request results", { timeout: 30_000 }, () => {
  const fake = new FakeObserve();
  let session: Session | undefined;

  /** The answer of `name` when the plane answers `shape`'s value with `availability`. */
  async function answered(
    name: string,
    shape: ToolShape,
    availability: Case["plane"],
  ): Promise<JsonObject> {
    const on = session;
    if (on === undefined) {
      throw new Error("the session has not started");
    }
    fake.answers.set(shape.method, { value: shape.value(availability) });
    const result = await on.call(name, shape.args);
    expect(result.isError).toBe(false);
    return JSON.parse(result.text) as JsonObject;
  }

  beforeAll(async () => {
    await fake.start();
    session = await startSession({ fake, root: temporaryRoot() });
  });

  afterAll(async () => {
    await session?.close();
    await fake.close();
  });

  beforeEach(() => {
    fake.reset();
  });

  const itemCases: [string, Case][] = [
    ["a caller with triage", ITEM_TRIAGE],
    ["a caller with no link", ITEM_NO_LINK],
    ["a non-interactive session", ITEM_HIDDEN],
  ];
  const pullCases: [string, Case][] = [
    ["a caller with write", PULL_WRITE],
    ["a caller with no link", PULL_NO_LINK],
    ["a non-interactive session", PULL_HIDDEN],
  ];

  for (const [name, shape] of Object.entries(ITEM_TOOLS)) {
    it.each(itemCases)(
      `${name} answers the availability of %s as the plane gave it`,
      async (_, c) => {
        expect(shape.availability(await answered(name, shape, c.plane))).toEqual(c.json);
      },
    );

    it(`${name} answers no availability key for an empty list`, async () => {
      const answer = await answered(name, shape, []);
      const holder = name === "get_item" ? answer : (answer["items"] as JsonObject[])[0];
      expect(holder).toBeDefined();
      expect(holder !== undefined && Object.hasOwn(holder, "availability")).toBe(false);
    });
  }

  for (const [name, shape] of Object.entries(PULL_TOOLS)) {
    it.each(pullCases)(
      `${name} answers the availability of %s as the plane gave it`,
      async (_, c) => {
        expect(shape.availability(await answered(name, shape, c.plane))).toEqual(c.json);
      },
    );
  }

  it.each(["get_item", "list_items", "get_pull", "list_pulls"])(
    "%s says what availability and an absent one mean",
    (name) => {
      const description = findTool(name)?.description ?? "";
      expect(description).toContain("availability");
      expect(description).toContain("not evaluated");
      expect(description).toContain("AVAILABILITY_STATE_OPEN_ON_GITHUB");
      expect(description).toContain("fallback URL");
    },
  );
});
