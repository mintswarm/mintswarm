import type { JsonObject, JsonValue } from "@bufbuild/protobuf";
import { McpServer } from "@modelcontextprotocol/sdk/server/mcp.js";
import {
  CallToolRequestSchema,
  ListToolsRequestSchema,
  type CallToolResult,
} from "@modelcontextprotocol/sdk/types.js";
import manifest from "../package.json" with { type: "json" };
import { adminTools, findAdminTool, type AdminTool } from "./admin.js";
import { ConfirmPrompter } from "./confirm.js";
import { DIRECTIVE_TOOLS, findDirectiveTool, type DirectiveContext } from "./directives.js";
import { errorLine, failedResult } from "./errors.js";
import { FreshSignInTool } from "./fresh-sign-in.js";
import { SessionRecord, type ProcessIdentity } from "./identity.js";
import { Leases, type Scheduler } from "./leases.js";
import type { Limits } from "./limits.js";
import { LinkTool } from "./link.js";
import { LoginTool } from "./login.js";
import type { Clients, SignIn } from "./plane.js";
import { findTicketTool, TICKET_TOOLS } from "./tickets.js";
import { ArgumentsError, findTool, TOOLS } from "./tools.js";

/** A successful result of one text block. */
function textResult(text: string): CallToolResult {
  return { content: [{ type: "text", text }] };
}

/** The result of a thrown value: an argument failure or a call's failure, as one line. */
function thrownResult(error: unknown): CallToolResult {
  if (error instanceof ArgumentsError) {
    return failedResult(errorLine({ kind: "arguments", message: error.message }));
  }
  return failedResult(errorLine({ kind: "thrown", error }));
}

/** The name of the login tool. */
const LOGIN = "login";

/** The name of the link tool. */
const LINK = "link";

/** The name of the fresh sign-in tool. */
const FRESH_SIGN_IN = "fresh_sign_in";

/**
 * The login, link and fresh sign-in tools, which hold their device flows for the process, and the
 * administration tools, which hold their shown commits and, through the prompter, host codes.
 */
interface FlowTools {
  readonly login: LoginTool;
  readonly link: LinkTool;
  readonly freshSignIn: FreshSignInTool;
  readonly admin: Readonly<Record<string, AdminTool>>;
}

/** Runs the tool `name` with `args`; every thrown failure is one `isError` line. */
async function callTool(
  context: DirectiveContext,
  flows: FlowTools,
  name: string,
  args: Record<string, unknown>,
): Promise<CallToolResult> {
  try {
    if (name === LOGIN) {
      return await flows.login.call(args as JsonObject);
    }
    if (name === LINK) {
      return await flows.link.call(args as JsonObject);
    }
    if (name === FRESH_SIGN_IN) {
      return await flows.freshSignIn.call(args as JsonObject);
    }
    const admin = findAdminTool(flows.admin, name);
    if (admin !== undefined) {
      return await admin.call(args as JsonObject);
    }
    const directive = findDirectiveTool(name);
    if (directive !== undefined) {
      // The arguments came from JSON, so they are JSON.
      return await directive.call(context, args as JsonObject);
    }
    const ticket = findTicketTool(name);
    if (ticket !== undefined) {
      return await ticket.call(context, args as JsonObject);
    }
    const tool = findTool(name);
    if (tool === undefined) {
      return failedResult(errorLine({ kind: "unknown-tool", name }));
    }
    const answer = await tool.call(context.clients, args as JsonValue);
    return textResult(JSON.stringify(answer, null, 2));
  } catch (error) {
    return thrownResult(error);
  }
}

/** The values the console MCP is composed from. */
export interface ConsoleOptions {
  /** The checkout the session record lives under, in `build/console-mcp/sessions/`. */
  readonly root: string;
  /** The process this server runs under, or undefined when it could not be read. */
  readonly identity: ProcessIdentity | undefined;
  readonly scheduler: Scheduler;
  /** The clients, built over a transport that carries `signIn`'s session. */
  readonly clients: Clients;
  /** The mintswarm session token and its store, which the login tool signs in through. */
  readonly signIn: SignIn;
  /** The hold limits, or null when `tool wall-clock` could not be read. */
  readonly limits: Limits | null;
}

/** The composed console MCP. */
export interface Console {
  /** The server, to connect to a transport. */
  readonly mcp: McpServer;
  /** The leases, to start once the server is connected. */
  readonly leases: Leases;
  /** The session's UUID, its `session:` holder. */
  readonly session: string;
}

/**
 * Composes the console MCP: loads or creates the session record, builds the leases, and the
 * server serving the login, link, administration, observe, directive and ticket tools through its
 * own `tools/list` and `tools/call` handlers, so an argument failure is one line too, as an error
 * the plane sends is. The login tool signs in through `signIn` with the `AuthService` client, the
 * link tool links the signed-in identity to GitHub with the same client, and the fresh sign-in and
 * administration tools share one confirm prompter over it. The caller connects `mcp` and then
 * awaits `leases.start()`.
 */
export function startConsole(options: ConsoleOptions): Console {
  const record = SessionRecord.open(options.root, options.identity);
  const session = record.session;
  const leases = new Leases({
    session,
    record,
    scheduler: options.scheduler,
    clients: options.clients,
    limits: options.limits,
  });
  const context: DirectiveContext = { clients: options.clients, session, leases };
  const login = new LoginTool({
    auth: options.clients.auth,
    signIn: options.signIn,
    now: () => options.scheduler.now(),
    scheduler: options.scheduler,
  });
  const link = new LinkTool({
    auth: options.clients.auth,
    now: () => options.scheduler.now(),
  });
  const prompter = new ConfirmPrompter({
    auth: options.clients.auth,
    now: () => options.scheduler.now(),
  });
  const freshSignIn = new FreshSignInTool({
    auth: options.clients.auth,
    now: () => options.scheduler.now(),
    prompter,
  });
  const admin = adminTools({ auth: options.clients.auth, prompter });
  // No tools capability in the options and no registerTool: the SDK then installs no tool handlers.
  const mcp = new McpServer({ name: manifest.name, version: manifest.version });
  mcp.server.registerCapabilities({ tools: {} });
  mcp.server.setRequestHandler(ListToolsRequestSchema, () => ({
    tools: [
      [LOGIN, login] as const,
      [LINK, link] as const,
      [FRESH_SIGN_IN, freshSignIn] as const,
      ...Object.entries(admin),
      ...Object.entries(TOOLS),
      ...Object.entries(DIRECTIVE_TOOLS),
      ...Object.entries(TICKET_TOOLS),
    ].map(([name, tool]) => ({
      name,
      description: tool.description,
      inputSchema: tool.inputSchema,
    })),
  }));
  mcp.server.setRequestHandler(CallToolRequestSchema, (request) =>
    callTool(
      context,
      { login, link, freshSignIn, admin },
      request.params.name,
      request.params.arguments ?? {},
    ),
  );
  return { mcp, leases, session };
}
