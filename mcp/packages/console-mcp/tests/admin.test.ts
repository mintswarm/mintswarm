import { create, type MessageInitShape } from "@bufbuild/protobuf";
import { timestampFromMs } from "@bufbuild/protobuf/wkt";
import { Code, ConnectError } from "@connectrpc/connect";
import {
  AcceptedBranch,
  AcceptOwnersResponseSchema,
  BeginHostConfirmResponseSchema,
  BranchRuleKind,
  GetAcceptedStateResponseSchema,
  GetLinkResponseSchema,
  GetSessionResponseSchema,
  LinkState,
  ListProvidersResponseSchema,
  OwnershipChanges,
  ProviderKind,
  RuleSource,
  type AcceptedBranchStateSchema,
  type AcceptOwnersRequest,
  type BeginHostConfirmRequest,
  type GetAcceptedStateRequest,
} from "@gen/mintswarm/auth/v1/auth_pb";
import { ActionKind, AvailabilityState } from "@gen/mintswarm/auth/v1/availability_pb";
import { afterAll, beforeAll, beforeEach, describe, expect, it } from "vitest";
import { ConfirmPrompter } from "../src/confirm.js";
import { createClients } from "../src/plane.js";
import { confirmRefused, FakeObserve, type Answer } from "./fake-observe.js";
import { startSession, temporaryRoot, type Session } from "./harness.js";

/** The repository the tests read. */
const REPOSITORY = "mintswarm/mintswarm";

/** The commit of the default branch's pending change, and of the settings branch's. */
const DEFAULT_COMMIT = "1111111111111111111111111111111111111111";
const SETTINGS_COMMIT = "2222222222222222222222222222222222222222";

/** The plane's message of a confirm refusal in these tests. */
const CONFIRM_MESSAGE = "accepting owners needs an open admin window";

/** The window a `GetSession` answer carries. */
interface Window {
  readonly open: boolean;
  readonly purpose?: ActionKind;
  readonly closesAtMs?: number;
}

/** A `GetSession` answer of session `id` with `provider` and `window`, closed unless set. */
function sessionOf(id: string, provider: string, window: Window = { open: false }): Answer {
  return {
    value: create(GetSessionResponseSchema, {
      session: {
        id,
        provider,
        interactive: provider !== "token",
        expiresAt: timestampFromMs(Date.parse("2026-12-16T10:00:00Z")),
        adminWindow: {
          open: window.open,
          purpose: window.purpose ?? ActionKind.UNSPECIFIED,
          ...(window.closesAtMs === undefined
            ? {}
            : { closesAt: timestampFromMs(window.closesAtMs) }),
        },
      },
    }),
  };
}

/** The plane's providers: `github` of kind github, `token` of kind token and `sso` of kind oidc. */
const PROVIDERS: Answer = {
  value: create(ListProvidersResponseSchema, {
    providers: [
      { id: "github", displayName: "GitHub", kind: ProviderKind.GITHUB },
      { id: "token", displayName: "Token", kind: ProviderKind.TOKEN },
      { id: "sso", displayName: "SSO", kind: ProviderKind.OIDC },
    ],
  }),
};

/** A `GetLink` answer of a link in `state`, or of no link when undefined. */
function linkOf(state: LinkState | undefined): Answer {
  return {
    value: create(GetLinkResponseSchema, {
      ...(state === undefined ? {} : { link: { state, login: "octocat", githubUserId: 583231n } }),
    }),
  };
}

/** A host confirmation's code, expiring at `expiresAtMs`. */
function hostCode(code: string, expiresAtMs: number): Answer {
  return {
    value: create(BeginHostConfirmResponseSchema, {
      code,
      expiresAt: timestampFromMs(expiresAtMs),
    }),
  };
}

/** One branch's state, as the tests build it. */
type Branch = MessageInitShape<typeof AcceptedBranchStateSchema>;

