// The session's attention list as the model and the person meet it: the two tools the module
// registers for the model, their inputs and answers, and the pane that draws the list. The list
// itself lives in the session's store entry; the supervisor changes it.
import type { AttentionItem, Elements, RenderNode, ToolRunEvent, ToolSpec } from "./api";

/** The plugin's name, as `.claude-plugin/plugin.json` gives it; the tools are listed under it. */
export const PLUGIN = "mintswarm-session";

/** The tool that adds an item. */
export const ADD = "attention_add";

/** The tool that removes an item. */
export const REMOVE = "attention_remove";

/** `attention_add`'s full name, which its `tool.run` hook matches. */
export const ADD_TOOL = "mcp__mintswarm-session__attention_add";

/** `attention_remove`'s full name, which its `tool.run` hook matches. */
export const REMOVE_TOOL = "mcp__mintswarm-session__attention_remove";

/** The pane's id. */
export const PANE = "msw-attention";

/** The pane's title. */
export const TITLE = "Attention";

/** The command that opens the pane, without the slash. */
export const COMMAND = "msw-attention";

/** What the command menu shows. */
export const DESCRIPTION = "Open the pane of the items this session marked for the maintainer.";

/** What every hook says when the module has not started in this session. */
export const NOT_STARTED = "the session module has not started in this session.";

/** The `attention_add` tool. */
export const ADD_SPEC: ToolSpec = {
  name: ADD,
  description:
    "Adds an item to this session's attention list, which the maintainer sees in the msw-attention pane. " +
    "Call it whenever the session assigns an issue or PR to the maintainer, asks them a question, " +
    "hands them an external step, or escalates an item. `url` is the item's full URL; `why` is one line " +
    "saying what is asked of them, such as `plan approval` or `ready PR`. Adding a URL already listed " +
    "replaces its item, so an escalation calls it again with the escalation as `why`.",
  inputSchema: {
    type: "object",
    properties: {
      url: { type: "string", description: "The item's full URL." },
      why: { type: "string", description: "What is asked of the maintainer, in one line." },
    },
    required: ["url", "why"],
    additionalProperties: false,
  },
  isDeferred: false,
};

/** The `attention_remove` tool. */
export const REMOVE_SPEC: ToolSpec = {
  name: REMOVE,
  description:
    "Removes an item from this session's attention list. Call it whenever the session releases an " +
    "issue or PR from the maintainer: once they decided, once it landed or closed, or once the " +
    "question or external step it was added for is answered. `url` is the item's full URL, as it was added.",
  inputSchema: {
    type: "object",
    properties: { url: { type: "string", description: "The item's full URL." } },
    required: ["url"],
    additionalProperties: false,
  },
  isDeferred: false,
};

/** `text` on one line: every run of white space or control characters becomes one space. */
export function oneLine(text: string): string {
  // The class removes control characters by design, which is what no-control-regex flags.
  // eslint-disable-next-line no-control-regex -- control characters are what it removes
  return text.replace(/[\s\u0000-\u001f\u007f-\u009f]+/g, " ").trim();
}

/** Whether `url` is a full https URL. */
function isFullUrl(url: string): boolean {
  try {
    return new URL(url).protocol === "https:";
  } catch {
    return false;
  }
}

/** A GitHub issue's or pull request's path: owner, repository, kind and number. */
const GITHUB_ITEM = /^\/[^/]+\/[^/]+\/(issues|pull)\/([1-9][0-9]*)\/?$/;

/**
 * The short text an item's link shows, in the pane and on the status line: `#N` for a GitHub
 * issue, `PR#N` for a pull request, a fragment such as a comment's left out; any other URL as it
 * stands.
 */
export function shortLabel(url: string): string {
  let parsed: URL;
  try {
    parsed = new URL(url);
  } catch {
    return url;
  }
  if (parsed.protocol !== "https:" || parsed.host !== "github.com" || parsed.search !== "") {
    return url;
  }
  const match = GITHUB_ITEM.exec(parsed.pathname);
  if (match === null) {
    return url;
  }
  return match[1] === "pull" ? `PR#${match[2] ?? ""}` : `#${match[2] ?? ""}`;
}

/** What a tool call gives: its `url` and `why`, one line each, or why the call is refused. */
export type ItemInput =
  { readonly url: string; readonly why: string } | { readonly refused: string };

/** The `url` and, when `needWhy`, the `why` of a tool call. */
export function itemInput(e: ToolRunEvent, needWhy: boolean): ItemInput {
  const url = typeof e["url"] === "string" ? oneLine(e["url"]) : "";
  const why = typeof e["why"] === "string" ? oneLine(e["why"]) : "";
  if (!isFullUrl(url)) {
    return { refused: "`url` must be the item's full URL." };
  }
  if (needWhy && why === "") {
    return { refused: "`why` must say in one line what is asked of the maintainer." };
  }
  return { url, why };
}

