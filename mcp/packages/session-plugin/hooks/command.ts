// The `/msw-events` command: its arguments, the check that a call came from the person, and the
// status it shows; and the `/msw-reload` command, which reloads the plugins. Claude Code does not let the model run a mod's command (its Skill tool refuses
// one), and a call whose origin names another source, such as another plugin, is refused too.
import type { StatusResponseJson } from "./api";
import type { Setting } from "./entry";
import type { Report, RunnerState } from "./supervisor";

/** The command's name, without the slash. */
export const COMMAND = "msw-events";

/** What the command menu shows. */
export const DESCRIPTION =
  'Plane events in this session: "toasts on|off", "prompts on|off" or "directives on|off"; with no argument, the status.';

/** How to call the command, for a wrong argument. */
export const USAGE = `Usage: /${COMMAND} [toasts|prompts|directives on|off]`;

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
    (setting === "toasts" || setting === "prompts" || setting === "directives") &&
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

/** The reload command's name, without the slash. */
export const RELOAD = "msw-reload";

/** What the command menu shows for the reload command. */
export const RELOAD_DESCRIPTION =
  "Reload the plugins, so the session MCP and the listener come back on their newest builds; the shared runner daemon keeps running unless its binary was rebuilt.";

/** The built-in command the reload command runs. */
export const RELOAD_PLUGINS = "reload-plugins";

/** What the reload command answers at once. */
export const RELOADING = "mintswarm: reloading the plugins";

/** The answer to a reload call that did not come from the person. */
export function reloadRefusal(origin: unknown): string {
  const kind = (origin as { kind?: unknown } | null)?.kind;
  return `/${RELOAD} reloads the plugins only when the person types it; a call from ${typeof kind === "string" ? kind : "elsewhere"} was refused and reloaded nothing.`;
}

/** The report of a refused run of the built-in reload. */
export function reloadFailed(message: string): string {
  return `mintswarm: /${RELOAD_PLUGINS} was refused: ${message}; type /${RELOAD_PLUGINS} to reload by hand`;
}

/**
 * Schedules one run of the built-in reload after the command's hook has returned, since a run
 * inside the hook the person waits on is refused, and answers at once. A rejected run hands its
 * message to `failed`; a run that succeeds unloads the module, so nothing more is said.
 */
export function reload(
  run: (request: { command: string }) => Promise<unknown>,
  after: (ms: number, callback: () => void) => unknown,
  failed: (message: string) => void,
): string {
  after(0, () => {
    let ran: Promise<unknown>;
    try {
      ran = run({ command: RELOAD_PLUGINS });
    } catch (error) {
      ran = Promise.reject(error instanceof Error ? error : new Error(String(error)));
    }
    ran.catch((error: unknown) => {
      failed(error instanceof Error ? error.message : String(error));
    });
  });
  return RELOADING;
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

/** The plane connection's state in plain words. */
function planeText(state: string | undefined): string {
  switch (state) {
    case "PLANE_CONNECTION_STATE_CONNECTED":
      return "connected to the plane";
    case "PLANE_CONNECTION_STATE_DISCONNECTED":
      return "not connected to the plane";
    default:
      return "its plane connection unknown";
  }
}

/** The runner's state from the listener's last `runner` or `waiting` line, with its age. */
export function runnerText(runner: RunnerState | undefined, ageMs: number | undefined): string {
  if (runner === undefined) {
    return "no runner line yet";
  }
  const when = ageMs === undefined ? "" : ` (${age(ageMs)} ago)`;
  const state = (value: StatusResponseJson): string =>
    `version ${value.runnerVersion ?? "unknown"}, ${planeText(value.planeConnection)}`;
  if (runner.kind === "waiting") {
    const last = runner.state === undefined ? "" : `${state(runner.state)}; `;
    return `${last}no project facts: ${runner.message}${when}`;
  }
  return `${state(runner.state)}${when}`;
}

/**
 * The status `/msw-events` shows: settings, listener, cursor age, pending batch, watch set, last
 * error, runner.
 */
export function statusText(report: Report): string {
  const { entry } = report;
  const setting = (value: boolean | undefined): string => (value === true ? "on" : "off");
  const submitting = entry.pending.filter((line) => line.submitting === true).length;
  return [
    `mintswarm events for this session`,
    `- toasts: ${setting(entry.toasts)}; prompts: ${setting(entry.prompts)}; directives: ${setting(entry.directives)}`,
    `- listener: ${report.status}`,
    `- cursor: ${report.cursorAgeMs === undefined ? "none (the listener starts at the head)" : `stored ${age(report.cursorAgeMs)} ago`}`,
    `- pending prompt lines: ${String(entry.pending.length)}${submitting > 0 ? ` (${String(submitting)} being submitted)` : ""}`,
    `- watching: ${report.held.length === 0 ? "no held jobs" : `held jobs ${report.held.map((issue) => `#${String(issue)}`).join(", ")}`}; ${String(report.watching)} by hand`,
    `- last error: ${entry.lastError ?? "none"}`,
    ...(report.suspended === undefined
      ? []
      : [
          `- prompt delivery: suspended until your next prompt or the next session start: ${report.suspended}`,
        ]),
    `- runner: ${runnerText(report.runner, report.runnerAgeMs)}`,
  ].join("\n");
}
