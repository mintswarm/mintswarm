import {
  create,
  fromJson,
  toJson,
  type JsonObject,
  type JsonValue,
  type MessageInitShape,
} from "@bufbuild/protobuf";
import {
  ReleaseDirectiveRequestSchema,
  type ReleaseDirectiveRequest,
  type ReleaseDirectiveResponse,
} from "@gen/mintswarm/control/v1/control_pb";
import {
  ListDirectivesRequestSchema,
  ListDirectivesResponseSchema,
} from "@gen/mintswarm/control/v1/observe_pb";
import { DirectiveSchema, type Directive } from "@gen/mintswarm/control/v1/resources_pb";
import type { CallToolResult } from "@modelcontextprotocol/sdk/types.js";
import { z } from "zod";
import {
  errorLine,
  failedResult,
  isUnavailable,
  LOGIN_HINT,
  refusalOf,
  type Refusal,
} from "./errors.js";
import { requestId, type Fence } from "./identity.js";
import type { HoldLimitRelease, LeaseState, Leases } from "./leases.js";
import type { Clients } from "./plane.js";
import {
  advertisedSchema,
  ArgumentsError,
  inputSchema,
  parseArguments,
  type ObjectSchema,
} from "./tools.js";

/** What a directive tool calls with: the plane's clients, this session's UUID and its leases. */
export interface DirectiveContext {
  readonly clients: Clients;
  readonly session: string;
  readonly leases: Leases;
}

/** One directive tool: its answer comes from Control API calls made for the call. */
export interface DirectiveTool {
  readonly description: string;
  readonly inputSchema: ObjectSchema;
  /** Answers the call; throws `ArgumentsError` for arguments it refuses before any call. */
  call(context: DirectiveContext, args: JsonObject): Promise<CallToolResult>;
}

/** The reason of a job that is gone or not offered, which the session treats as a no-op. */
const NOT_FOUND_REASON = "DIRECTIVE_NOT_FOUND";

/** How many times an acknowledgement is tried while the plane answers `UNAVAILABLE`. */
const ACKNOWLEDGE_ATTEMPTS = 3;

/** The line an acknowledgement answers when the hold limits could not be read. */
const NO_LIMITS_LINE =
  "the console MCP cannot hold directives: it could not read the hold limits from mintswarm-runner tool wall-clock";

/** A successful result of `value` as JSON. */
function answer(value: JsonValue): CallToolResult {
  return { content: [{ type: "text", text: JSON.stringify(value, null, 2) }] };
}

/** A failed result of `value` as one JSON line. */
function refused(value: JsonValue): CallToolResult {
  return failedResult(JSON.stringify(value));
}

/**
 * `refusal` as JSON, with the reason left out when it has none, and a `hint` to log in again when
 * the plane refused the session.
 */
function refusalJson(refusal: Refusal): JsonObject {
  const json: JsonObject =
    refusal.reason === undefined
      ? { code: refusal.code, message: refusal.message }
      : { code: refusal.code, reason: refusal.reason, message: refusal.message };
  return refusal.code === "UNAUTHENTICATED" ? { ...json, hint: LOGIN_HINT } : json;
}

/** `directive` as proto JSON with proto field names. */
function directiveJson(directive: Directive | undefined): JsonValue {
  return directive === undefined
    ? null
    : toJson(DirectiveSchema, directive, { useProtoFieldName: true });
}

/** A release's answer: the directive after it and the directives it granted. */
function releaseJson(response: ReleaseDirectiveResponse): JsonObject {
  return {
    directive: directiveJson(response.directive),
    granted: response.granted.map((directive) => directiveJson(directive)),
  };
}

/** The `directive_list` arguments' schema: `ListDirectivesRequest`'s, without `session`. */
function listSchema(): ObjectSchema {
  const derived = inputSchema(ListDirectivesRequestSchema);
  const properties = Object.fromEntries(
    Object.entries(derived.properties).filter(([name]) => name !== "session"),
  );
  return { ...derived, properties };
}

const acknowledgeArguments = z.strictObject({
  job: z.string().describe("The directive's job id."),
});

