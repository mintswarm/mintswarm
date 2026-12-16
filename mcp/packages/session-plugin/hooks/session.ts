// The mintswarm-session plugin's module. Claude Code calls register when it loads the plugin.
// This file only adapts Claude Code's `$` to the supervisor's host and registers the hooks; every
// `$` call is made plainly at its call site, as the mod loader requires. The module runs the
// session listener and reads only its lines, serves its own two attention tools and two watch
// tools to the model,
// draws the attention pane and the status line's attention row; its `/msw-reload` runs one
// built-in command, `reload-plugins`, through `$.command.run`. It calls no MCP server.
import {
  ADD_SPEC,
  ADD_TOOL,
  COMMAND as ATTENTION,
  DESCRIPTION as ATTENTION_DESCRIPTION,
  NOT_STARTED,
  PANE,
  REMOVE_SPEC,
  REMOVE_TOOL,
  TITLE,
  addedText,
  itemInput,
  openedText,
  paneTree,
  removedText,
  statusTree,
  type Opened,
} from "./attention";
import type {
  Child,
  Chunk,
  CommandEvent,
  EndEvent,
  Engine,
  Host,
  On,
  PromptEvent,
  RenderEvent,
  RenderNode,
  StartEvent,
  StatusLineEvent,
  SubmitAnswer,
  ToolRunAnswer,
  ToolRunEvent,
  ToolSpec,
} from "./api";
import {
  COMMAND,
  DESCRIPTION,
  RELOAD,
  RELOAD_DESCRIPTION,
  USAGE,
  changed,
  fromPerson,
  parse,
  refusal,
  reload,
  reloadFailed,
  reloadRefusal,
  statusText,
} from "./command";
import { Supervisor } from "./supervisor";
import {
  WATCH_ADD_SPEC,
  WATCH_ADD_TOOL,
  WATCH_REMOVE_SPEC,
  WATCH_REMOVE_TOOL,
  unwatchedText,
  watchInput,
  watchedText,
} from "./watch";

/** The plane's watch URL when no option and no manifest default can be read. */
export const DEFAULT_PLANE = "http://127.0.0.1:8788";

/** The listener bundle, under the plugin's root or the session's repository root. */
export const LISTENER = "build/mcp/session-plugin/listener.mjs";

/**
 * The listener bundle: the one under the plugin's root when it is there, as in the plugin
 * archive, and otherwise the one under the session's repository root, as in a mintswarm checkout.
 */
export async function listenerPath(
  pluginRoot: string,
  root: string,
  exists: (path: string) => Promise<boolean>,
): Promise<string> {
  const own = `${pluginRoot}/${LISTENER}`;
  return (await exists(own)) ? own : `${root}/${LISTENER}`;
}

// Module scope outlives `/clear` and `/branch`, which reset `$.state`: it holds the session's
// supervisor, and with it the key the session last used.
let supervisor: Supervisor | undefined;

