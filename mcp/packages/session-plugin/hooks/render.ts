// What the session sees: toasts for the person and prompt lines for the agent. A prompt line holds
// only the plane's summary and validated fields. A branch name, a title or any other untrusted
// text is never rendered, except the body of a comment or review by the maintainer, which is
// quoted under a line naming its author.
import type { MarkJson, PendingLine, WatchEventJson } from "./api";
import type { Decision } from "./rules";

/** What every toast starts with, so the person can tell mintswarm's from other mods'. */
export const TOAST_PREFIX = "mintswarm: ";

/** The validated attributes a prompt line may show, beside `event` and `action`. */
const SHOWN_ATTRIBUTES = [
  "conclusion",
  "head_sha",
  "pull_requests",
  "review_state",
  "reasons",
  "job_kind",
  "attempt",
] as const;

/** What a `directive-pending` line asks of the session. */
export const DIRECTIVE_ASK =
  "list it with the mintswarm-console server's directive_list tool and take it with directive_acknowledge";

/** A value made of these characters only is shown; anything else is left out. */
const PLAIN = /^[A-Za-z0-9_.,:-]{1,200}$/;

/** A GitHub login, a bot's included. */
const LOGIN = /^[A-Za-z0-9-]{1,39}(\[bot\])?$/;

/** A web address with no space, quote or angle bracket. */
const URL_FORM = /^https:\/\/[A-Za-z0-9./#_?=&%~+-]{1,300}$/;

/** `value` when it has the form `form`, else nothing. */
function checked(value: string | undefined, form: RegExp): string | undefined {
  return value !== undefined && form.test(value) ? value : undefined;
}

/** One line of text: the summary is the plane's own, and never spans lines. */
function oneLine(text: string): string {
  return text.replace(/[\r\n\t]+/g, " ").trim();
}

/** The actor's class without its enum prefix, for example `MAINTAINER`. */
function className(event: WatchEventJson): string | undefined {
  return checked(event.actor?.class?.replace(/^ACTOR_CLASS_/, ""), /^[A-Z_]{1,40}$/);
}

/** A toast's text. */
export function toastText(event: WatchEventJson): string {
  const kind = checked(event.kind, PLAIN) ?? "a plane";
  return `${TOAST_PREFIX}${oneLine(event.summary ?? `${kind} event`)}`;
}

/** A backtick fence longer than any run of backticks in `text`, and at least three long. */
function fenceFor(text: string): string {
  let longest = 0;
  for (const run of text.match(/`+/g) ?? []) {
    longest = Math.max(longest, run.length);
  }
  return "`".repeat(Math.max(3, longest + 1));
}

/** The maintainer's comment or review body, quoted under a line naming its author. */
function maintainerQuote(event: WatchEventJson, login: string | undefined): string | undefined {
  if (event.actor?.class !== "ACTOR_CLASS_MAINTAINER") {
    return undefined;
  }
  const body = event.githubWebhook?.body;
  if (body?.text === undefined || body.text === "") {
    return undefined;
  }
  const fence = fenceFor(body.text);
  const cut = body.truncated === true ? " (cut short)" : "";
  return `${login ?? "The maintainer"} (MAINTAINER) wrote${cut}:\n${fence}\n${body.text}\n${fence}`;
}

/** The prompt line for one event, with the maintainer's quote under it when there is one. */
export function promptLine(event: WatchEventJson, decision: Decision): string {
  const login = checked(event.actor?.login, LOGIN);
  const parts = [`- ${decision.rule}: ${oneLine(event.summary ?? "")}`];
  const actorClass = className(event);
  if (login !== undefined || actorClass !== undefined) {
    parts.push(`by ${login ?? "?"}${actorClass === undefined ? "" : ` (${actorClass})`}`);
  }
  for (const key of ["event", "action", ...SHOWN_ATTRIBUTES]) {
    const value = checked(event.attributes?.[key], PLAIN);
    if (value !== undefined) {
      parts.push(`${key} ${value}`);
    }
  }
  const url = checked(event.subject?.url, URL_FORM);
  if (url !== undefined) {
    parts.push(`url ${url}`);
  }
  if (decision.workBranch !== undefined) {
    parts.push(`work branch ${decision.workBranch}`);
  }
  const id = checked(event.id, /^[A-Za-z0-9-]{1,64}$/);
  if (id !== undefined) {
    parts.push(`id ${id}`);
  }
  if (decision.rule === "directive-pending") {
    parts.push(DIRECTIVE_ASK);
  }
  const line = parts.join("; ");
  const quote = maintainerQuote(event, login);
  return quote === undefined ? line : `${line}\n${quote}`;
}

/** The time a `GAP` mark says events were lost before, when it has a valid one. */
function prunedBefore(mark: MarkJson): string {
  return checked(mark.prunedBefore, /^[0-9T:.Z+-]{10,40}$/) ?? "an unknown time";
}

/** The toast for a `GAP` mark. */
export function gapToast(mark: MarkJson): string {
  return `${TOAST_PREFIX}events lost before ${prunedBefore(mark)}`;
}

/** The pending line a `GAP` mark gives with prompts on: a request to sweep the lost period. */
export function gapLine(mark: MarkJson): string {
  const reason = checked(mark.gapReason, /^[A-Z_]{1,40}$/) ?? "GAP_REASON_UNKNOWN";
  return `- gap: plane events before ${prunedBefore(mark)} were lost (${reason}); sweep the tracker for that period, since the session may have missed comments, CI results and pushes.`;
}

/** The one toast that stands for more than ten catch-up toasts. */
export function digestToast(count: number): string {
  return `${TOAST_PREFIX}${String(count)} events arrived while the session was away`;
}

/** A duration in whole seconds, or whole minutes from two minutes on. */
function duration(ms: number): string {
  const seconds = Math.max(0, Math.round(ms / 1000));
  return seconds < 120 ? `${String(seconds)} s` : `${String(Math.round(seconds / 60))} min`;
}

/** The runner's own message, on one line and cut to 200 characters. */
function runnerMessage(message: string): string {
  return oneLine(message).slice(0, 200);
}

/** The pending line for a listener that has not reached the runner daemon for `waitedMs`. */
export function runnerWaitLine(message: string, waitedMs: number): string {
  return `- runner: the session listener has not reached the runner daemon for ${duration(waitedMs)} (${runnerMessage(message)}), so no plane events reach this session; check it with runner_status and start it with runner_start.`;
}

/** The toast for a listener that has not reached the runner daemon past the grace period. */
export function runnerWaitToast(message: string): string {
  return `${TOAST_PREFIX}the listener cannot reach the runner daemon, so no plane events arrive (${runnerMessage(message)})`;
}

/** The toast once the listener reaches the runner daemon again after a reported wait. */
export function runnerBackToast(): string {
  return `${TOAST_PREFIX}the listener reaches the runner daemon again`;
}

/** The note above lines that were being submitted when the session stopped. */
export const RESUBMIT_NOTE =
  "These lines were being submitted when the session last stopped, so they may repeat an earlier prompt:";

/** The submission for a batch: a header, then the lines; lines once in flight go under a note. */
export function batchText(lines: readonly PendingLine[], resubmitted: ReadonlySet<string>): string {
  const again = lines.filter((line) => resubmitted.has(line.id)).map((line) => line.text);
  const fresh = lines.filter((line) => !resubmitted.has(line.id)).map((line) => line.text);
  const blocks = [
    "mintswarm: plane events for this session, from the mintswarm-session plugin. Act on them as the project's process says.",
  ];
  if (again.length > 0) {
    blocks.push([RESUBMIT_NOTE, ...again].join("\n"));
  }
  if (fresh.length > 0) {
    blocks.push(fresh.join("\n"));
  }
  return blocks.join("\n\n");
}
