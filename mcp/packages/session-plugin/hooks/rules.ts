// The session module's rule table: what a plane event becomes in the session, a prompt, a toast
// or nothing, read only from the event's fields and the project facts. The rules are ordered and
// the first that matches decides. A rule that needs a value never matches an event without it.
import type { Delivery, Outcome, ProjectFacts, WatchEventJson } from "./api";

/** The rules' names, in their order. */
export const RULE_NAMES = [
  "directive-pending",
  "merge-refused",
  "item-changed",
  "pull-changed",
  "job-changed",
  "maintainer-comment",
  "ci-finished",
  "work-branch-push",
  "issue-state",
  "dependency-change",
  "other-comment",
  "unmatched",
] as const;

/** The name of a rule. */
export type RuleName = (typeof RULE_NAMES)[number];

/** A rule's decision on one event. */
export interface Decision {
  readonly rule: RuleName;
  readonly outcome: Outcome;
  /** For `work-branch-push`: the configured work branch the push moved. */
  readonly workBranch?: string;
}

/** The comment and review events, each with the action that makes it a new comment. */
const COMMENTS: ReadonlyMap<string, string> = new Map([
  ["issue_comment", "created"],
  ["pull_request_review", "submitted"],
  ["pull_request_review_comment", "created"],
]);

/** A job's branch, `mintswarm/<job id>`. */
const JOB_BRANCH = /^mintswarm\/[A-Za-z0-9][A-Za-z0-9._-]*$/;

/** The attribute `key`, when the event has it and it is not empty. */
function attribute(event: WatchEventJson, key: string): string | undefined {
  const value = event.attributes?.[key];
  return value === undefined || value === "" ? undefined : value;
}

/** The form-checked branch name the plane put in `detail[key]`, when present. */
function detail(event: WatchEventJson, key: "head_branch" | "ref"): string | undefined {
  const value = event.githubWebhook?.detail?.[key]?.text;
  return value === undefined || value === "" ? undefined : value;
}

/** The actor's class, when the event names one. */
function actorClass(event: WatchEventJson): string | undefined {
  const value = event.actor?.class;
  return value === undefined || value === "ACTOR_CLASS_UNSPECIFIED" ? undefined : value;
}

/** Whether the event is a new comment or review: its event and action are both set and match. */
function isComment(event: WatchEventJson): boolean {
  const name = attribute(event, "event");
  const action = attribute(event, "action");
  return name !== undefined && action !== undefined && COMMENTS.get(name) === action;
}

/** Whether a known actor class is set, and it is not the plane's own login. */
function notSelf(event: WatchEventJson): boolean {
  const known = actorClass(event);
  return known !== undefined && known !== "ACTOR_CLASS_SELF";
}

/** The work branch the project facts give the event's repository, when they name it. */
function workBranchOf(event: WatchEventJson, facts: ProjectFacts): string | undefined {
  const repository = event.subject?.repository;
  if (repository === undefined || repository === "") {
    return undefined;
  }
  const found = facts.repositories.find((candidate) => candidate.ownerName === repository);
  return found === undefined || found.workBranch === "" ? undefined : found.workBranch;
}

/** The kind of the plane event the keeper's posted merge refusal gives. */
export const MERGE_REFUSED_KIND = "plane.merge_refused";

/** The kind of the plane event an offered directive gives. */
export const DIRECTIVE_PENDING_KIND = "plane.directive_pending";

/** The kind of the plane event a changed item row gives. */
export const ITEM_CHANGED_KIND = "plane.item_changed";

/** The kind of the plane event a changed pull request row gives. */
export const PULL_CHANGED_KIND = "plane.pull_changed";

/** The kind of the plane event a job-log row that names a plane job gives. */
export const JOB_CHANGED_KIND = "plane.job_changed";

/** The plane's change events, each kind with the rule it matches when its subject names an item. */
export const CHANGE_RULES: ReadonlyMap<string, RuleName> = new Map([
  [ITEM_CHANGED_KIND, "item-changed"],
  [PULL_CHANGED_KIND, "pull-changed"],
  [JOB_CHANGED_KIND, "job-changed"],
]);

/** Whether the event's subject names an issue or pull request: a repository and a number above 0. */
function namesItem(event: WatchEventJson): boolean {
  const repository = event.subject?.repository ?? "";
  return repository !== "" && Number.parseInt(event.subject?.number ?? "0", 10) > 0;
}

/**
 * Decides what `event` becomes, by the first rule that matches. Only `github.webhook` events and
 * the plane's `plane.directive_pending`, `plane.merge_refused`, `plane.item_changed`,
 * `plane.pull_changed` and `plane.job_changed` events match a rule; every other kind is
 * `unmatched`, as is a `plane.job_changed` event whose subject names neither an issue nor a pull
 * request.
 */
