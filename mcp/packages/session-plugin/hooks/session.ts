// The mintswarm-session plugin's module. Claude Code calls register when it loads the plugin.
// This file only adapts Claude Code's `$` to the supervisor's host and registers the hooks; every
// `$` call is made plainly at its call site, as the mod loader requires.
import type {
  Child,
  Chunk,
  CommandEvent,
  EndEvent,
  Engine,
  Host,
  On,
  StartEvent,
  SubmitAnswer,
  ToolAnswer,
} from "./api";
import {
  COMMAND,
  DESCRIPTION,
  USAGE,
  changed,
  fromPerson,
  parse,
  refusal,
  statusText,
} from "./command";
import { Supervisor } from "./supervisor";

/** The plane's watch URL when no option and no manifest default can be read. */
export const DEFAULT_PLANE = "http://127.0.0.1:8788";

/** The listener bundle, under the session's repository root. */
export const LISTENER = "build/mcp/session-plugin/listener.mjs";

/** The session MCP's name in the plugin's manifest. */
export const SESSION_MCP = "mintswarm-session";

// Module scope outlives `/clear` and `/branch`, which reset `$.state`: it holds the session's
// supervisor, and with it the key the session last used.
let supervisor: Supervisor | undefined;

/** A failure's message. */
function messageOf(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

/** The server name `$.mcp.call` takes for a plugin's own MCP server. */
export function serverName(plugin: string): string {
  return `plugin:${plugin}:${SESSION_MCP}`;
}

/** A `$.process.read` answer as a chunk: stdout or stderr text, or the end of the child. */
export function chunkOf(raw: unknown): Chunk {
  if (typeof raw !== "object" || raw === null) {
    return { kind: "end" };
  }
  const { stream, text, code, exitCode } = raw as Record<string, unknown>;
  if (typeof text === "string" && (stream === "stdout" || stream === "stderr")) {
    return { kind: stream, text };
  }
  const exit =
    typeof code === "number" ? code : typeof exitCode === "number" ? exitCode : undefined;
  return exit === undefined ? { kind: "end" } : { kind: "end", code: exit };
}

/** A `$.mcp.call` answer as text, or the failure it reports. */
export function toolAnswer(raw: unknown): ToolAnswer {
  if (typeof raw === "string") {
    return { ok: true, text: raw };
  }
  const result = (raw ?? {}) as { content?: unknown; isError?: unknown };
  const text = Array.isArray(result.content)
    ? (result.content as unknown[])
        .map((part) => (part as { text?: unknown }).text)
        .filter((part): part is string => typeof part === "string")
        .join("\n")
    : JSON.stringify(raw);
  return result.isError === true ? { ok: false, error: text } : { ok: true, text };
}

/** A `$.prompt.submit` answer: a refusal names its reason under `drop`. */
export function submitAnswer(raw: unknown): SubmitAnswer {
  if (typeof raw === "object" && raw !== null && "drop" in raw) {
    return { dropped: String(raw.drop) };
  }
  return { delivered: true };
}

/**
 * The plane's watch URL: the plugin option as Claude Code exports it, the option stored for the
 * plugin in `pluginConfigs`, the manifest's default, or the plane's default address.
 */
export function planeUrl(
  option: string | undefined,
  configs: unknown,
  plugin: string,
  manifest: string | undefined,
): string {
  if (option !== undefined && option !== "") {
    return option;
  }
  if (typeof configs === "object" && configs !== null) {
    for (const [id, config] of Object.entries(configs as Record<string, unknown>)) {
      const value = (config as { options?: { plane_watch_url?: unknown } } | null)?.options
        ?.plane_watch_url;
      if (id.startsWith(`${plugin}@`) && typeof value === "string" && value !== "") {
        return value;
      }
    }
  }
  try {
    const parsed = JSON.parse(manifest ?? "") as {
      userConfig?: { plane_watch_url?: { default?: unknown } };
    };
    const fallback = parsed.userConfig?.plane_watch_url?.default;
    if (typeof fallback === "string" && fallback !== "") {
      return fallback;
    }
  } catch {
    // No manifest to read: the plane's default address serves.
  }
  return DEFAULT_PLANE;
}

/** A call that may fail, as its answer or nothing. */
async function orNothing<T>(ask: () => T | Promise<T>): Promise<T | undefined> {
  try {
    return await ask();
  } catch {
    return undefined;
  }
}

/** The session's id: the desktop app's host session, else Claude Code's session id. */
async function sessionId($: Engine): Promise<string> {
  const host = await orNothing(() => $.env.get("CLAUDE_CODE_HOST_SESSION_ID"));
  return host !== undefined && host !== "" ? host : $.session.id();
}

/** The child `$.process.open` started, read and closed through `$.process`. */
async function openChild($: Engine, argv: readonly string[]): Promise<Child> {
  const handle = await $.process.open({ argv: [...argv] });
  return {
    read: async () => chunkOf(await $.process.read(handle)),
    close: async () => {
      await $.process.close(handle);
    },
  };
}

/** The supervisor's host over this hook's `$`. */
function hostOf($: Engine): Host {
  return {
    now: () => Date.now(),
    after: (ms, callback) => $.clock.after(ms, callback),
    version: async () => (await $.session.version()).version,
    storeGet: (key) => $.store.get(key),
    storeSet: (key, value) => $.store.set(key, value),
    storeDelete: (key) => $.store.delete(key),
    storeKeys: () => $.store.keys(),
    exists: async (path) =>
      (await orNothing(() => $.fs.stat(path, { resolve: true }))) !== undefined,
    open: (argv) => openChild($, argv),
    callTool: async (tool) =>
      toolAnswer(await $.mcp.call({ server: serverName($.plugin.name), tool })),
    toast: (text) => {
      void orNothing(() => $.ui.toast(text));
    },
    log: (text) => {
      void orNothing(() => $.ui.log(text));
    },
    submit: async (text) => submitAnswer(await $.prompt.submit({ text })),
    hold: (work) => {
      void orNothing(() => $.session.waitUntil(work));
    },
  };
}

/** `session.start`: a new supervisor for the session, which loads its entry and starts. */
async function start($: Engine, e: StartEvent): Promise<void> {
  supervisor?.end("reload");
  const session = await sessionId($);
  const repo = await orNothing(() => $.session.repo());
  const root = repo?.root ?? (await $.session.root());
  const manifest = await orNothing(() => $.fs.read(`${$.plugin.root}/.claude-plugin/plugin.json`));
  const plane = planeUrl(
    await orNothing(() => $.env.get("CLAUDE_PLUGIN_OPTION_PLANE_WATCH_URL")),
    await orNothing(() => $.settings.read({ key: "pluginConfigs" })),
    $.plugin.name,
    manifest,
  );
  const current = new Supervisor({
    host: hostOf($),
    session,
    interactive: e.isInteractive === true,
    listener: `${root}/${LISTENER}`,
    plane,
    env: await orNothing(() => $.env.get("MSW_SESSION_EVENTS")),
  });
  supervisor = current;
  let refused: string | undefined;
  try {
    await $.command.register({
      name: COMMAND,
      description: DESCRIPTION,
      argumentHint: "[toasts|prompts on|off]",
    });
  } catch (error) {
    refused = `/${COMMAND} could not be registered: ${messageOf(error)}`;
  }
  // Not awaited: the hook returns first, so a resubmission never waits on the turn it holds.
  const begun = current.begin().then(() => {
    if (refused !== undefined) {
      current.note(refused);
    }
  });
  void orNothing(() => $.session.waitUntil(begun));
}

/** `classic.SessionStart`: after `/clear` or `/branch`, the entry moves to the new key. */
async function restart($: Engine): Promise<void> {
  const current = supervisor;
  if (current !== undefined) {
    current.rebind(hostOf($));
    await current.rekey(await sessionId($));
  }
}

/** `/msw-events`: a status, or a setting change from the person's own input. */
async function run($: Engine, e: CommandEvent): Promise<string> {
  const current = supervisor;
  if (current === undefined) {
    return `/${COMMAND}: the session module has not started in this session.`;
  }
  current.rebind(hostOf($));
  const request = parse(e.args);
  if (request.kind === "usage") {
    return USAGE;
  }
  if (request.kind === "set") {
    if (!fromPerson(e.origin)) {
      return refusal(e.origin);
    }
    await current.set(request.setting, request.on);
    return changed(request.setting, request.on);
  }
  let runner: string;
  try {
    const answer = toolAnswer(
      await $.mcp.call({ server: serverName($.plugin.name), tool: "runner_status" }),
    );
    runner = answer.ok ? answer.text : `unavailable (${answer.error})`;
  } catch (error) {
    runner = `unavailable: the session MCP did not answer (${messageOf(error)})`;
  }
  return statusText(current.report(), runner);
}

/** Registers the module's hooks. */
export function register(on: On): void {
  on("session.start", async ($, e, next) => {
    await start($, e).catch((error: unknown) => {
      void orNothing(() => $.ui.log(`the session module could not start: ${messageOf(error)}`));
    });
    return next(e);
  });
  on("classic.SessionStart", async ($, e, next) => {
    await restart($).catch((error: unknown) => {
      void orNothing(() =>
        $.ui.log(`the session module could not follow a new session: ${messageOf(error)}`),
      );
    });
    return next(e);
  });
  on("session.end", async ($, e: EndEvent, next) => {
    supervisor?.end(e.reason);
    return next(e);
  });
  on("classic.SessionEnd", async ($, e: EndEvent, next) => {
    supervisor?.end(e.reason);
    return next(e);
  });
  on("command.run", { command: COMMAND }, async ($, e) => ({ text: await run($, e) }));
}