/** A failure's message. */
function messageOf(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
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

/** A `$.prompt.submit` answer: a refusal names its reason under `drop`. */
export function submitAnswer(raw: unknown): SubmitAnswer {
  if (typeof raw === "object" && raw !== null && "drop" in raw) {
    return { dropped: String(raw.drop) };
  }
  return { delivered: true };
}

/**
 * The origin kinds of a prompt the person wrote: at the terminal, through Remote Control, or in an
 * SDK host, whose person has no other origin. Every other kind, unknown ones included, is not.
 */
const PERSON_ORIGINS: ReadonlySet<unknown> = new Set(["composer", "bridge", "sdk"]);

/** Whether a prompt with this `origin` is the person's own input. */
function isPersonsInput(origin: unknown): boolean {
  return (
    typeof origin === "object" &&
    origin !== null &&
    PERSON_ORIGINS.has((origin as { kind?: unknown }).kind)
  );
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

/**
 * The session's ids: first its key, the desktop app's host session, else Claude Code's session
 * id; then Claude Code's session id too, which a holder record may name when Bash sees no host id.
 */
async function sessionIds($: Engine): Promise<[string, ...string[]]> {
  const host = await orNothing(() => $.env.get("CLAUDE_CODE_HOST_SESSION_ID"));
  const own = await $.session.id();
  return host !== undefined && host !== "" ? [host, own] : [own];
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
    toast: (text) => {
      void orNothing(() => $.ui.toast(text));
    },
    log: (text) => {
      void orNothing(() => $.ui.log(text));
    },
    submit: async (text) => submitAnswer(await $.prompt.submit({ text, wait: false })),
    hold: (work) => {
      void orNothing(() => $.session.waitUntil(work));
    },
    redraw: async () => {
      await $.ui.invalidate("ui.render");
    },
  };
}

/** Opens the attention pane: its answer, or the message the open failed with. */
async function openPane($: Engine): Promise<Opened> {
  try {
    return { answer: await $.ui.open({ id: PANE, title: TITLE }) };
  } catch (error) {
    return { failed: messageOf(error) };
  }
}

/** The `lastError` of a failed open of the attention pane. */
function openFailure(message: string): string {
  return `the attention pane could not be opened: ${message}`;
}

/** Registers one attention tool; why it failed, when it did. */
async function registerTool($: Engine, spec: ToolSpec, full: string): Promise<string | undefined> {
  try {
    const { tool } = await $.tool.register(spec);
    return tool === full
      ? undefined
      : `the ${spec.name} tool was registered as ${tool}, not ${full}, so its calls are not served`;
  } catch (error) {
    return `the ${spec.name} tool could not be registered: ${messageOf(error)}`;
  }
}

/**
 * `session.start`: a new supervisor for the session, which loads its entry and starts. It submits
 * nothing before `returned`, when the hook has returned.
 */
async function start($: Engine, e: StartEvent, returned: Promise<void>): Promise<void> {
  // Clears a status pin an older version left; the attention row is drawn by the StatusLine hook.
  void orNothing(() => $.ui.status(undefined));
  const [session, ...aliases] = await sessionIds($);
  const repo = await orNothing(() => $.session.repo());
  const root = repo?.root ?? (await $.session.root());
  const manifest = await orNothing(() => $.fs.read(`${$.plugin.root}/.claude-plugin/plugin.json`));
  const plane = planeUrl(
    await orNothing(() => $.env.get("CLAUDE_PLUGIN_OPTION_PLANE_WATCH_URL")),
    await orNothing(() => $.settings.read({ key: "pluginConfigs" })),
    $.plugin.name,
    manifest,
  );
  const host = hostOf($);
  const current = new Supervisor({
    host,
    session,
    aliases,
    interactive: e.isInteractive === true,
    root,
    listener: await listenerPath($.plugin.root, root, (path) => host.exists(path)),
    plane,
    env: await orNothing(() => $.env.get("MSW_SESSION_EVENTS")),
  });
  // Nothing above can fail any more, so a failed start leaves the old supervisor working. Its last
  // write lands before the new one reads the entry.
  supervisor?.replace();
  await supervisor?.settled();
  supervisor = current;
  const refused: string[] = [];
  try {
    await $.command.register({
      name: COMMAND,
      description: DESCRIPTION,
      argumentHint: "[toasts|prompts|directives on|off]",
    });
  } catch (error) {
    refused.push(`/${COMMAND} could not be registered: ${messageOf(error)}`);
  }
  for (const [name, description] of [
    [ATTENTION, ATTENTION_DESCRIPTION],
    [RELOAD, RELOAD_DESCRIPTION],
  ] as const) {
    try {
      await $.command.register({ name, description });
    } catch (error) {
      refused.push(`/${name} could not be registered: ${messageOf(error)}`);
    }
  }
  for (const [spec, full] of [
    [ADD_SPEC, ADD_TOOL],
    [REMOVE_SPEC, REMOVE_TOOL],
    [WATCH_ADD_SPEC, WATCH_ADD_TOOL],
    [WATCH_REMOVE_SPEC, WATCH_REMOVE_TOOL],
  ] as const) {
    const failure = await registerTool($, spec, full);
    if (failure !== undefined) {
      refused.push(failure);
    }
  }
  // Not awaited: the hook returns first, so a resubmission never waits on the turn it holds.
  const begun = current.begin(returned).then(async () => {
    for (const message of refused) {
      current.note(message);
    }
    // A pane drawn before the stored list was read draws again with it.
    current.redraw();
    if (current.items().length > 0) {
      const opened = await openPane($);
      if ("failed" in opened) {
        current.note(openFailure(opened.failed));
      }
    }
  });
  void orNothing(() => $.session.waitUntil(begun));
}

/** `classic.SessionStart`: after `/clear` or `/branch`, the entry moves to the new key. */
async function restart($: Engine): Promise<void> {
  const current = supervisor;
  if (current !== undefined) {
    current.rebind(hostOf($));
    const [session, ...aliases] = await sessionIds($);
    await current.rekey(session, aliases);
  }
}

/**
 * `prompt.submit`: passes every prompt on unchanged, and tells the supervisor of one the person
 * wrote, once it entered. It submits nothing itself and waits for no submission, since it runs
 * inside the prompt it would wait on; the supervisor only arms its batch timer.
 */
async function prompted(
  e: PromptEvent,
  next: (e: PromptEvent) => Promise<unknown>,
): Promise<unknown> {
  const result = await next(e);
  if (isPersonsInput(e.origin) && "delivered" in submitAnswer(result)) {
    void orNothing(() => supervisor?.personWrote());
  }
  return result;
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
    const refused = await current.set(request.setting, request.on);
    return refused ?? changed(request.setting, request.on);
  }
  return statusText(current.report());
}