/** The default branch with a pending diff, its `accept_owners` in `state`. */
function defaultBranch(state: AvailabilityState): Branch {
  return {
    branch: AcceptedBranch.DEFAULT,
    branchName: "master",
    acceptedCommit: "0000000000000000000000000000000000000000",
    owners: { logins: ["zmij"] },
    pending: {
      commit: DEFAULT_COMMIT,
      change: { case: "diff", value: { text: "+* @octocat\n", originalLength: 12 } },
    },
    rules: [
      { rule: BranchRuleKind.CODE_OWNER_REVIEW, required: true, source: RuleSource.GITHUB },
      {
        rule: BranchRuleKind.DISMISS_STALE_APPROVALS,
        required: false,
        source: RuleSource.GITHUB,
      },
    ],
    acceptOwners: { action: ActionKind.ACCEPT_OWNERS, state },
  };
}

/** The settings branch with pending resulting owners, its `accept_owners` in `state`. */
function settingsBranch(state: AvailabilityState): Branch {
  return {
    branch: AcceptedBranch.SETTINGS,
    branchName: "mintswarm-settings",
    pending: {
      commit: SETTINGS_COMMIT,
      change: { case: "resultingOwners", value: { logins: ["zmij", "mintswarm/admins"] } },
    },
    rules: [
      { rule: BranchRuleKind.CODE_OWNER_REVIEW, required: false, source: RuleSource.OPERATOR },
    ],
    acceptOwners: { action: ActionKind.ACCEPT_OWNERS, state },
  };
}

/** A `GetAcceptedState` answer of `branches`. */
function acceptedState(...branches: Branch[]): Answer {
  return {
    value: create(GetAcceptedStateResponseSchema, {
      policy: { changes: OwnershipChanges.REVIEWED },
      branches,
    }),
  };
}

/** An `AcceptOwners` success. */
const ACCEPTED: Answer = { value: create(AcceptOwnersResponseSchema) };

