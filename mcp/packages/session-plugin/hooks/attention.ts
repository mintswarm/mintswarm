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
  // eslint-disable-next-line no-control-regex -- control characters are what it removes
  return text.replace(/[\s\u0000-\u001f\u007f]+/g, " ").trim();
}

/** What a tool call gives: its `url` and `why`, one line each, or why the call is refused. */
export type ItemInput =
  { readonly url: string; readonly why: string } | { readonly refused: string };

/** The `url` and, when `needWhy`, the `why` of a tool call. */
export function itemInput(e: ToolRunEvent, needWhy: boolean): ItemInput {
  const url = typeof e["url"] === "string" ? oneLine(e["url"]) : "";
  const why = typeof e["why"] === "string" ? oneLine(e["why"]) : "";
  if (url === "") {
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

/** What `attention_add` answers. */
export function addedText(url: string, replaced: boolean, count: number): string {
  return `${url} ${replaced ? "was replaced on" : "was added to"} the attention list; ${waiting(count)}.`;
}

/** What `attention_remove` answers. */
export function removedText(url: string, listed: boolean, count: number): string {
  return `${url} ${listed ? "was removed from" : "was not on"} the attention list; ${waiting(count)}.`;
}

/** What `/msw-attention` answers once it asked for the pane. */
export function openedText(opened: unknown, count: number): string {
  const answer = (opened ?? {}) as { isPlaced?: unknown; reason?: unknown };
  if (answer.isPlaced === false) {
    const reason = typeof answer.reason === "string" ? `: ${answer.reason}` : "";
    return `mintswarm: the attention pane is not placed yet${reason}; ${waiting(count)}.`;
  }
  return `mintswarm: the attention pane is open; ${waiting(count)}.`;
}

/** What the pane draws: the list, or the line saying the module has not started. */
export type PaneView =
  | { readonly kind: "items"; readonly items: readonly AttentionItem[] }
  | { readonly kind: "not started" };

/**
 * The pane's element tree: one row per item, newest last, with its reason and URL on one line
 * and a `Dismiss` button that calls `dismiss` with its URL; one line when nothing waits, or when
 * the module has not started.
 */
export function paneTree(
  elements: Elements,
  view: PaneView,
  dismiss: (url: string) => unknown,
): RenderNode {
  const { Box, Text, Button } = elements;
  if (view.kind === "not started") {
    return Box({
      flexDirection: "column",
      children: [Text({ dimColor: true, children: `mintswarm: ${NOT_STARTED}` })],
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
          Text({ wrap: "truncate", children: `${oneLine(item.why)}: ${oneLine(item.url)}` }),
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
