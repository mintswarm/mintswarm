import { TOOLS as JOB_TOOLS } from "@mintswarm/job-mcp/tools";
import { z } from "zod";

/** The arguments of a tool that takes none: an extra argument is an argument failure. */
export const noArgs = z.strictObject({});

/**
 * The tools the session MCP serves, in the order `tools/list` gives them, with their descriptions
 * and argument schemas. `save_memory` and `recall` are the job MCP's own.
 */
export const TOOLS = {
  runner_start: {
    description:
      "Start the runner daemon the checkout's sessions share, from the checkout's built binary in build/runner/, and answer its status; answer the status of the daemon that already runs. It keeps running when this session reloads or ends.",
    args: noArgs,
    readOnly: false,
  },
  runner_stop: {
    description:
      "Stop the runner daemon the checkout's sessions share, whichever session started it.",
    args: noArgs,
    readOnly: false,
  },
  runner_restart: {
    description:
      "Stop the runner daemon the checkout's sessions share and start the checkout's built runner again, so a rebuilt binary runs; a binary that cannot run leaves the daemon running. /msw-reload, or /reload-plugins, typed by the person, also restarts the session MCP and the listener on their newest builds, and replaces the daemon when its binary was rebuilt.",
    args: noArgs,
    readOnly: false,
  },
  runner_status: {
    description: "Report the running daemon's version and its connection to the plane.",
    args: noArgs,
    readOnly: true,
  },
  project_facts: {
    description:
      "Return the project's repositories, each with its key, its owner/name and its work branch, as the plane told the runner.",
    args: noArgs,
    readOnly: true,
  },
  save_memory: { ...JOB_TOOLS.save_memory, readOnly: false },
  recall: { ...JOB_TOOLS.recall, readOnly: false },
} as const;

/** The name of a tool the session MCP serves. */
export type ToolName = keyof typeof TOOLS;

/** Whether `name` names a tool the session MCP serves. */
export function isToolName(name: string): name is ToolName {
  return Object.hasOwn(TOOLS, name);
}

/** The JSON Schema of a tool's arguments, as `tools/list` advertises it. */
export function inputSchema(name: ToolName): { type: "object"; [key: string]: unknown } {
  const schema: Record<string, unknown> = z.toJSONSchema(TOOLS[name].args, { io: "input" });
  // The dialect is left out: the MCP tool schema carries none.
  delete schema["$schema"];
  return { ...schema, type: "object" };
}
