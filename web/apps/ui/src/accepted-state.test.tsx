import type {
  AcceptedBranchStateJson,
  ActionAvailabilityJson,
  GetAcceptedStateResponseJson,
} from "@mintswarm/api";
import { CSRF_HEADER } from "@mintswarm/api";
import { cleanup, fireEvent, render, screen, waitFor, within } from "@testing-library/react";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { AcceptedStatePage } from "./accepted-state";
import { SessionGate } from "./session";

type Reply = readonly [number, unknown];

/**
 * A `fetch` that answers `METHOD /path` with the next of its replies, keeping the last one for
 * every later request, and the requests it got.
 */
function stubFetch(routes: Readonly<Record<string, readonly Reply[]>>) {
  const requests: Request[] = [];
  const served = new Map<string, number>();
  const fetch: typeof globalThis.fetch = (input, init) => {
    const request = new Request(
      new URL(input instanceof Request ? input.url : input, "http://ui.test"),
      init,
    );
    requests.push(request);
    const route = `${request.method} ${new URL(request.url).pathname}`;
    const replies = routes[route] ?? [];
    const count = served.get(route) ?? 0;
    served.set(route, count + 1);
    const [status, body] = replies[Math.min(count, replies.length - 1)] ?? [404, { code: 5 }];
    return Promise.resolve(new Response(JSON.stringify(body), { status }));
  };
  return { fetch, requests };
}

/** The requests to `METHOD /path`. */
function sentTo(requests: readonly Request[], route: string): Request[] {
  return requests.filter(
    (request) => `${request.method} ${new URL(request.url).pathname}` === route,
  );
}

const ACCEPTED_STATE = "GET /v1/auth/accepted-state";
const ACCEPT = "POST /v1/auth/accepted-state/accept";

const ACT: ActionAvailabilityJson = {
  action: "ACTION_KIND_ACCEPT_OWNERS",
  state: "AVAILABILITY_STATE_ACT",
};
const CONFIRM: ActionAvailabilityJson = {
  action: "ACTION_KIND_ACCEPT_OWNERS",
  state: "AVAILABILITY_STATE_CONFIRM",
};

/** Text that looks like a link, which the diff must show as text. */
const LINK_LIKE = '<a href="https://example.test/x">click</a>\n+* @acme/admins';

const MASTER: AcceptedBranchStateJson = {
  branch: "ACCEPTED_BRANCH_DEFAULT",
  branchName: "master",
  acceptedCommit: "aaa111",
  drift: "bbb000",
  owners: { logins: ["octocat"] },
  pending: {
    commit: "bbb222",
    diff: { text: LINK_LIKE, truncated: true, originalLength: 9000 },
  },
  rules: [
    {
      rule: "BRANCH_RULE_KIND_CODE_OWNER_REVIEW",
      required: false,
      source: "RULE_SOURCE_GITHUB",
    },
    {
      rule: "BRANCH_RULE_KIND_DISMISS_STALE_APPROVALS",
      required: true,
      source: "RULE_SOURCE_GITHUB",
    },
  ],
  acceptOwners: ACT,
  codeOwnerReviewWarning: true,
};

const SETTINGS: AcceptedBranchStateJson = {
  branch: "ACCEPTED_BRANCH_SETTINGS",
  branchName: "mintswarm-settings",
  pending: { commit: "ccc333", resultingOwners: { logins: ["octocat", "acme/admins"] } },
  rules: [
    {
      rule: "BRANCH_RULE_KIND_CODE_OWNER_REVIEW",
      required: true,
      source: "RULE_SOURCE_OPERATOR",
    },
  ],
  acceptOwners: ACT,
};

const STATE: GetAcceptedStateResponseJson = {
  policy: { changes: "OWNERSHIP_CHANGES_REVIEWED", bypassByOwner: false },
  branches: [MASTER, SETTINGS],
};

const GITHUB_SESSION: Reply = [
  200,
  { session: { id: "s", provider: "github", interactive: true } },
];
const LINKED: Reply = [200, { link: { state: "LINK_STATE_ACTIVE", login: "octocat" } }];
const PROJECTS: Reply = [
  200,
  {
    projects: [
      {
        project: "p",
        trackerRepository: "acme/widgets",
        repositories: ["acme/widgets", "acme/tools"],
      },
    ],
  },
];
const PROVIDERS: Reply = [
  200,
  {
    providers: [
      { id: "github", kind: "PROVIDER_KIND_GITHUB" },
      { id: "ci", kind: "PROVIDER_KIND_TOKEN" },
    ],
  },
];
const CONFIRM_REFUSAL: Reply = [
  403,
  {
    code: 7,
    message: "needs an open admin window",
    details: [
      {
        "@type": "type.googleapis.com/google.rpc.ErrorInfo",
        reason: "ACTION_REFUSED",
        domain: "mintswarm.dev",
        metadata: { state: "confirm" },
      },
    ],
  },
];