const artefact = z.strictObject({
  number: z
    .union([z.number().int().nonnegative(), z.string().regex(/^\d+$/)])
    .describe("The artefact's per-issue number."),
  sha256: z.string().describe("The artefact's canonical sha256, in lower-case hex."),
});

const published = z
  .strictObject({
    artefacts: z
      .array(artefact)
      .optional()
      .describe("The artefacts published on the item's issue, each by number and sha256."),
    head: z.string().optional().describe("The full commit id pushed, for the built-in push."),
    outcome: z
      .string()
      .optional()
      .describe(
        "The action's outcome, for prepare and commit, which leave nothing on the tracker.",
      ),
  })
  .refine(
    (value) =>
      [value.artefacts, value.head, value.outcome].filter((place) => place !== undefined).length ===
      1,
    { message: "published takes exactly one of artefacts, head or outcome" },
  );

const releaseArguments = z
  .strictObject({
    job: z.string().describe("The held directive's job id."),
    abandoned: z.strictObject({}).optional().describe("The session gave up: an empty object."),
    published: published.optional().describe("The session published its result, and where."),
  })
  .refine((value) => (value.abandoned === undefined) !== (value.published === undefined), {
    message: "a release takes exactly one of abandoned or published",
  });

type ReleaseArguments = z.infer<typeof releaseArguments>;

/** The `result` of a release request for `args`. */
function releaseResult(
  args: ReleaseArguments,
): NonNullable<MessageInitShape<typeof ReleaseDirectiveRequestSchema>["result"]> {
  const place = args.published;
  if (place === undefined) {
    return { case: "abandoned", value: {} };
  }
  if (place.artefacts !== undefined) {
    const artefacts = place.artefacts.map((named) => ({
      number: BigInt(named.number),
      sha256: named.sha256,
    }));
    return { case: "published", value: { place: { case: "artefacts", value: { artefacts } } } };
  }
  return {
    case: "published",
    value: {
      place:
        place.head !== undefined
          ? { case: "head", value: place.head }
          : { case: "outcome", value: place.outcome ?? "" },
    },
  };
}

/** The report of a release whose fence the hold limit took, once its own release has ended. */
function holdLimitReport(release: HoldLimitRelease): CallToolResult {
  const holdLimit: JsonObject = release.released
    ? { released: true, directive: directiveJson(release.response.directive) }
    : { released: false };
  return refused({ hold_limit: holdLimit, lease: "unknown" });
}

/**
 * The report of a release whose `fence` the hold limit took, or undefined when the hold limit did
 * not take it.
 */
function takenReport(leases: Leases, fence: Fence): Promise<CallToolResult> | undefined {
  return leases.releasing(fence)?.then(holdLimitReport);
}

/**
 * The report of a refused release: the refusal, and the lease's state by a fresh renewal. When the
 * hold limit took the fence, before that renewal or during it, its own release is reported instead;
 * a fence already given up is not renewed.
 */
async function refusalReport(
  context: DirectiveContext,
  fence: Fence,
  error: unknown,
): Promise<CallToolResult> {
  const { leases } = context;
  const taken = takenReport(leases, fence);
  if (taken !== undefined) {
    return taken;
  }
  const lease: LeaseState = await leases.freshState(fence);
  return takenReport(leases, fence) ?? refused({ refusal: refusalJson(refusalOf(error)), lease });
}

/**
 * Releases `fence` with `request`, retrying with the same `request_id` after each renewal outcome
 * while the plane answers `UNAVAILABLE`. It stops when the hold limit takes the fence, during an
 * attempt or a wait, and reports the hold limit's release unless the plane answers the attempt with
 * success. It retries one last time once a renewal answers the fence revoked, and reports
 * `UNAVAILABLE` once the lease's last expiry has passed.
 */
