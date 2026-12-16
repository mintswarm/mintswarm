import {
  fromJson,
  ScalarType,
  toJson,
  type DescEnum,
  type DescField,
  type DescMessage,
  type DescMethodUnary,
  type JsonValue,
  type MessageShape,
} from "@bufbuild/protobuf";
import type { Client } from "@connectrpc/connect";
import { ObserveService } from "@gen/mintswarm/control/v1/observe_pb";

/** The Control API client the tools call. */
export type ObserveClient = Client<typeof ObserveService>;

/** A JSON Schema object, as `tools/list` advertises a tool's arguments. */
export interface ObjectSchema {
  readonly type: "object";
  readonly properties: Record<string, JsonSchema>;
  readonly additionalProperties: false;
  readonly [key: string]: unknown;
}

/** The JSON Schema of one argument. */
export type JsonSchema = Readonly<Record<string, unknown>>;

/** A tool's arguments that its request message refuses; no call is made. */
export class ArgumentsError extends Error {}

/** One observe tool: one `ObserveService` call, its request read from the tool's arguments. */
export interface Tool {
  /** The RPC the tool calls, such as `ListProjects`. */
  readonly rpc: string;
  readonly description: string;
  readonly inputSchema: ObjectSchema;
  /**
   * Reads `args` as the request's proto JSON, makes the one call and answers the response's proto
   * JSON with proto field names. Throws `ArgumentsError` when the request refuses `args`.
   */
  call(client: ObserveClient, args: JsonValue): Promise<JsonValue>;
}

/** The full name of the one message field kind the tools take: a time. */
const TIMESTAMP = "google.protobuf.Timestamp";

/** The scalar types read as a JSON number. */
const INTEGERS_32: ReadonlySet<ScalarType> = new Set([
  ScalarType.INT32,
  ScalarType.UINT32,
  ScalarType.SINT32,
  ScalarType.FIXED32,
  ScalarType.SFIXED32,
]);

/** The scalar types proto JSON writes as a string and reads as a string or a number. */
const INTEGERS_64: ReadonlySet<ScalarType> = new Set([
  ScalarType.INT64,
  ScalarType.UINT64,
  ScalarType.SINT64,
  ScalarType.FIXED64,
  ScalarType.SFIXED64,
]);

/** The schema of a scalar, or a throw naming `field` for a scalar the tools do not take. */
function scalarSchema(field: DescField, scalar: ScalarType): JsonSchema {
  if (scalar === ScalarType.STRING) {
    return { type: "string" };
  }
  if (scalar === ScalarType.BOOL) {
    return { type: "boolean" };
  }
  if (INTEGERS_32.has(scalar)) {
    return { type: "integer" };
  }
  if (INTEGERS_64.has(scalar)) {
    return { type: ["integer", "string"] };
  }
  throw new Error(
    `${field.parent.typeName}.${field.name}: scalar ${ScalarType[scalar]} is not mapped`,
  );
}

/** The schema of an enum: the names of its values. */
function enumSchema(desc: DescEnum): JsonSchema {
  return { type: "string", enum: desc.values.map((value) => value.name) };
}

/** The schema of a message field, a time only, or a throw naming `field`. */
function messageSchema(field: DescField, desc: DescMessage): JsonSchema {
  if (desc.typeName === TIMESTAMP) {
    return { type: "string", format: "date-time" };
  }
  throw new Error(`${field.parent.typeName}.${field.name}: message ${desc.typeName} is not mapped`);
}

/** The schema of one request field. */
function fieldSchema(field: DescField): JsonSchema {
  switch (field.fieldKind) {
    case "scalar":
      return scalarSchema(field, field.scalar);
    case "enum":
      return enumSchema(field.enum);
    case "message":
      return messageSchema(field, field.message);
    case "list": {
      switch (field.listKind) {
        case "scalar":
          return { type: "array", items: scalarSchema(field, field.scalar) };
        case "enum":
          return { type: "array", items: enumSchema(field.enum) };
        case "message":
          return { type: "array", items: messageSchema(field, field.message) };
        default: {
          const unreachable: never = field;
          throw new Error(`Unhandled: ${String(unreachable)}`);
        }
      }
    }
    case "map":
      throw new Error(`${field.parent.typeName}.${field.name}: maps are not mapped`);
    default: {
      const unreachable: never = field;
      throw new Error(`Unhandled: ${String(unreachable)}`);
    }
  }
}