/** The page inside a signed-in gate whose calls `routes` answers. */
function renderPage(routes: Readonly<Record<string, readonly Reply[]>>) {
  const stub = stubFetch({
    "GET /v1/auth/session": [GITHUB_SESSION],
    "GET /v1/auth/link": [LINKED],
    "GET /v1/projects": [PROJECTS],
    "GET /v1/auth/providers": [PROVIDERS],
    [ACCEPTED_STATE]: [[200, STATE]],
    ...routes,
  });
  const options = { baseUrl: "", fetch: stub.fetch, clientName: "web" };
  render(
    <SessionGate options={options} navigate={vi.fn()}>
      <AcceptedStatePage options={options} />
    </SessionGate>,
  );
  return stub;
}

/** The section of the branch named `name`, once it shows. */
async function branchSection(name: string): Promise<HTMLElement> {
  return screen.findByRole("region", { name: `Branch ${name}` });
}

/** Opens the accept-owners dialog of the branch named `name`. */
async function openDialog(name: string): Promise<HTMLElement> {
  const section = await branchSection(name);
  fireEvent.click(within(section).getByRole("button", { name: "Accept owners" }));
  return screen.getByRole("dialog");
}

/** The text of each cell of each row of `section`'s rules. */
function ruleRows(section: HTMLElement): string[][] {
  return within(section)
    .getAllByRole("row")
    .map((row) =>
      within(row)
        .getAllByRole("cell")
        .map((cell) => cell.textContent),
    );
}

beforeEach(() => {
  history.replaceState(null, "", "/");
});

afterEach(cleanup);

test("each branch shows its rules with their read-or-stated marker", async () => {
  const { requests } = renderPage({});

  expect(ruleRows(await branchSection("master"))).toEqual([
    ["Code Owners review", "not required", "read from GitHub"],
    ["Dismiss stale approvals", "required", "read from GitHub"],
  ]);
  expect(ruleRows(await branchSection("mintswarm-settings"))).toEqual([
    ["Code Owners review", "required", "stated by the operator"],
  ]);
  const [read] = sentTo(requests, ACCEPTED_STATE);
  expect(new URL(read?.url ?? "").searchParams.get("repository")).toBe("acme/widgets");
  expect(screen.getByRole("combobox", { name: "Repository" })).toBeDefined();
  expect(screen.getAllByRole("option").map((option) => option.textContent)).toEqual([
    "acme/widgets",
    "acme/tools",
  ]);
});

test("the Code Owners review warning shows on its branch only", async () => {
  renderPage({});

  const warning = "Warning: this branch does not require a Code Owners review.";
  expect(within(await branchSection("master")).getByText(warning)).toBeDefined();
  expect(within(await branchSection("mintswarm-settings")).queryByText(warning)).toBeNull();
});

test("the dialog shows the diff as text, with no link, and its truncation note", async () => {
  renderPage({});

  const dialog = await openDialog("master");

  expect(dialog.querySelector("pre")?.textContent).toBe(LINK_LIKE);
  expect(within(dialog).queryByRole("link")).toBeNull();
  expect(dialog.querySelector("a")).toBeNull();
  expect(within(dialog).getByText(/cut short/).textContent).toContain("9000 bytes");
});

test.each([
  ["act", ACT],
  ["confirm", CONFIRM],
])(
  "a branch with nothing pending and %s shows no accept-owners control",
  async (_, acceptOwners) => {
    const inSync: AcceptedBranchStateJson = {
      branch: "ACCEPTED_BRANCH_DEFAULT",
      branchName: "master",
      acceptedCommit: "aaa111",
      owners: { logins: ["octocat"] },
      acceptOwners,
    };
    renderPage({ [ACCEPTED_STATE]: [[200, { branches: [inSync, SETTINGS] }]] });

    const master = await branchSection("master");
    expect(within(master).getByText("Nothing is pending.")).toBeDefined();
    expect(within(master).queryByRole("button")).toBeNull();
    const settings = await branchSection("mintswarm-settings");
    expect(within(settings).queryByText("Nothing is pending.")).toBeNull();
    expect(within(settings).getByRole("button", { name: "Accept owners" })).toBeDefined();
  },
);

test("the dialog shows the resulting owners for a branch with no accepted state", async () => {
  renderPage({});

  expect(
    within(await branchSection("mintswarm-settings")).getByText("None accepted yet."),
  ).toBeDefined();
  const dialog = await openDialog("mintswarm-settings");

  expect(
    within(dialog)
      .getAllByRole("listitem")
      .map((item) => item.textContent),
  ).toEqual(["octocat", "acme/admins"]);
  expect(dialog.querySelector("pre")).toBeNull();
});