/** `count` items, in words. */
function waiting(count: number): string {
  return count === 1 ? "1 item waits" : `${String(count)} items wait`;
}

/** The status line's notice while the listener has waited for the runner past its grace period. */
export const WAITING_FOR_RUNNER = "waiting for the runner";

/** `url` as the URL parser writes it, spaces and other unsafe characters percent-encoded. */
function hrefOf(url: string): string {
  try {
    return new URL(url).href;
  } catch {
    return url;
  }
}

/**
 * `url` as a markdown link whose text is its `shortLabel`: the brackets and backslashes of the
 * text are escaped, and the target is the parsed URL's `href`, with spaces and other unsafe
 * characters and its parentheses percent-encoded, so the link stays whole.
 */
export function markdownLink(url: string): string {
  const text = shortLabel(url).replace(/[\\[\]]/g, "\\$&");
  const target = hrefOf(url).replace(/\(/g, "%28").replace(/\)/g, "%29");
  return `[${text}](${target})`;
}

/**
 * The plugin's status line: every waiting item as a markdown link, in list order and separated
 * by one space, or nothing to clear it when none waits; while the listener waits for the runner,
 * its notice comes first and the links follow it. Claude Code puts the plugin's name before it.
 */
export function statusLine(
  items: readonly AttentionItem[],
  waitingForRunner = false,
): string | undefined {
  const links = items.map((item) => markdownLink(item.url)).join(" ");
  if (waitingForRunner) {
    return links === "" ? WAITING_FOR_RUNNER : `${WAITING_FOR_RUNNER}; ${links}`;
  }
  return links === "" ? undefined : links;
}

/** What `attention_add` answers. */
export function addedText(url: string, replaced: boolean, count: number): string {
  return `${url} ${replaced ? "was replaced on" : "was added to"} the attention list; ${waiting(count)}.`;
}

/** What `attention_remove` answers. */
export function removedText(url: string, listed: boolean, count: number): string {
  return `${url} ${listed ? "was removed from" : "was not on"} the attention list; ${waiting(count)}.`;
}

/** What `$.ui.open` did: its answer, or the message it failed with. */
export type Opened = { readonly answer: unknown } | { readonly failed: string };

/** What `/msw-attention` answers once it asked for the pane. */
export function openedText(opened: Opened, count: number): string {
  if ("failed" in opened) {
    return `mintswarm: the attention pane could not be opened: ${opened.failed}; ${waiting(count)}.`;
  }
  const answer = (opened.answer ?? {}) as { isPlaced?: unknown; reason?: unknown };
  if (answer.isPlaced === false) {
    const reason = typeof answer.reason === "string" ? `: ${answer.reason}` : "";
    return `mintswarm: the attention pane is not placed yet${reason}; ${waiting(count)}.`;
  }
  return `mintswarm: the attention pane is open; ${waiting(count)}.`;
}

/** What the pane draws while the session's stored entry is not read: still pending, or failed. */
export const UNREAD = "the attention list is not read yet.";

/**
 * What the pane draws: the list, the line saying the stored entry has not been read, or the
 * line saying the module has not started.
 */
export type PaneView =
  | { readonly kind: "items"; readonly items: readonly AttentionItem[] }
  | { readonly kind: "unread" }
  | { readonly kind: "not started" };

/**
 * The pane's element tree: one row per item, newest last, with a short clickable reference to
 * the item first, a link whose `href` is the URL and whose text is its `shortLabel`, which never
 * wraps or shrinks; then its reason, which takes the remaining width and is cut to one line; then
 * a `Dismiss` button that calls `dismiss` with its URL. One line when nothing waits, when the
 * entry is unread, or when the module has not started.
 */
export function paneTree(
  elements: Elements,
  view: PaneView,
  dismiss: (url: string) => unknown,
): RenderNode {
  const { Box, Text, Link, Button } = elements;
  if (view.kind !== "items") {
    const line = view.kind === "unread" ? UNREAD : NOT_STARTED;
    return Box({
      flexDirection: "column",
      children: [Text({ dimColor: true, children: `mintswarm: ${line}` })],
    });
  }
  if (view.items.length === 0) {
    return Box({
      flexDirection: "column",
      children: [Text({ dimColor: true, children: "Nothing waits on the maintainer." })],
    });
  }
  return Box({
    flexDirection: "column",
    children: view.items.map((item) =>
      Box({
        flexDirection: "row",
        gap: 1,
        children: [
          Box({
            flexShrink: 0,
            children: [Link({ href: item.url, children: shortLabel(oneLine(item.url)) })],
          }),
          Box({
            flexGrow: 1,
            flexShrink: 1,
            children: [Text({ wrap: "truncate", children: oneLine(item.why) })],
          }),
          Button({
            key: item.url,
            onPress: () => dismiss(item.url),
            children: "Dismiss",
          }),
        ],
      }),
    ),
  });
}
