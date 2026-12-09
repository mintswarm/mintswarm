// The `/msw-events` command: its arguments, the check that a call came from the person, and the
// status it shows. Claude Code does not let the model run a mod's command (its Skill tool refuses
// one), and a call whose origin names another source, such as another plugin, is refused too.
import type { Setting } from "./entry";
import type { Report } from "./supervisor";

/** The command's name, without the slash. */
export const COMMAND = "msw-events";

/** What the command menu shows. */
export const DESCRIPTION =
  'Plane events in this session: "toasts on|off" or "prompts on|off"; with no argument, the status.';

/** How to call the command, for a wrong argument. */
export const USAGE = `Usage: /${COMMAND} [toasts|prompts on|off]`;

/** What a call asks for. */
export type Request =
  | { readonly kind: "status" }
  | { readonly kind: "set"; readonly setting: Setting; readonly on: boolean }
  | { readonly kind: "usage" };

/** Parses the command's argument text. */
export function parse(args: string): Request {
  const words = args
    .trim()
    .toLowerCase()
    .split(/\s+/)
    .filter((word) => word !== "");
  if (words.length === 0) {
    return { kind: "status" };
  }
  const [setting, state] = words;
  if (
    words.length === 2 &&
    (setting === "toasts" || setting === "prompts") &&
    (state === "on" || state === "off")
  ) {
    return { kind: "set", setting, on: state === "on" };
  }
  return { kind: "usage" };
}

/**
 * The origin kinds of a call that did not come from the person's input: another plugin, a peer
 * or coordinating session, a channel, a notice, or an automatic continuation.
 */
const NOT_THE_PERSON: ReadonlySet<string> = new Set([
  "plugin",
  "peer",
  "coordinator",
  "channel",
  "task-notification",
  "auto-continuation",
  "observer",
  "observer-activity",
  "slack-ping",
  "unclassified",
  "model",
  "agent",
  "tool",
  "hook",
  "auto",
]);

/** Whether a call with this `origin` came from the person's input; a call with none is the person's. */
export function fromPerson(origin: unknown): boolean {
  if (typeof origin !== "object" || origin === null) {
    return true;
  }
  const kind = (origin as { kind?: unknown }).kind;
  return typeof kind !== "string" || !NOT_THE_PERSON.has(kind);
}

/** The answer to a call that did not come from the person. */
export function refusal(origin: unknown): string {
  const kind = (origin as { kind?: unknown } | null)?.kind;
  return `/${COMMAND} changes this session's settings only when the person types it; a call from ${typeof kind === "string" ? kind : "elsewhere"} was refused and changed nothing.`;
}

/** A duration in plain words, for the cursor's age. */
function age(ms: number): string {
  const seconds = Math.max(0, Math.round(ms / 1000));
  if (seconds < 120) {
    return `${String(seconds)} s`;
  }
  const minutes = Math.round(seconds / 60);
  return minutes < 120 ? `${String(minutes)} min` : `${String(Math.round(minutes / 60))} h`;
}

/** The answer to a setting change. */
export function changed(setting: Setting, on: boolean): string {
  return `mintswarm: ${setting} ${on ? "on" : "off"} for this session.`;
}

/** The status `/msw-events` shows: settings, listener, cursor age, pending batch, last error, runner. */
export function statusText(report: Report, runner: string): string {
  const { entry } = report;
  const setting = (value: boolean | undefined): string => (value === true ? "on" : "off");
  const submitting = entry.pending.filter((line) => line.submitting === true).length;
  return [
    `mintswarm events for this session`,
    `- toasts: ${setting(entry.toasts)}; prompts: ${setting(entry.prompts)}`,
    `- listener: ${report.status}`,
    `- cursor: ${report.cursorAgeMs === undefined ? "none (the listener starts at the head)" : `stored ${age(report.cursorAgeMs)} ago`}`,
    `- pending prompt lines: ${String(entry.pending.length)}${submitting > 0 ? ` (${String(submitting)} being submitted)` : ""}`,
    `- last error: ${entry.lastError ?? "none"}`,
    `- runner: ${runner}`,
  ].join("\n");
}