/** `attention_add` and `attention_remove`: a change to the list, answered to the model. */
async function attend($: Engine, e: ToolRunEvent, add: boolean): Promise<ToolRunAnswer> {
  const current = supervisor;
  if (current === undefined) {
    return { deny: `mintswarm: ${NOT_STARTED}` };
  }
  current.rebind(hostOf($));
  const input = itemInput(e, add);
  if ("refused" in input) {
    return { deny: input.refused };
  }
  const change = add ? await current.mark(input.url, input.why) : await current.unmark(input.url);
  if ("refused" in change) {
    return { deny: change.refused };
  }
  if (add) {
    const opened = await openPane($);
    const added = addedText(input.url, change.listed, change.count);
    if ("failed" in opened) {
      current.note(openFailure(opened.failed));
      return { result: `${added} The attention pane could not be opened: ${opened.failed}` };
    }
    return { result: added };
  }
  return { result: removedText(input.url, change.listed, change.count) };
}

/** `watch_add` and `watch_remove`: a change to the hand-watched items, answered to the model. */
async function watch($: Engine, e: ToolRunEvent, add: boolean): Promise<ToolRunAnswer> {
  const current = supervisor;
  if (current === undefined) {
    return { deny: `mintswarm: ${NOT_STARTED}` };
  }
  current.rebind(hostOf($));
  const input = watchInput(e);
  if ("refused" in input) {
    return { deny: input.refused };
  }
  const change = add ? await current.watch(input.url) : await current.unwatch(input.url);
  if ("refused" in change) {
    return { deny: change.refused };
  }
  const answer = add ? watchedText : unwatchedText;
  return { result: answer(input.url, change.listed, change.count) };
}

/** `/msw-attention`: opens the pane, which the person's command places at any width. */
async function openAttention($: Engine): Promise<string> {
  const current = supervisor;
  if (current === undefined) {
    return `/${ATTENTION}: ${NOT_STARTED}`;
  }
  current.rebind(hostOf($));
  return openedText(await openPane($), current.items().length);
}

/**
 * `/msw-reload`: from the person's own input, answers at once and runs the built-in
 * `reload-plugins` after the hook has returned; a refused run is noted and toasted.
 */
function reloadPlugins($: Engine, e: CommandEvent): string {
  if (!fromPerson(e.origin)) {
    return reloadRefusal(e.origin);
  }
  const current = supervisor;
  current?.rebind(hostOf($));
  return reload(
    (request) => $.command.run(request),
    (ms, callback) => $.clock.after(ms, callback),
    (message) => {
      const text = reloadFailed(message);
      if (current === undefined) {
        void orNothing(() => $.ui.log(text));
      } else {
        current.note(text);
      }
      void orNothing(() => $.ui.toast(text));
    },
  );
}

/**
 * The attention pane's drawing. It only reads the list: the supervisor keeps the host of the last
 * session, command or tool hook, since a drawing's `$` is bounded by its drawing, and a press on
 * `Dismiss` writes through that host.
 */
function drawPane($: Engine, e: RenderEvent): RenderNode {
  const current = supervisor;
  const elements = $.ui.resolve(e);
  if (current === undefined) {
    return paneTree(elements, { kind: "not started" }, () => undefined);
  }
  const view = current.isLoaded
    ? { kind: "items" as const, items: current.items() }
    : { kind: "unread" as const };
  return paneTree(elements, view, (url) => current.unmark(url));
}

/**
 * The status line's drawing: the engine's own line, a `statusLine` command's output in it, as
 * `next(e)` draws it from the event unchanged, with the attention row under it when anything
 * waits and `maxRows` leaves room.
 */
async function drawStatusLine(
  $: Engine,
  e: StatusLineEvent,
  next: (e: StatusLineEvent) => Promise<RenderNode>,
): Promise<RenderNode> {
  const engine = await next(e);
  const current = supervisor;
  if (current === undefined) {
    return engine;
  }
  return statusTree($.ui.resolve(e), engine, current.statusView(), e.props);
}

/** Registers the module's hooks. */
export function register(on: On): void {
  on("session.start", async ($, e, next) => {
    let leave: () => void = () => undefined;
    const returned = new Promise<void>((resolve) => {
      leave = resolve;
    });
    await start($, e, returned).catch((error: unknown) => {
      void orNothing(() => $.ui.log(`the session module could not start: ${messageOf(error)}`));
    });
    try {
      return await next(e);
    } finally {
      leave();
    }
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
  on("prompt.submit", (_$, e, next) => prompted(e, next));
  on("command.run", { command: COMMAND }, async ($, e) => ({ text: await run($, e) }));
  on("command.run", { command: ATTENTION }, async ($) => ({ text: await openAttention($) }));
  on("command.run", { command: RELOAD }, ($, e) => Promise.resolve({ text: reloadPlugins($, e) }));
  on("tool.run", { tool: ADD_TOOL }, ($, e) => attend($, e, true));
  on("tool.run", { tool: REMOVE_TOOL }, ($, e) => attend($, e, false));
  on("tool.run", { tool: WATCH_ADD_TOOL }, ($, e) => watch($, e, true));
  on("tool.run", { tool: WATCH_REMOVE_TOOL }, ($, e) => watch($, e, false));
  on("ui.render", { component: "Pane", requestId: PANE }, ($, e) =>
    Promise.resolve(drawPane($, e)),
  );
  on("ui.render", { component: "StatusLine" }, drawStatusLine);
}