test("Cancel closes the dialog and sends no AcceptOwners", async () => {
  const { requests } = renderPage({ [ACCEPT]: [[200, {}]] });

  const dialog = await openDialog("master");
  fireEvent.click(within(dialog).getByRole("button", { name: "Cancel" }));

  expect(screen.queryByRole("dialog")).toBeNull();
  expect(sentTo(requests, ACCEPT)).toHaveLength(0);
});

test("Accept sends one AcceptOwners for the shown commit and reads the state again", async () => {
  const { requests } = renderPage({ [ACCEPT]: [[200, {}]] });

  const dialog = await openDialog("master");
  fireEvent.click(within(dialog).getByRole("button", { name: "Accept" }));

  await waitFor(() => {
    expect(screen.queryByRole("dialog")).toBeNull();
  });
  const posts = sentTo(requests, ACCEPT);
  expect(posts).toHaveLength(1);
  expect(JSON.parse((await posts[0]?.text()) ?? "")).toEqual({
    repository: "acme/widgets",
    branch: "ACCEPTED_BRANCH_DEFAULT",
    commit: "bbb222",
  });
  expect(posts[0]?.headers.get(CSRF_HEADER)).toBe("1");
  await waitFor(() => {
    expect(sentTo(requests, ACCEPTED_STATE)).toHaveLength(2);
  });
});

test("a confirm refusal of AcceptOwners shows the confirm prompt in the dialog", async () => {
  renderPage({ [ACCEPT]: [CONFIRM_REFUSAL] });

  const dialog = await openDialog("master");
  fireEvent.click(within(dialog).getByRole("button", { name: "Accept" }));

  expect(await within(dialog).findByRole("button", { name: "Sign in again" })).toBeDefined();
  expect(within(dialog).queryByRole("alert")).toBeNull();
});

test("another refusal of AcceptOwners shows its message", async () => {
  renderPage({ [ACCEPT]: [[400, { code: 9, message: "not the head" }]] });

  const dialog = await openDialog("master");
  fireEvent.click(within(dialog).getByRole("button", { name: "Accept" }));

  expect((await within(dialog).findByRole("alert")).textContent).toBe("not the head");
});

test("'Check again' after a host confirmation reads the accepted state again", async () => {
  const closesAt = "2026-12-31T12:30:00Z";
  const { requests } = renderPage({
    "GET /v1/auth/session": [
      [200, { session: { id: "s", provider: "ci" } }],
      [200, { session: { id: "s", provider: "ci", adminWindow: { open: true, closesAt } } }],
    ],
    "GET /v1/auth/link": [[200, {}]],
    "POST /v1/auth/host-confirmations": [[200, { code: "XKCD-1234" }]],
    [ACCEPTED_STATE]: [
      [200, { branches: [{ ...MASTER, acceptOwners: CONFIRM }] }],
      [200, { branches: [{ ...MASTER, acceptOwners: ACT }] }],
    ],
  });

  const section = await branchSection("master");
  fireEvent.click(await within(section).findByRole("button", { name: "Confirm on the host" }));
  fireEvent.click(await within(section).findByRole("button", { name: "Check again" }));

  await waitFor(() => {
    expect(sentTo(requests, ACCEPTED_STATE)).toHaveLength(2);
  });
  expect(
    new URL(sentTo(requests, ACCEPTED_STATE)[1]?.url ?? "").searchParams.get("repository"),
  ).toBe("acme/widgets");
  const reread = await branchSection("master");
  expect(await within(reread).findByRole("button", { name: "Accept owners" })).toBeDefined();
  expect(within(reread).queryByRole("button", { name: "Confirm on the host" })).toBeNull();
  expect(await screen.findByText(/^Admin window open until/)).toBeDefined();
});

test("a failed read of the accepted state shows as an alert", async () => {
  renderPage({ [ACCEPTED_STATE]: [[503, { code: 14, message: "the reads are down" }]] });

  expect((await screen.findByRole("alert")).textContent).toBe("the reads are down");
});

test("the read-only view without a sign-in reads no accepted state", async () => {
  const { requests } = renderPage({
    "GET /v1/auth/session": [[401, { code: 16, message: "no session" }]],
    "POST /auth/github/device/poll": [[403, { code: 7, message: "no pre-session" }]],
    "GET /v1/auth/providers": [[200, {}]],
  });

  expect((await screen.findByRole("status")).textContent).toContain("serves no login provider");
  expect(sentTo(requests, ACCEPTED_STATE)).toHaveLength(0);
  expect(sentTo(requests, "GET /v1/projects")).toHaveLength(0);
});