/**
 * The JSON Schema of a request message's proto JSON, keyed by proto field names, with no other
 * keys. A field kind the tools do not take throws, so no schema is ever looser than its request.
 */
export function inputSchema(desc: DescMessage): ObjectSchema {
  return {
    type: "object",
    properties: Object.fromEntries(desc.fields.map((field) => [field.name, fieldSchema(field)])),
    additionalProperties: false,
  };
}

/** The tool of `method`, which `call` makes on the client. */
function tool<I extends DescMessage, O extends DescMessage>(
  method: DescMethodUnary<I, O>,
  description: string,
  call: (client: ObserveClient, request: MessageShape<I>) => Promise<MessageShape<O>>,
): Tool {
  return {
    rpc: method.name,
    description,
    inputSchema: inputSchema(method.input),
    async call(client, args) {
      let request: MessageShape<I>;
      try {
        request = fromJson(method.input, args);
      } catch (error) {
        throw new ArgumentsError(error instanceof Error ? error.message : String(error));
      }
      const response = await call(client, request);
      return toJson(method.output, response, { useProtoFieldName: true });
    },
  };
}

const methods = ObserveService.method;

/** The observe tools the console MCP serves, by name. */
export const TOOLS: Readonly<Record<string, Tool>> = {
  list_projects: tool(
    methods.listProjects,
    "Lists the plane's projects, one page at a time, through ObserveService.ListProjects.",
    (client, request) => client.listProjects(request),
  ),
  list_items: tool(
    methods.listItems,
    "Lists a project's work items, newest update first and filtered by state, kind or waiter, through ObserveService.ListItems.",
    (client, request) => client.listItems(request),
  ),
  get_item: tool(
    methods.getItem,
    "Returns one work item by its issue number, with its state and linked pull requests, through ObserveService.GetItem.",
    (client, request) => client.getItem(request),
  ),
  list_pulls: tool(
    methods.listPulls,
    "Lists a project's pull requests, filtered by repository, phase or linked item, through ObserveService.ListPulls.",
    (client, request) => client.listPulls(request),
  ),
  get_pull: tool(
    methods.getPull,
    "Returns one pull request by its repository and number, through ObserveService.GetPull.",
    (client, request) => client.getPull(request),
  ),
  list_jobs: tool(
    methods.listJobs,
    "Lists a project's jobs on the queue, filtered by status, executor, class or readiness, through ObserveService.ListJobs.",
    (client, request) => client.listJobs(request),
  ),
  get_job: tool(
    methods.getJob,
    "Returns one job on the queue by its id, through ObserveService.GetJob.",
    (client, request) => client.getJob(request),
  ),
  get_budget: tool(
    methods.getBudget,
    "Returns what is left of the harness accounts a project's runners use, as the runners last reported it: " +
      "one entry per account nickname, or per runner that names none, with its usage limits, throttle and each runner's report, through ObserveService.GetBudget. " +
      "Empty accounts: no runner of the project that is registered and not revoked has connected, so the plane has no figures. " +
      "Empty limits: the account's runners have reported none, as for an API-key account or before a first figure. " +
      "A limit with no used_percent: every figure for it has reset, is unreadable, or has no reset time and comes from a runner that is no longer live. " +
      'None of these means "unlimited" or "0 % used". ' +
      "used_percent is a lower bound, at least this much used, and last_seen is not a figure's age. " +
      "Fields at their default are left out: an absent accounts, limits or reports is empty, and an absent live, throttled or reset is false.",
    (client, request) => client.getBudget(request),
  ),
  list_runs: tool(
    methods.listStageRuns,
    "Lists a project's stage runs, newest first, filtered by item, stage kind or whether they still run, through ObserveService.ListStageRuns.",
    (client, request) => client.listStageRuns(request),
  ),
};

/** The tool named `name`, or undefined when the console MCP serves none of that name. */
export function findTool(name: string): Tool | undefined {
  return Object.hasOwn(TOOLS, name) ? TOOLS[name] : undefined;
}