async function release(
  context: DirectiveContext,
  fence: Fence,
  request: ReleaseDirectiveRequest,
): Promise<CallToolResult> {
  const { leases } = context;
  const attempt = async (): Promise<
    { ok: true; response: ReleaseDirectiveResponse } | { ok: false; error: unknown }
  > => {
    try {
      return { ok: true, response: await context.clients.control.releaseDirective(request) };
    } catch (error) {
      return { ok: false, error };
    }
  };
  let expiresAt = leases.expiresAt(fence);
  let outcome = await attempt();
  while (!outcome.ok && isUnavailable(outcome.error)) {
    if (leases.releasing(fence) === undefined) {
      await leases.nextRenewal();
    }
    const taken = takenReport(leases, fence);
    if (taken !== undefined) {
      return taken;
    }
    if (!leases.isHeld(fence)) {
      outcome = await attempt();
      break;
    }
    expiresAt = leases.expiresAt(fence) ?? expiresAt;
    if (expiresAt !== undefined && context.leases.now() > expiresAt) {
      return refused({ refusal: refusalJson(refusalOf(outcome.error)), lease: "unknown" });
    }
    outcome = await attempt();
  }
  if (outcome.ok) {
    leases.released(fence);
    return answer(releaseJson(outcome.response));
  }
  return refusalReport(context, fence, outcome.error);
}

/** The directive tools the console MCP serves, by name. */
export const DIRECTIVE_TOOLS: Readonly<Record<string, DirectiveTool>> = {
  directive_list: {
    description:
      "Lists this session's directives, the pending ones and then those it holds, through one ObserveService.ListDirectives call with the session's id.",
    inputSchema: listSchema(),
    async call(context, args) {
      if (Object.hasOwn(args, "session")) {
        throw new ArgumentsError("session is this console MCP's own and is not an argument");
      }
      let request;
      try {
        request = fromJson(ListDirectivesRequestSchema, { ...args, session: context.session });
      } catch (error) {
        throw new ArgumentsError(error instanceof Error ? error.message : String(error));
      }
      const response = await context.clients.observe.listDirectives(request);
      return answer(toJson(ListDirectivesResponseSchema, response, { useProtoFieldName: true }));
    },
  },
  directive_acknowledge: {
    description:
      "Takes a pending directive's job under a lease held by this session, through ControlService.AcknowledgeDirective, and renews the lease until it is released or its hold limit passes. A job that is gone or not offered answers a no-op.",
    inputSchema: advertisedSchema(acknowledgeArguments),
    async call(context, args) {
      const { job } = parseArguments(acknowledgeArguments, args);
      if (!context.leases.canHold()) {
        return failedResult(NO_LIMITS_LINE);
      }
      const request = { job, session: context.session, requestId: requestId() };
      let failure: unknown;
      for (let attempt = 0; attempt < ACKNOWLEDGE_ATTEMPTS; attempt += 1) {
        try {
          const directive = await context.clients.control.acknowledgeDirective(request);
          await context.leases.take(directive);
          return answer(directiveJson(directive));
        } catch (error) {
          failure = error;
          if (!isUnavailable(error)) {
            break;
          }
        }
      }
      const refusal = refusalOf(failure);
      if (refusal.reason === NOT_FOUND_REASON) {
        return answer({ no_op: true, reason: refusal.reason, message: refusal.message });
      }
      return failedResult(errorLine({ kind: "thrown", error: failure }));
    },
  },
  directive_release: {
    description:
      "Releases a directive this session holds, through ControlService.ReleaseDirective: abandoned, or published with its artefacts, its pushed head or its outcome. A refusal answers its code, reason and message with the lease's state: held, revoked or unknown. When the hold limit took the fence, a release that does not succeed answers hold_limit in place of the refusal: whether the hold limit's own release succeeded, with the directive after it, and lease unknown.",
    inputSchema: advertisedSchema(releaseArguments),
    async call(context, args) {
      const parsed = parseArguments(releaseArguments, args);
      const fence = context.leases.fence(parsed.job);
      if (fence === undefined) {
        throw new ArgumentsError(`this session holds no directive of job ${parsed.job}`);
      }
      const request = create(ReleaseDirectiveRequestSchema, {
        job: fence.job,
        session: context.session,
        attempt: fence.attempt,
        leaseEpoch: fence.leaseEpoch,
        requestId: requestId(),
        result: releaseResult(parsed),
      });
      return release(context, fence, request);
    },
  },
};

/** The directive tool named `name`, or undefined when there is none of that name. */
export function findDirectiveTool(name: string): DirectiveTool | undefined {
  return Object.hasOwn(DIRECTIVE_TOOLS, name) ? DIRECTIVE_TOOLS[name] : undefined;
}
