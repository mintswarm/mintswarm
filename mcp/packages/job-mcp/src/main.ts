#!/usr/bin/env node
import { parseArgs } from "node:util";
import { StdioServerTransport } from "@modelcontextprotocol/sdk/server/stdio.js";
import { createServer, type ServerOptions } from "./server.js";

/** The flags every job MCP is started with; each is required and must not be empty. */
const FLAGS = ["job", "step", "socket"] as const;

/** Parses the launch flags, or returns the one line that says why they are wrong. */
function parseFlags(argv: string[]): ServerOptions | string {
  let values: Partial<Record<(typeof FLAGS)[number], string>>;
  try {
    ({ values } = parseArgs({
      args: argv,
      strict: true,
      allowPositionals: false,
      options: {
        job: { type: "string" },
        step: { type: "string" },
        socket: { type: "string" },
      },
    }));
  } catch (error) {
    return error instanceof Error ? error.message : String(error);
  }
  for (const flag of FLAGS) {
    if (values[flag] === undefined || values[flag] === "") {
      return `--${flag} is required and must not be empty`;
    }
  }
  const { job = "", step = "", socket = "" } = values;
  return { binding: { job, step }, socket };
}

/** Starts the server on stdio, or exits with 2 and one line on stderr when a flag is wrong. */
async function main(): Promise<void> {
  const options = parseFlags(process.argv.slice(2));
  if (typeof options === "string") {
    process.stderr.write(`job-mcp: ${options.replace(/[\r\n]+/g, " ")}\n`);
    process.exitCode = 2;
    return;
  }
  await createServer(options).connect(new StdioServerTransport());
}

await main();
