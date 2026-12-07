import { McpServer } from "@modelcontextprotocol/sdk/server/mcp.js";
import manifest from "../package.json" with { type: "json" };

/** The console MCP server, with no tools yet. */
export function createServer(): McpServer {
  return new McpServer({ name: manifest.name, version: manifest.version });
}