describe("the administration tools", { timeout: 30_000 }, () => {
  const fake = new FakeObserve();
  const sessions: Session[] = [];

  /** A console MCP on the fake, with its own prompter and shown commits. */
  async function server(): Promise<Session> {
    const started = await startSession({ fake, root: temporaryRoot() });
    sessions.push(started);
    return started;
  }

  /** The JSON answer of `name` with `args`, which must not be an error. */
  async function json(on: Session, name: string, args?: Record<string, unknown>): Promise<unknown> {
    const result = await on.call(name, args);
    expect(result.isError, result.text).toBe(false);
    return JSON.parse(result.text);
  }

  /** The `confirm` objects of an `accepted_state` answer's branches. */
  function confirms(answer: unknown): unknown[] {
    return (answer as { branches: { confirm?: unknown }[] }).branches.map(
      (branch) => branch.confirm,
    );
  }

  beforeAll(async () => {
    await fake.start();
  });

  afterAll(async () => {
    for (const started of sessions) {
      await started.close();
    }
    await fake.close();
  });

  beforeEach(() => {
    fake.reset();
    fake.answers.set("listProviders", PROVIDERS);
  });

  describe("session", () => {
    it("answers a closed window with open false and no closes_at, from one GetSession", async () => {
      const on = await server();
      fake.answers.set("getSession", sessionOf("session-1", "github"));
      expect(await json(on, "session")).toEqual({
        session_id: "session-1",
        provider: "github",
        interactive: true,
        expires_at: "2026-12-16T10:00:00.000Z",
        admin_window: { open: false },
      });
      expect(fake.callsOf("getSession")).toHaveLength(1);
    });

    it("answers an open window with closes_at, and purpose only when one is set", async () => {
      const on = await server();
      const closesAtMs = Date.parse("2026-12-15T10:10:00Z");
      fake.queue(
        "getSession",
        sessionOf("session-1", "github", { open: true, closesAtMs }),
        sessionOf("session-1", "token", {
          open: true,
          purpose: ActionKind.ACCEPT_OWNERS,
          closesAtMs,
        }),
      );
      expect(await json(on, "session")).toMatchObject({
        admin_window: { open: true, closes_at: "2026-12-15T10:10:00.000Z" },
      });
      expect(await json(on, "session")).toMatchObject({
        admin_window: {
          open: true,
          closes_at: "2026-12-15T10:10:00.000Z",
          purpose: "ACTION_KIND_ACCEPT_OWNERS",
        },
      });
      expect(fake.callsOf("getSession")).toHaveLength(2);
    });

    it("refuses an argument and makes no call", async () => {
      const on = await server();
      const before = fake.calls.length;
      const refused = await on.call("session", { id: "x" });
      expect(refused.isError).toBe(true);
      expect(refused.text.startsWith("invalid argument: ")).toBe(true);
      expect(fake.calls.slice(before).filter((call) => call.method !== "renewDirectives")).toEqual(
        [],
      );
    });
  });

  describe("accepted_state", () => {
    it("answers each branch's rules with their source and required written out", async () => {
      const on = await server();
      fake.queue(
        "getAcceptedState",
        acceptedState(
          defaultBranch(AvailabilityState.ACT),
          settingsBranch(AvailabilityState.HIDDEN),
        ),
      );
      const answer = (await json(on, "accepted_state", { repository: REPOSITORY })) as {
        policy: unknown;
        branches: { rules: unknown[]; pending: unknown; confirm?: unknown }[];
      };
      expect(answer.policy).toEqual({ changes: "OWNERSHIP_CHANGES_REVIEWED" });
      expect(answer.branches.map((branch) => branch.rules)).toEqual([
        [
          {
            rule: "BRANCH_RULE_KIND_CODE_OWNER_REVIEW",
            required: true,
            source: "RULE_SOURCE_GITHUB",
          },
          {
            rule: "BRANCH_RULE_KIND_DISMISS_STALE_APPROVALS",
            required: false,
            source: "RULE_SOURCE_GITHUB",
          },
        ],
        [
          {
            rule: "BRANCH_RULE_KIND_CODE_OWNER_REVIEW",
            required: false,
            source: "RULE_SOURCE_OPERATOR",
          },
        ],
      ]);
      expect(answer.branches[0]?.pending).toEqual({
        commit: DEFAULT_COMMIT,
        diff: { text: "+* @octocat\n", original_length: 12 },
      });
      expect(confirms(answer)).toEqual([undefined, undefined]);
      const [read] = fake.callsOf("getAcceptedState");
      expect((read?.request as GetAcceptedStateRequest).repository).toBe(REPOSITORY);
      expect(fake.callsOf("getSession")).toHaveLength(0);
      expect(fake.callsOf("listProviders")).toHaveLength(0);
      expect(fake.callsOf("beginHostConfirm")).toHaveLength(0);
    });

    it("carries the fresh_sign_in prompt on a github session, with no host code", async () => {
      const on = await server();
      fake.answers.set("getSession", sessionOf("session-1", "github"));
      fake.queue(
        "getAcceptedState",
        acceptedState(
          defaultBranch(AvailabilityState.CONFIRM),
          settingsBranch(AvailabilityState.ACT),
        ),
      );
      const answer = await json(on, "accepted_state", { repository: REPOSITORY });
      expect(confirms(answer)).toEqual([
        { kind: "fresh_sign_in", tool: "fresh_sign_in", provider: "github" },
        undefined,
      ]);
      expect(fake.callsOf("getSession")).toHaveLength(1);
      expect(fake.callsOf("listProviders")).toHaveLength(1);
      expect(fake.callsOf("beginHostConfirm")).toHaveLength(0);
    });

    it("carries the fresh_sign_in prompt with the session's provider on an oidc session", async () => {
      const on = await server();
      fake.answers.set("getSession", sessionOf("session-1", "sso"));
      fake.queue("getAcceptedState", acceptedState(defaultBranch(AvailabilityState.CONFIRM)));
      const answer = await json(on, "accepted_state", { repository: REPOSITORY });
      expect(confirms(answer)).toEqual([
        { kind: "fresh_sign_in", tool: "fresh_sign_in", provider: "sso" },
      ]);
      expect(fake.callsOf("getLink")).toHaveLength(0);
      expect(fake.callsOf("beginHostConfirm")).toHaveLength(0);
    });

    it("carries one held host code and command on a token session over two reads", async () => {
      const on = await server();
      fake.answers.set("getSession", sessionOf("session-1", "token"));
      fake.answers.set(
        "getAcceptedState",
        acceptedState(
          defaultBranch(AvailabilityState.CONFIRM),
          settingsBranch(AvailabilityState.CONFIRM),
        ),
      );
      const expiresAtMs = on.scheduler.time + 600_000;
      fake.queue("beginHostConfirm", hostCode("K7Q2-9XPM", expiresAtMs));
      const prompt = {
        kind: "host_confirmation",
        purpose: "ACTION_KIND_ACCEPT_OWNERS",
        code: "K7Q2-9XPM",
        expires_at: new Date(expiresAtMs).toISOString(),
        command: "mintswarm-server confirm K7Q2-9XPM",
      };
      expect(confirms(await json(on, "accepted_state", { repository: REPOSITORY }))).toEqual([
        prompt,
        prompt,
      ]);
      expect(confirms(await json(on, "accepted_state", { repository: REPOSITORY }))).toEqual([
        prompt,
        prompt,
      ]);
      const begun = fake.callsOf("beginHostConfirm");
      expect(begun).toHaveLength(1);
      expect((begun[0]?.request as BeginHostConfirmRequest).purpose).toBe(ActionKind.ACCEPT_OWNERS);
    });

    it("mints a code again after it expires, and after a session read shows the window open", async () => {
      const on = await server();
      fake.answers.set("getSession", sessionOf("session-1", "token"));
      fake.answers.set("getAcceptedState", acceptedState(defaultBranch(AvailabilityState.CONFIRM)));
      const code = async (): Promise<unknown> =>
        (
          confirms(await json(on, "accepted_state", { repository: REPOSITORY }))[0] as {
            code: unknown;
          }
        ).code;

      fake.queue("beginHostConfirm", hostCode("CODE-1", on.scheduler.time + 60_000));
      expect(await code()).toBe("CODE-1");
      on.scheduler.time += 60_000;
      fake.queue("beginHostConfirm", hostCode("CODE-2", on.scheduler.time + 600_000));
      expect(await code()).toBe("CODE-2");
      expect(await code()).toBe("CODE-2");

      fake.queue(
        "getSession",
        sessionOf("session-1", "token", {
          open: true,
          purpose: ActionKind.ACCEPT_OWNERS,
          closesAtMs: on.scheduler.time + 600_000,
        }),
      );
      expect(await json(on, "session")).toMatchObject({ admin_window: { open: true } });
      fake.queue("beginHostConfirm", hostCode("CODE-3", on.scheduler.time + 600_000));
      expect(await code()).toBe("CODE-3");
      expect(fake.callsOf("beginHostConfirm")).toHaveLength(3);
    });

    it("never shows another session's code after the session id changes", async () => {
      const on = await server();
      fake.answers.set("getAcceptedState", acceptedState(defaultBranch(AvailabilityState.CONFIRM)));
      fake.answers.set("getSession", sessionOf("session-1", "token"));
      fake.queue("beginHostConfirm", hostCode("FIRST", on.scheduler.time + 600_000));
      expect(confirms(await json(on, "accepted_state", { repository: REPOSITORY }))).toMatchObject([
        { code: "FIRST" },
      ]);
      fake.answers.set("getSession", sessionOf("session-2", "token"));
      fake.queue("beginHostConfirm", hostCode("SECOND", on.scheduler.time + 600_000));
      expect(confirms(await json(on, "accepted_state", { repository: REPOSITORY }))).toMatchObject([
        { code: "SECOND" },
      ]);
      expect(fake.callsOf("beginHostConfirm")).toHaveLength(2);
    });

    it("drops every held code when a session read shows the window open with no purpose", async () => {
      const on = await server();
      fake.answers.set("getSession", sessionOf("session-1", "token"));
      fake.answers.set("getAcceptedState", acceptedState(defaultBranch(AvailabilityState.CONFIRM)));
      fake.queue("beginHostConfirm", hostCode("HELD", on.scheduler.time + 600_000));
      expect(confirms(await json(on, "accepted_state", { repository: REPOSITORY }))).toMatchObject([
        { code: "HELD" },
      ]);

      fake.queue(
        "getSession",
        sessionOf("session-1", "token", {
          open: true,
          closesAtMs: on.scheduler.time + 600_000,
        }),
      );
      expect(await json(on, "session")).toMatchObject({ admin_window: { open: true } });
      fake.queue("beginHostConfirm", hostCode("FRESH", on.scheduler.time + 600_000));
      expect(confirms(await json(on, "accepted_state", { repository: REPOSITORY }))).toMatchObject([
        { code: "FRESH" },
      ]);
      expect(fake.callsOf("beginHostConfirm")).toHaveLength(2);
    });

    it("never holds a code whose BeginHostConfirm answer has no expires_at", async () => {
      const on = await server();
      fake.answers.set("getSession", sessionOf("session-1", "token"));
      fake.answers.set("getAcceptedState", acceptedState(defaultBranch(AvailabilityState.CONFIRM)));
      fake.answers.set("beginHostConfirm", {
        value: create(BeginHostConfirmResponseSchema, { code: "UNTIMED" }),
      });
      await json(on, "accepted_state", { repository: REPOSITORY });
      await json(on, "accepted_state", { repository: REPOSITORY });
      expect(fake.callsOf("beginHostConfirm")).toHaveLength(2);
    });

    it("takes the host arm for a provider the plane does not list", async () => {
      const on = await server();
      fake.answers.set("getSession", sessionOf("session-1", "retired"));
      fake.queue("getAcceptedState", acceptedState(defaultBranch(AvailabilityState.CONFIRM)));
      fake.queue("beginHostConfirm", hostCode("K7Q2-9XPM", on.scheduler.time + 600_000));
      expect(confirms(await json(on, "accepted_state", { repository: REPOSITORY }))).toMatchObject([
        { kind: "host_confirmation", command: "mintswarm-server confirm K7Q2-9XPM" },
      ]);
    });

    it("answers the unavailable prompt and the rest of the state when BeginHostConfirm fails", async () => {
      const on = await server();
      fake.answers.set("getSession", sessionOf("session-1", "token"));
      fake.queue("getAcceptedState", acceptedState(defaultBranch(AvailabilityState.CONFIRM)));
      fake.queue("beginHostConfirm", { error: new ConnectError("down", Code.Unavailable) });
      const answer = (await json(on, "accepted_state", { repository: REPOSITORY })) as {
        branches: { branch_name: string; confirm: { kind: string; error: string } }[];
      };
      expect(answer.branches[0]?.branch_name).toBe("master");
      expect(answer.branches[0]?.confirm.kind).toBe("unavailable");
      expect(answer.branches[0]?.confirm.error.startsWith("UNAVAILABLE: ")).toBe(true);
    });
  });

  describe("the prompt for an endpoint admin row", () => {
    /** The prompt for `BRANCH_PROTECTION` from a prompter over the fake. */
    async function prompt(on: Session): Promise<unknown> {
      const prompter = new ConfirmPrompter({
        auth: createClients(fake.url, on.signIn).auth,
        now: () => on.scheduler.time,
      });
      return prompter.prompt(ActionKind.BRANCH_PROTECTION);
    }

    it("is a github session's own fresh sign-in, with no GetLink", async () => {
      const on = await server();
      fake.answers.set("getSession", sessionOf("session-1", "github"));
      expect(await prompt(on)).toEqual({
        kind: "fresh_sign_in",
        tool: "fresh_sign_in",
        provider: "github",
      });
      expect(fake.callsOf("getLink")).toHaveLength(0);
    });

    it.each(["sso", "token"])(
      "is the GitHub fresh sign-in on a linked %s session, after one GetLink",
      async (provider) => {
        const on = await server();
        fake.answers.set("getSession", sessionOf("session-1", provider));
        fake.queue("getLink", linkOf(LinkState.ACTIVE));
        expect(await prompt(on)).toEqual({
          kind: "fresh_sign_in",
          tool: "fresh_sign_in",
          provider: "github",
        });
        expect(fake.callsOf("getLink")).toHaveLength(1);
        expect(fake.callsOf("beginHostConfirm")).toHaveLength(0);
      },
    );

    it.each([
      ["sso", undefined],
      ["sso", LinkState.REFRESH_FAILED],
      ["token", LinkState.REVOKED],
    ])(
      "is unavailable naming the link tool on a %s session with link %s",
      async (provider, state) => {
        const on = await server();
        fake.answers.set("getSession", sessionOf("session-1", provider));
        fake.queue("getLink", linkOf(state));
        const answered = (await prompt(on)) as { kind: string; error: string };
        expect(answered.kind).toBe("unavailable");
        expect(answered.error).toContain("ACTION_KIND_BRANCH_PROTECTION");
        expect(answered.error).toContain("with the link tool");
        expect(fake.callsOf("getLink")).toHaveLength(1);
        expect(fake.callsOf("beginHostConfirm")).toHaveLength(0);
      },
    );

    it("is unavailable when the plane lists no github provider", async () => {
      const on = await server();
      fake.answers.set("getSession", sessionOf("session-1", "sso"));
      fake.answers.set("listProviders", {
        value: create(ListProvidersResponseSchema, {
          providers: [{ id: "sso", displayName: "SSO", kind: ProviderKind.OIDC }],
        }),
      });
      fake.queue("getLink", linkOf(LinkState.ACTIVE));
      const answered = (await prompt(on)) as { kind: string; error: string };
      expect(answered.kind).toBe("unavailable");
      expect(answered.error).toContain("lists no github provider");
      expect(fake.callsOf("beginHostConfirm")).toHaveLength(0);
    });
  });

  describe("accept_owners", () => {
    /** The default branch's arguments, with `commit` when set. */
    function defaultArgs(commit?: string): Record<string, unknown> {
      return {
        repository: REPOSITORY,
        branch: "ACCEPTED_BRANCH_DEFAULT",
        ...(commit === undefined ? {} : { commit }),
      };
    }

    /** The line a commit not shown for `repository` and `branch` is refused with. */
    function notShown(commit: string, repository: string, branch: string): string {
      return `invalid argument: commit ${commit} was not shown for ${repository} ${branch}; call accept_owners without commit first`;
    }

    it("shows the diff, and on the settings branch the resulting owners, with no AcceptOwners", async () => {
      const on = await server();
      fake.answers.set(
        "getAcceptedState",
        acceptedState(defaultBranch(AvailabilityState.ACT), settingsBranch(AvailabilityState.ACT)),
      );
      expect(await json(on, "accept_owners", defaultArgs())).toEqual({
        state: "shown",
        repository: REPOSITORY,
        branch: "ACCEPTED_BRANCH_DEFAULT",
        branch_name: "master",
        commit: DEFAULT_COMMIT,
        diff: { text: "+* @octocat\n", original_length: 12 },
        accept_owners: {
          action: "ACTION_KIND_ACCEPT_OWNERS",
          state: "AVAILABILITY_STATE_ACT",
        },
      });
      expect(
        await json(on, "accept_owners", {
          repository: REPOSITORY,
          branch: "ACCEPTED_BRANCH_SETTINGS",
        }),
      ).toEqual({
        state: "shown",
        repository: REPOSITORY,
        branch: "ACCEPTED_BRANCH_SETTINGS",
        branch_name: "mintswarm-settings",
        commit: SETTINGS_COMMIT,
        resulting_owners: { logins: ["zmij", "mintswarm/admins"] },
        accept_owners: {
          action: "ACTION_KIND_ACCEPT_OWNERS",
          state: "AVAILABILITY_STATE_ACT",
        },
      });
      expect(fake.callsOf("acceptOwners")).toHaveLength(0);
    });

    it("answers nothing_pending, and a branch the state does not hold as a failure", async () => {
      const on = await server();
      const settled: Branch = {
        branch: AcceptedBranch.DEFAULT,
        branchName: "master",
        acceptedCommit: DEFAULT_COMMIT,
      };
      fake.answers.set("getAcceptedState", acceptedState(settled));
      expect(await json(on, "accept_owners", defaultArgs())).toEqual({
        state: "nothing_pending",
        repository: REPOSITORY,
        branch: "ACCEPTED_BRANCH_DEFAULT",
        branch_name: "master",
        accepted_commit: DEFAULT_COMMIT,
      });
      expect(
        await on.call("accept_owners", {
          repository: REPOSITORY,
          branch: "ACCEPTED_BRANCH_SETTINGS",
        }),
      ).toEqual({
        isError: true,
        text: `the accepted state of ${REPOSITORY} holds no ACCEPTED_BRANCH_SETTINGS branch`,
      });
    });

    it("refuses a commit it did not show, with no AcceptOwners", async () => {
      const on = await server();
      const other = await server();
      fake.answers.set(
        "getAcceptedState",
        acceptedState(defaultBranch(AvailabilityState.ACT), settingsBranch(AvailabilityState.ACT)),
      );
      expect(await on.call("accept_owners", defaultArgs(DEFAULT_COMMIT))).toEqual({
        isError: true,
        text: notShown(DEFAULT_COMMIT, REPOSITORY, "ACCEPTED_BRANCH_DEFAULT"),
      });

      await json(on, "accept_owners", {
        repository: REPOSITORY,
        branch: "ACCEPTED_BRANCH_SETTINGS",
      });
      expect(
        await on.call("accept_owners", {
          repository: REPOSITORY,
          branch: "ACCEPTED_BRANCH_DEFAULT",
          commit: SETTINGS_COMMIT,
        }),
      ).toEqual({
        isError: true,
        text: notShown(SETTINGS_COMMIT, REPOSITORY, "ACCEPTED_BRANCH_DEFAULT"),
      });

      await json(on, "accept_owners", defaultArgs());
      expect(
        await on.call("accept_owners", {
          repository: "mintswarm/tenets",
          branch: "ACCEPTED_BRANCH_DEFAULT",
          commit: DEFAULT_COMMIT,
        }),
      ).toEqual({
        isError: true,
        text: notShown(DEFAULT_COMMIT, "mintswarm/tenets", "ACCEPTED_BRANCH_DEFAULT"),
      });
      expect(await other.call("accept_owners", defaultArgs(DEFAULT_COMMIT))).toEqual({
        isError: true,
        text: notShown(DEFAULT_COMMIT, REPOSITORY, "ACCEPTED_BRANCH_DEFAULT"),
      });
      expect(fake.callsOf("acceptOwners")).toHaveLength(0);
    });

    it("accepts the shown commit with exactly one AcceptOwners, then forgets it", async () => {
      const on = await server();
      fake.answers.set("getAcceptedState", acceptedState(defaultBranch(AvailabilityState.ACT)));
      await json(on, "accept_owners", defaultArgs());
      fake.queue("acceptOwners", ACCEPTED);
      expect(await json(on, "accept_owners", defaultArgs(DEFAULT_COMMIT))).toEqual({
        state: "accepted",
        repository: REPOSITORY,
        branch: "ACCEPTED_BRANCH_DEFAULT",
        commit: DEFAULT_COMMIT,
      });
      const calls = fake.callsOf("acceptOwners");
      expect(calls).toHaveLength(1);
      const request = calls[0]?.request as AcceptOwnersRequest;
      expect([request.repository, request.branch, request.commit]).toEqual([
        REPOSITORY,
        AcceptedBranch.DEFAULT,
        DEFAULT_COMMIT,
      ]);
      expect((await on.call("accept_owners", defaultArgs(DEFAULT_COMMIT))).isError).toBe(true);
      expect(fake.callsOf("acceptOwners")).toHaveLength(1);
    });

    it("carries the prompt with a shown change whose availability is confirm", async () => {
      const on = await server();
      fake.answers.set("getSession", sessionOf("session-1", "github"));
      fake.answers.set("getAcceptedState", acceptedState(defaultBranch(AvailabilityState.CONFIRM)));
      expect(await json(on, "accept_owners", defaultArgs())).toMatchObject({
        state: "shown",
        commit: DEFAULT_COMMIT,
        accept_owners: { state: "AVAILABILITY_STATE_CONFIRM" },
        confirm: { kind: "fresh_sign_in", tool: "fresh_sign_in", provider: "github" },
      });
    });

    it.each([
      ["github", { kind: "fresh_sign_in", tool: "fresh_sign_in", provider: "github" }],
      [
        "token",
        {
          kind: "host_confirmation",
          purpose: "ACTION_KIND_ACCEPT_OWNERS",
          code: "K7Q2-9XPM",
          command: "mintswarm-server confirm K7Q2-9XPM",
        },
      ],
    ])(
      "answers a confirm refusal on a %s session with the prompt, and the retry accepts",
      async (provider, prompt) => {
        const on = await server();
        fake.answers.set("getSession", sessionOf("session-1", provider));
        fake.answers.set("getAcceptedState", acceptedState(defaultBranch(AvailabilityState.ACT)));
        fake.queue("beginHostConfirm", hostCode("K7Q2-9XPM", on.scheduler.time + 600_000));
        await json(on, "accept_owners", defaultArgs());
        fake.queue("acceptOwners", { error: confirmRefused(CONFIRM_MESSAGE) }, ACCEPTED);
        expect(await json(on, "accept_owners", defaultArgs(DEFAULT_COMMIT))).toMatchObject({
          state: "confirm",
          message: CONFIRM_MESSAGE,
          confirm: prompt,
        });
        expect(await json(on, "accept_owners", defaultArgs(DEFAULT_COMMIT))).toMatchObject({
          state: "accepted",
        });
        expect(fake.callsOf("acceptOwners")).toHaveLength(2);
        expect(fake.callsOf("beginHostConfirm")).toHaveLength(provider === "token" ? 1 : 0);
      },
    );

    it("forgets the shown commit on FAILED_PRECONDITION, and keeps it on UNAVAILABLE", async () => {
      const on = await server();
      fake.answers.set("getAcceptedState", acceptedState(defaultBranch(AvailabilityState.ACT)));
      await json(on, "accept_owners", defaultArgs());
      fake.queue(
        "acceptOwners",
        { error: new ConnectError("down", Code.Unavailable) },
        { error: new ConnectError("not the pending head", Code.FailedPrecondition) },
      );
      const unavailable = await on.call("accept_owners", defaultArgs(DEFAULT_COMMIT));
      expect(unavailable.isError).toBe(true);
      expect(unavailable.text.startsWith("UNAVAILABLE: ")).toBe(true);
      const failed = await on.call("accept_owners", defaultArgs(DEFAULT_COMMIT));
      expect(failed.isError).toBe(true);
      expect(failed.text.startsWith("FAILED_PRECONDITION: ")).toBe(true);
      expect(await on.call("accept_owners", defaultArgs(DEFAULT_COMMIT))).toEqual({
        isError: true,
        text: notShown(DEFAULT_COMMIT, REPOSITORY, "ACCEPTED_BRANCH_DEFAULT"),
      });
      expect(fake.callsOf("acceptOwners")).toHaveLength(2);
    });

    it("refuses an unspecified branch before any call", async () => {
      const on = await server();
      const before = fake.calls.length;
      const refused = await on.call("accept_owners", {
        repository: REPOSITORY,
        branch: "ACCEPTED_BRANCH_UNSPECIFIED",
      });
      expect(refused.isError).toBe(true);
      expect(refused.text.startsWith("invalid argument: ")).toBe(true);
      expect(fake.calls.slice(before).filter((call) => call.method !== "renewDirectives")).toEqual(
        [],
      );
    });
  });
});