export function decide(event: WatchEventJson, facts: ProjectFacts): Decision {
  if (event.kind === DIRECTIVE_PENDING_KIND) {
    return actorClass(event) === "ACTOR_CLASS_PLANE"
      ? { rule: "directive-pending", outcome: "prompt" }
      : { rule: "unmatched", outcome: "nothing" };
  }
  if (event.kind === MERGE_REFUSED_KIND) {
    return actorClass(event) === "ACTOR_CLASS_PLANE" && attribute(event, "head_sha") !== undefined
      ? { rule: "merge-refused", outcome: "prompt" }
      : { rule: "unmatched", outcome: "nothing" };
  }
  const changeRule = CHANGE_RULES.get(event.kind ?? "");
  if (changeRule !== undefined) {
    return actorClass(event) === "ACTOR_CLASS_PLANE" && namesItem(event)
      ? { rule: changeRule, outcome: "toast" }
      : { rule: "unmatched", outcome: "nothing" };
  }
  if (event.kind !== "github.webhook") {
    return { rule: "unmatched", outcome: "nothing" };
  }
  const name = attribute(event, "event");
  const action = attribute(event, "action");

  if (isComment(event) && actorClass(event) === "ACTOR_CLASS_MAINTAINER") {
    return { rule: "maintainer-comment", outcome: "prompt" };
  }
  if (name === "check_suite" && action === "completed") {
    const branch = detail(event, "head_branch");
    const conclusion = attribute(event, "conclusion");
    if (branch !== undefined && JOB_BRANCH.test(branch) && conclusion !== undefined) {
      // A newer commit cancels the run of the one it replaced, which asks nothing of the session.
      return { rule: "ci-finished", outcome: conclusion === "cancelled" ? "toast" : "prompt" };
    }
  }
  if (name === "push" && attribute(event, "head_sha") !== undefined) {
    const workBranch = workBranchOf(event, facts);
    if (workBranch !== undefined && detail(event, "ref") === workBranch) {
      return { rule: "work-branch-push", outcome: "prompt", workBranch };
    }
  }
  if (name === "issues" && (action === "closed" || action === "reopened")) {
    return { rule: "issue-state", outcome: "prompt" };
  }
  if (
    name === "issue_dependencies" &&
    (action === "blocked_by_added" || action === "blocked_by_removed") &&
    notSelf(event)
  ) {
    return { rule: "dependency-change", outcome: "prompt" };
  }
  const known = actorClass(event);
  if (isComment(event) && (known === "ACTOR_CLASS_PERSON" || known === "ACTOR_CLASS_APP")) {
    return { rule: "other-comment", outcome: "toast" };
  }
  return { rule: "unmatched", outcome: "nothing" };
}

/** The session's three settings, as the opt-in table reads them. */
export interface Settings {
  readonly toasts: boolean;
  readonly prompts: boolean;
  readonly directives: boolean;
}

/** The rules that give toasts, not prompts, in a session that takes directives. */
const PIPELINE_RULES: ReadonlySet<RuleName> = new Set([
  "ci-finished",
  "work-branch-push",
  "issue-state",
  "dependency-change",
]);

/** How an outcome is delivered under the toasts and prompts settings alone. */
function byOutcome(outcome: Outcome, toasts: boolean, prompts: boolean): Delivery {
  switch (outcome) {
    case "prompt":
      return { toast: toasts, prompt: prompts };
    case "toast":
      return { toast: toasts, prompt: false };
    case "nothing":
      return { toast: false, prompt: false };
    default: {
      const unreachable: never = outcome;
      throw new Error(`Unhandled outcome: ${String(unreachable)}`);
    }
  }
}

/**
 * The opt-in table: how a decision is delivered under the session's settings. A prompt outcome
 * is a prompt when prompts are on, and a toast too when toasts are on; with toasts on alone it is
 * a toast. A toast outcome is a toast when toasts are on. Nothing is ever delivered with all
 * three off. `directive-pending` is delivered only with directives on, as a prompt, and a toast
 * too when toasts are on. With directives on, the pipeline rules (`ci-finished`,
 * `work-branch-push`, `issue-state` and `dependency-change`) give toasts, not prompts.
 */
export function deliver(decision: Decision, settings: Settings): Delivery {
  const { toasts, prompts, directives } = settings;
  if (decision.rule === "directive-pending") {
    return directives ? { toast: toasts, prompt: true } : { toast: false, prompt: false };
  }
  if (directives && PIPELINE_RULES.has(decision.rule)) {
    return byOutcome(decision.outcome === "prompt" ? "toast" : decision.outcome, toasts, prompts);
  }
  return byOutcome(decision.outcome, toasts, prompts);
}
