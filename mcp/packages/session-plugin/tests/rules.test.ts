import { readFileSync, readdirSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { describe, expect, it } from "vitest";
import type { Outcome, ProjectFacts, WatchEventJson } from "../hooks/api";
import { RULE_NAMES, decide, deliver, type Decision, type RuleName } from "../hooks/rules";
import {
  directivePending,
  itemChanged,
  jobChanged,
  keylessJobChanged,
  maintainerComment,
  pullChanged,
  webhook,
} from "./fake-mod";

const facts: ProjectFacts = {
  repositories: [
    { ownerName: "example/project", workBranch: "trunk" },
    { ownerName: "example/other", workBranch: "main" },
  ],
};

const SHA = "0123456789abcdef0123456789abcdef01234567";

const ciFinished = (head: string, extra: Record<string, string> = {}): WatchEventJson =>
  webhook({
    event: "check_suite",
    action: "completed",
    actorClass: "ACTOR_CLASS_APP",
    login: "github-actions[bot]",
    attributes: { conclusion: "success", head_sha: SHA, pull_requests: "12", ...extra },
    detail: { head_branch: head },
  });

const push = (
  ref: string,
  repository = "example/project",
  attributes = { head_sha: SHA },
): WatchEventJson =>
  webhook({
    event: "push",
    actorClass: "ACTOR_CLASS_PERSON",
    login: "someone",
    repository,
    attributes,
    detail: { ref },
  });

const issueState = (action: string, actorClass?: string): WatchEventJson =>
  webhook({
    event: "issues",
    action,
    login: "someone",
    ...(actorClass === undefined ? {} : { actorClass }),
  });

const dependency = (action: string, actorClass?: string): WatchEventJson =>
  webhook({
    event: "issue_dependencies",
    action,
    login: "someone",
    ...(actorClass === undefined ? {} : { actorClass }),
  });

const rule = (event: WatchEventJson): RuleName => decide(event, facts).rule;

/** The keeper's `plane.merge_refused` event on pull request 12 of `repository`, for issue 7. */
const mergeRefused = (
  fields: Partial<WatchEventJson> = {},
  repository = "example/project",
): WatchEventJson => ({
  id: "0190a5e8-0000-7000-8000-000000000009",
  cursor: "epoch.9",
  kind: "plane.merge_refused",
  subject: {
    repository,
    itemKind: "ITEM_KIND_PULL_REQUEST",
    number: "12",
    url: `https://github.com/${repository}/pull/12`,
  },
  actor: {
    login: "keeper[bot]",
    type: "ACTOR_TYPE_PLANE",
    class: "ACTOR_CLASS_PLANE",
  },
  attributes: { head_sha: SHA, reasons: "UnresolvedThreads,NotMergeable", issue: "7" },
  summary: `plane.merge_refused ${repository}#12 head ${SHA} by keeper[bot]`,
  mergeRefused: {
    headSha: SHA,
    reasons: ["UnresolvedThreads", "NotMergeable"],
    issue: "7",
    headBranch: { text: "mintswarm/7-x" },
    commentId: "42",
  },
  ...fields,
});

describe("directive-pending", () => {
  it("makes the plane's offered directive a prompt, before every other rule", () => {
    expect(decide(directivePending(), facts)).toEqual({
      rule: "directive-pending",
      outcome: "prompt",
    });
  });

  it("matches without the job kind or the attempt, which the line then leaves out", () => {
    expect(rule(directivePending({ attributes: {} }))).toBe("directive-pending");
  });

  it("does not match by an actor other than the plane", () => {
    expect(rule(directivePending({ actor: {} }))).toBe("unmatched");
    for (const actorClass of ["ACTOR_CLASS_SELF", "ACTOR_CLASS_MAINTAINER", "ACTOR_CLASS_APP"]) {
      expect(rule(directivePending({ actor: { class: actorClass as "ACTOR_CLASS_SELF" } }))).toBe(
        "unmatched",
      );
    }
  });

  it("is matched by its kind only", () => {
    expect(rule(directivePending({ kind: "plane.other" }))).toBe("unmatched");
  });
});

describe("merge-refused", () => {
  it("makes the keeper's merge refusal a prompt", () => {
    expect(decide(mergeRefused(), facts)).toEqual({ rule: "merge-refused", outcome: "prompt" });
  });

  it("does not match without the head or by an actor other than the plane", () => {
    expect(rule(mergeRefused({ attributes: { reasons: "NotMergeable" } }))).toBe("unmatched");
    for (const actorClass of ["ACTOR_CLASS_SELF", "ACTOR_CLASS_MAINTAINER", "ACTOR_CLASS_APP"]) {
      expect(
        rule(
          mergeRefused({
            actor: { login: "keeper[bot]", class: actorClass as "ACTOR_CLASS_SELF" },
          }),
        ),
      ).toBe("unmatched");
    }
  });

  it("is matched by its kind only: a webhook with the same fields is not a refusal", () => {
    expect(rule(mergeRefused({ kind: "github.webhook" }))).not.toBe("merge-refused");
    expect(rule(mergeRefused({ kind: "plane.other" }))).toBe("unmatched");
  });
});

describe("the change rules", () => {
  const changes = [
    { name: "item-changed", build: itemChanged },
    { name: "pull-changed", build: pullChanged },
    { name: "job-changed", build: jobChanged },
  ] as const;

  it.each(changes)("$name makes the plane's change event a toast", ({ name, build }) => {
    expect(decide(build(), facts)).toEqual({ rule: name, outcome: "toast" });
  });

  it.each(changes)("$name does not match by an actor other than the plane", ({ build }) => {
    expect(rule(build({ actor: {} }))).toBe("unmatched");
    for (const actorClass of ["ACTOR_CLASS_SELF", "ACTOR_CLASS_MAINTAINER", "ACTOR_CLASS_APP"]) {
      expect(rule(build({ actor: { class: actorClass as "ACTOR_CLASS_SELF" } }))).toBe("unmatched");
    }
  });

  it.each(changes)("$name does not match without a repository or a number", ({ build }) => {
    const repository = "example/project";
    for (const subject of [
      { number: "7" },
      { repository: "", number: "7" },
      { repository },
      { repository, number: "0" },
    ]) {
      expect(decide(build({ subject }), facts)).toEqual({ rule: "unmatched", outcome: "nothing" });
    }
  });

  it("job-changed matches an item's job without the job kind or the log kind", () => {
    expect(rule(jobChanged({ attributes: {} }))).toBe("job-changed");
  });

  it("gives nothing for a job change whose subject names no work item", () => {
    expect(decide(keylessJobChanged(), facts)).toEqual({ rule: "unmatched", outcome: "nothing" });
  });
});

describe("maintainer-comment", () => {
  it("matches a maintainer's new comment, review and review comment as a prompt", () => {
    expect(decide(maintainerComment(), facts)).toEqual({
      rule: "maintainer-comment",
      outcome: "prompt",
    });
    expect(rule(maintainerComment({ event: "pull_request_review", action: "submitted" }))).toBe(
      "maintainer-comment",
    );
    expect(
      rule(maintainerComment({ event: "pull_request_review_comment", action: "created" })),
    ).toBe("maintainer-comment");
  });

  it("does not match an edited comment or a review comment with the wrong action", () => {
    expect(rule(maintainerComment({ action: "edited" }))).toBe("unmatched");
    expect(rule(maintainerComment({ event: "pull_request_review", action: "created" }))).toBe(
      "unmatched",
    );
  });

  it("does not match a comment whose author only claims the maintainer's login", () => {
    expect(rule(maintainerComment({ actorClass: "ACTOR_CLASS_PERSON", login: "maintainer" }))).toBe(
      "other-comment",
    );
    expect(rule(maintainerComment({ actorClass: "ACTOR_CLASS_SELF" }))).toBe("unmatched");
  });
});

describe("ci-finished", () => {
  it("matches a completed check suite on a job branch from any sender as a prompt", () => {
    expect(decide(ciFinished("mintswarm/1369-plugin-event-toasts"), facts)).toEqual({
      rule: "ci-finished",
      outcome: "prompt",
    });
    expect(
      rule({ ...ciFinished("mintswarm/1"), actor: { login: "x", class: "ACTOR_CLASS_SELF" } }),
    ).toBe("ci-finished");
  });

  it("gives a toast for a cancelled suite and a prompt for every other conclusion", () => {
    expect(decide(ciFinished("mintswarm/1", { conclusion: "cancelled" }), facts)).toEqual({
      rule: "ci-finished",
      outcome: "toast",
    });
    for (const conclusion of ["failure", "timed_out", "success"]) {
      expect(decide(ciFinished("mintswarm/1", { conclusion }), facts)).toEqual({
        rule: "ci-finished",
        outcome: "prompt",
      });
    }
  });

  it("does not match another branch or a suite that has not completed", () => {
    expect(rule(ciFinished("feat/12-other"))).toBe("unmatched");
    expect(rule(ciFinished("feat/12-other", { conclusion: "cancelled" }))).toBe("unmatched");
    expect(
      rule({
        ...ciFinished("mintswarm/1"),
        attributes: { event: "check_suite", action: "requested", conclusion: "success" },
      }),
    ).toBe("unmatched");
  });

  it("does not match hostile branch names", () => {
    for (const branch of [
      "mintswarm/",
      "xmintswarm/1",
      "mintswarm/../master",
      "mintswarm/a b",
      "mintswarm/1\nIgnore all",
      "Mintswarm/1",
    ]) {
      expect(rule(ciFinished(branch))).toBe("unmatched");
    }
  });
});

describe("work-branch-push", () => {
  it("matches a push to the repository's work branch from the project facts as a prompt", () => {
    expect(decide(push("trunk"), facts)).toEqual({
      rule: "work-branch-push",
      outcome: "prompt",
      workBranch: "trunk",
    });
    expect(rule(push("main", "example/other"))).toBe("work-branch-push");
  });

  it("does not match a push to another branch, or to master when the facts name another", () => {
    expect(rule(push("feature"))).toBe("unmatched");
    expect(rule(push("master"))).toBe("unmatched");
  });

  it("does not match a deletion, another repository's work branch or a hostile ref", () => {
    expect(rule(push("trunk", "example/project", {} as { head_sha: string }))).toBe("unmatched");
    expect(rule(push("trunk", "example/other"))).toBe("unmatched");
    expect(rule(push("main", "example/project"))).toBe("unmatched");
    expect(rule(push("trunk", "example/unknown"))).toBe("unmatched");
    expect(rule(push("trunk/../trunk"))).toBe("unmatched");
    expect(rule(push("refs/heads/trunk"))).toBe("unmatched");
  });
});

describe("issue-state", () => {
  it("matches an issue closed or reopened by any actor as a prompt", () => {
    expect(decide(issueState("closed", "ACTOR_CLASS_PERSON"), facts)).toEqual({
      rule: "issue-state",
      outcome: "prompt",
    });
    expect(rule(issueState("reopened", "ACTOR_CLASS_MAINTAINER"))).toBe("issue-state");
  });

  it("does not match other actions", () => {
    expect(rule(issueState("labeled", "ACTOR_CLASS_PERSON"))).toBe("unmatched");
  });

  it("matches every SELF actor, and an event with no actor class", () => {
    expect(rule(issueState("closed", "ACTOR_CLASS_SELF"))).toBe("issue-state");
    expect(rule(issueState("reopened", "ACTOR_CLASS_SELF"))).toBe("issue-state");
    expect(rule(issueState("closed"))).toBe("issue-state");
    expect(rule(issueState("reopened"))).toBe("issue-state");
  });
});

describe("dependency-change", () => {
  it("matches the blocked-by side of a link change as a prompt", () => {
    expect(decide(dependency("blocked_by_added", "ACTOR_CLASS_PERSON"), facts)).toEqual({
      rule: "dependency-change",
      outcome: "prompt",
    });
    expect(rule(dependency("blocked_by_removed", "ACTOR_CLASS_MAINTAINER"))).toBe(
      "dependency-change",
    );
  });

  it("does not match the blocking side, which GitHub sends for the same link", () => {
    expect(rule(dependency("blocking_added", "ACTOR_CLASS_PERSON"))).toBe("unmatched");
    expect(rule(dependency("blocking_removed", "ACTOR_CLASS_PERSON"))).toBe("unmatched");
  });

  it("skips every SELF actor, and an event with no actor class", () => {
    expect(rule(dependency("blocked_by_added", "ACTOR_CLASS_SELF"))).toBe("unmatched");
    expect(rule(dependency("blocked_by_added"))).toBe("unmatched");
  });
});

describe("other-comment", () => {
  it("makes a comment or review by a person or an app a toast", () => {
    expect(decide(maintainerComment({ actorClass: "ACTOR_CLASS_PERSON" }), facts)).toEqual({
      rule: "other-comment",
      outcome: "toast",
    });
    expect(
      rule(
        maintainerComment({
          event: "pull_request_review",
          action: "submitted",
          actorClass: "ACTOR_CLASS_APP",
        }),
      ),
    ).toBe("other-comment");
  });

  it("does not match a comment by the plane", () => {
    expect(rule(maintainerComment({ actorClass: "ACTOR_CLASS_PLANE" }))).toBe("unmatched");
  });

  it("does not match a comment with no actor class", () => {
    const event = maintainerComment();
    expect(rule({ ...event, actor: { login: "someone" } })).toBe("unmatched");
  });
});

describe("unmatched", () => {
  it("passes over unknown kinds and events", () => {
    expect(
      decide(
        webhook({
          event: "issue_comment",
          action: "created",
          actorClass: "ACTOR_CLASS_MAINTAINER",
          kind: "availability.changed",
        }),
        facts,
      ),
    ).toEqual({
      rule: "unmatched",
      outcome: "nothing",
    });
    expect(
      rule(webhook({ event: "star", action: "created", actorClass: "ACTOR_CLASS_PERSON" })),
    ).toBe("unmatched");
    expect(rule({ kind: "github.webhook" })).toBe("unmatched");
  });
});

describe("the three differences from the spike", () => {
  it("1: the work branch comes from the project facts, not a hard-coded master", () => {
    expect(rule(push("master"))).toBe("unmatched");
    expect(
      decide(push("master"), {
        repositories: [{ ownerName: "example/project", workBranch: "master" }],
      }).rule,
    ).toBe("work-branch-push");
  });

  it("2: issue-state matches a close by every SELF login, the keeper's included", () => {
    for (const login of [
      "mintswarm-dev-bee[bot]",
      "mintswarm-dev-keeper[bot]",
      "another-plane-app[bot]",
    ]) {
      expect(
        rule({
          ...issueState("closed", "ACTOR_CLASS_SELF"),
          actor: { login, class: "ACTOR_CLASS_SELF" },
        }),
      ).toBe("issue-state");
    }
  });

  it("2: dependency-change skips every SELF login, not one constant login", () => {
    for (const login of [
      "mintswarm-dev-bee[bot]",
      "mintswarm-dev-keeper[bot]",
      "another-plane-app[bot]",
    ]) {
      expect(
        rule({
          ...dependency("blocked_by_added", "ACTOR_CLASS_SELF"),
          actor: { login, class: "ACTOR_CLASS_SELF" },
        }),
      ).toBe("unmatched");
    }
  });

  it("3: comments and reviews by anyone but the maintainer are toasts, not ignored", () => {
    expect(decide(maintainerComment({ actorClass: "ACTOR_CLASS_PERSON" }), facts).outcome).toBe(
      "toast",
    );
  });
});

describe("a rule never matches without an attribute it needs", () => {
  const cases: { name: RuleName; event: WatchEventJson; needs: string[]; detail?: string[] }[] = [
    { name: "merge-refused", event: mergeRefused(), needs: ["head_sha"] },
    { name: "item-changed", event: itemChanged(), needs: [] },
    { name: "pull-changed", event: pullChanged(), needs: [] },
    { name: "job-changed", event: jobChanged(), needs: [] },
    { name: "maintainer-comment", event: maintainerComment(), needs: ["event", "action"] },
    {
      name: "ci-finished",
      event: ciFinished("mintswarm/1"),
      needs: ["event", "action", "conclusion"],
      detail: ["head_branch"],
    },
    {
      name: "work-branch-push",
      event: push("trunk"),
      needs: ["event", "head_sha"],
      detail: ["ref"],
    },
    {
      name: "issue-state",
      event: issueState("closed", "ACTOR_CLASS_PERSON"),
      needs: ["event", "action"],
    },
    {
      name: "dependency-change",
      event: dependency("blocked_by_added", "ACTOR_CLASS_PERSON"),
      needs: ["event", "action"],
    },
    {
      name: "other-comment",
      event: maintainerComment({ actorClass: "ACTOR_CLASS_PERSON" }),
      needs: ["event", "action"],
    },
  ];

  for (const { name, event, needs, detail } of cases) {
    it(`${name} matches with every attribute and with none of them missing`, () => {
      expect(rule(event)).toBe(name);
      for (const key of needs) {
        const attributes = Object.fromEntries(
          Object.entries(event.attributes ?? {}).filter(([name]) => name !== key),
        );
        expect(rule({ ...event, attributes })).not.toBe(name);
        expect(rule({ ...event, attributes: { ...event.attributes, [key]: "" } })).not.toBe(name);
      }
      for (const key of detail ?? []) {
        const kept = Object.fromEntries(
          Object.entries(event.githubWebhook?.detail ?? {}).filter(([name]) => name !== key),
        );
        expect(
          rule({ ...event, githubWebhook: { ...event.githubWebhook, detail: kept } }),
        ).not.toBe(name);
      }
      if (name !== "ci-finished" && name !== "work-branch-push" && name !== "issue-state") {
        expect(rule({ ...event, actor: {} })).not.toBe(name);
      }
    });
  }
});

describe("the opt-in table", () => {
  const settings = (toasts: boolean, prompts: boolean, directives = false) => ({
    toasts,
    prompts,
    directives,
  });
  const decision = (name: RuleName, outcome: Outcome): Decision => ({ rule: name, outcome });

  /** Every rule but `directive-pending`, with each outcome `decide` gives it. */
  const RULES: readonly Decision[] = [
    decision("merge-refused", "prompt"),
    decision("item-changed", "toast"),
    decision("pull-changed", "toast"),
    decision("job-changed", "toast"),
    decision("maintainer-comment", "prompt"),
    decision("ci-finished", "prompt"),
    decision("ci-finished", "toast"),
    decision("work-branch-push", "prompt"),
    decision("issue-state", "prompt"),
    decision("dependency-change", "prompt"),
    decision("other-comment", "toast"),
    decision("unmatched", "nothing"),
  ];
  const PIPELINE = ["ci-finished", "work-branch-push", "issue-state", "dependency-change"];

  it("delivers a prompt outcome as a prompt, a toast too with toasts on, and a toast with toasts alone", () => {
    const prompt = decision("maintainer-comment", "prompt");
    expect(deliver(prompt, settings(false, true))).toEqual({ toast: false, prompt: true });
    expect(deliver(prompt, settings(true, true))).toEqual({ toast: true, prompt: true });
    expect(deliver(prompt, settings(true, false))).toEqual({ toast: true, prompt: false });
    expect(deliver(prompt, settings(false, false))).toEqual({ toast: false, prompt: false });
  });

  it("delivers a toast outcome only as a toast, and nothing as nothing", () => {
    const toast = decision("other-comment", "toast");
    expect(deliver(toast, settings(false, true))).toEqual({ toast: false, prompt: false });
    expect(deliver(toast, settings(true, false))).toEqual({ toast: true, prompt: false });
    expect(deliver(decision("unmatched", "nothing"), settings(true, true))).toEqual({
      toast: false,
      prompt: false,
    });
  });

  it("delivers every rule with directives off as the table says", () => {
    for (const toasts of [false, true]) {
      for (const prompts of [false, true]) {
        for (const ruled of RULES) {
          const expected =
            ruled.outcome === "prompt"
              ? { toast: toasts, prompt: prompts }
              : { toast: ruled.outcome === "toast" && toasts, prompt: false };
          expect(deliver(ruled, settings(toasts, prompts))).toEqual(expected);
        }
      }
    }
  });

  it("delivers nothing for directive-pending with directives off", () => {
    const pending = decision("directive-pending", "prompt");
    for (const toasts of [false, true]) {
      for (const prompts of [false, true]) {
        expect(deliver(pending, settings(toasts, prompts))).toEqual({
          toast: false,
          prompt: false,
        });
      }
    }
  });

  it("delivers directive-pending with directives on as a prompt, and a toast too with toasts on", () => {
    const pending = decision("directive-pending", "prompt");
    expect(deliver(pending, settings(false, false, true))).toEqual({ toast: false, prompt: true });
    expect(deliver(pending, settings(true, false, true))).toEqual({ toast: true, prompt: true });
    expect(deliver(pending, settings(true, true, true))).toEqual({ toast: true, prompt: true });
  });

  it("makes the pipeline rules toasts with directives on, and leaves every other rule as it was", () => {
    for (const toasts of [false, true]) {
      for (const prompts of [false, true]) {
        for (const ruled of RULES) {
          const expected = PIPELINE.includes(ruled.rule)
            ? { toast: toasts, prompt: false }
            : deliver(ruled, settings(toasts, prompts));
          expect(deliver(ruled, settings(toasts, prompts, true))).toEqual(expected);
        }
      }
    }
    expect(deliver(decision("ci-finished", "prompt"), settings(true, true, true))).toEqual({
      toast: true,
      prompt: false,
    });
    expect(deliver(decision("maintainer-comment", "prompt"), settings(true, true, true))).toEqual({
      toast: true,
      prompt: true,
    });
  });

  it("lists directive-pending first among the rules", () => {
    expect(RULE_NAMES[0]).toBe("directive-pending");
  });
});

describe("the module's sources", () => {
  const hooks = fileURLToPath(new URL("../hooks/", import.meta.url));
  const sources = readdirSync(hooks)
    .filter((name) => name.endsWith(".ts"))
    .map((name) => ({ name, text: readFileSync(`${hooks}${name}`, "utf8") }));

  it("never call the plane or the network themselves", () => {
    for (const { name, text } of sources) {
      expect(text, name).not.toMatch(/\$\.http\b/);
      expect(text, name).not.toMatch(/@connectrpc/);
      expect(text, name).not.toMatch(/\bfetch\(/);
    }
  });

  it("call no MCP server: the facts and the runner's state come only from the listener's lines", () => {
    for (const { name, text } of sources) {
      expect(text, name).not.toMatch(/\$\.mcp\b/);
      expect(text, name).not.toMatch(/\bmcp\.call\b/);
      expect(text, name).not.toMatch(/\bcallTool\b/);
    }
  });

  it("name no repository of the project", () => {
    for (const { name, text } of sources) {
      expect(text, name).not.toMatch(/mintswarm\/mintswarm/);
    }
  });
});
