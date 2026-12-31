import { ControlApiError, CSRF_HEADER, WatchStreamError } from "@mintswarm/api";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { useAvailability } from "./availability";
import { useConfirm } from "./confirm";
import { SessionGate, useSession } from "./session";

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

const UNAUTHENTICATED: Reply = [401, { code: 16, message: "no session" }];
const PRE_SESSION_INVALID: Reply = [
  403,
  {
    code: 7,
    message: "no pre-session",
    details: [
      { "@type": "type.googleapis.com/google.rpc.ErrorInfo", reason: "PRE_SESSION_INVALID" },
    ],
  },
];
const PROVIDERS: Reply = [
  200,
  { providers: [{ id: "github", displayName: "GitHub", kind: "PROVIDER_KIND_GITHUB" }] },
];
const SESSION: Reply = [200, { session: { id: "s", provider: "github", interactive: true } }];
const NON_INTERACTIVE: Reply = [200, { session: { id: "s", provider: "github" } }];
const LINKED: Reply = [200, { link: { state: "LINK_STATE_ACTIVE", login: "octocat" } }];
const UNLINKED: Reply = [200, {}];

/** The `METHOD /path` of each request. */
function routesOf(requests: readonly Request[]): string[] {
  return requests.map((request) => `${request.method} ${new URL(request.url).pathname}`);
}

/** A child that shows one item, so the availability stream opens. */
function ItemView() {
  useAvailability({ project: "p", repository: "a/b", kind: "issue", number: 7 }, []);
  return <p>the item</p>;
}

/** A child that reports `error` when its button is clicked. */
function Reporter({ error }: { readonly error: unknown }) {
  const { report } = useSession();
  return (
    <button
      type="button"
      onClick={() => {
        report(error);
      }}
    >
      Report
    </button>
  );
}

beforeEach(() => {
  history.replaceState(null, "", "/");
});

afterEach(cleanup);

test("an UNAUTHENTICATED GetSession and a refused poll lead to the login page", async () => {
  const { fetch, requests } = stubFetch({
    "GET /v1/auth/session": [UNAUTHENTICATED],
    "POST /auth/github/device/poll": [PRE_SESSION_INVALID],
    "GET /v1/auth/providers": [PROVIDERS],
  });

  render(<SessionGate options={{ baseUrl: "", fetch }} navigate={vi.fn()} />);

  expect(await screen.findByRole("button", { name: "GitHub" })).toBeDefined();
  expect(requests.map((request) => `${request.method} ${new URL(request.url).pathname}`)).toEqual([
    "GET /v1/auth/session",
    "POST /auth/github/device/poll",
    "GET /v1/auth/providers",
  ]);
  expect(requests[1]?.headers.get(CSRF_HEADER)).toBe("1");
});

test("the login page sends the current location to the start route as return_to", async () => {
  history.replaceState(null, "", "/items?state=open#top");
  const { fetch } = stubFetch({
    "GET /v1/auth/session": [UNAUTHENTICATED],
    "POST /auth/github/device/poll": [PRE_SESSION_INVALID],
    "GET /v1/auth/providers": [PROVIDERS],
  });
  const navigate = vi.fn();

  render(<SessionGate options={{ baseUrl: "", fetch }} navigate={navigate} />);
  fireEvent.click(await screen.findByRole("button", { name: "GitHub" }));

  expect(navigate).toHaveBeenCalledExactlyOnceWith(
    "/auth/github/start?provider=github&return_to=%2Fitems%3Fstate%3Dopen%23top",
  );
});

test("a pending poll shows the user code and polls again until signed in", async () => {
  const pending = {
    state: "pending",
    userCode: "ABCD-1234",
    verificationUri: "https://github.com/login/device",
    intervalSeconds: 0,
    expiresInSeconds: 900,
  };
  const { fetch } = stubFetch({
    "GET /v1/auth/session": [UNAUTHENTICATED, UNAUTHENTICATED, SESSION],
    "POST /auth/github/device/poll": [
      [200, pending],
      [200, pending],
      [200, { state: "signed_in" }],
    ],
    "GET /v1/auth/link": [LINKED],
  });

  render(<SessionGate options={{ baseUrl: "", fetch }} navigate={vi.fn()} />);

  expect(await screen.findByText("ABCD-1234")).toBeDefined();
  expect(await screen.findByText("Signed in as octocat on GitHub.")).toBeDefined();
});

test.each([
  ["ControlApiError", new ControlApiError(401, { code: 16, message: "gone", reason: undefined })],
  ["WatchStreamError", new WatchStreamError({ code: 16, message: "gone", reason: undefined })],
])("a child reporting an UNAUTHENTICATED %s leads to the login page", async (_, error) => {
  const { fetch } = stubFetch({
    "GET /v1/auth/session": [SESSION],
    "GET /v1/auth/link": [LINKED],
    "GET /v1/auth/providers": [PROVIDERS],
  });

  render(
    <SessionGate options={{ baseUrl: "", fetch }} navigate={vi.fn()}>
      <Reporter error={error} />
    </SessionGate>,
  );
  fireEvent.click(await screen.findByRole("button", { name: "Report" }));

  expect(await screen.findByRole("button", { name: "GitHub" })).toBeDefined();
});

test("a child reporting another error stays signed in", async () => {
  const { fetch } = stubFetch({
    "GET /v1/auth/session": [SESSION],
    "GET /v1/auth/link": [LINKED],
  });

  render(
    <SessionGate options={{ baseUrl: "", fetch }} navigate={vi.fn()}>
      <Reporter error={new ControlApiError(404, { code: 5, message: "no", reason: undefined })} />
    </SessionGate>,
  );
  fireEvent.click(await screen.findByRole("button", { name: "Report" }));

  expect(screen.getByText("Signed in as octocat on GitHub.")).toBeDefined();
});

test("logout posts to the edge with the CSRF header, then shows the login page", async () => {
  const { fetch, requests } = stubFetch({
    "GET /v1/auth/session": [SESSION, UNAUTHENTICATED],
    "GET /v1/auth/link": [LINKED],
    "POST /auth/logout": [[200, {}]],
    "POST /auth/github/device/poll": [PRE_SESSION_INVALID],
    "GET /v1/auth/providers": [PROVIDERS],
  });

  render(<SessionGate options={{ baseUrl: "", fetch }} navigate={vi.fn()} />);
  fireEvent.click(await screen.findByRole("button", { name: "Log out" }));

  expect(await screen.findByRole("button", { name: "GitHub" })).toBeDefined();
  const logout = requests.find((request) => new URL(request.url).pathname === "/auth/logout");
  expect(logout?.method).toBe("POST");
  expect(logout?.headers.get(CSRF_HEADER)).toBe("1");
  expect(logout?.credentials).toBe("include");
});

test("a session without an active GitHub link gets the read-only notice", async () => {
  const { fetch } = stubFetch({
    "GET /v1/auth/session": [SESSION],
    "GET /v1/auth/link": [UNLINKED],
    "GET /v1/auth/providers": [PROVIDERS],
  });

  render(<SessionGate options={{ baseUrl: "", fetch }} navigate={vi.fn()} />);

  expect((await screen.findByRole("status")).textContent).toBe(
    "Without a GitHub link the interface is read-only.",
  );
});

test("a plane that serves no login provider opens the read-only view", async () => {
  const { fetch } = stubFetch({
    "GET /v1/auth/session": [UNAUTHENTICATED],
    "POST /auth/github/device/poll": [PRE_SESSION_INVALID],
    "GET /v1/auth/providers": [[200, {}]],
  });

  render(
    <SessionGate options={{ baseUrl: "", fetch }} navigate={vi.fn()}>
      <p>the reads</p>
    </SessionGate>,
  );

  expect((await screen.findByRole("status")).textContent).toContain("serves no login provider");
  expect(screen.getByText("the reads")).toBeDefined();
});

test("an unlinked interactive session gets a Link GitHub entry to the start route", async () => {
  const { fetch } = stubFetch({
    "GET /v1/auth/session": [SESSION],
    "GET /v1/auth/link": [UNLINKED],
    "GET /v1/auth/providers": [PROVIDERS],
  });
  const navigate = vi.fn();

  render(<SessionGate options={{ baseUrl: "", fetch }} navigate={navigate} />);
  const entry = await screen.findByRole("button", { name: "Link GitHub" });
  window.history.pushState({}, "", "/items?state=open");
  fireEvent.click(entry);

  expect(navigate).toHaveBeenCalledExactlyOnceWith(
    "/auth/github/start?provider=github&return_to=%2Fitems%3Fstate%3Dopen&purpose=link",
  );
});

test("a session that is not interactive gets no entry and reads no providers", async () => {
  const { fetch, requests } = stubFetch({
    "GET /v1/auth/session": [NON_INTERACTIVE],
    "GET /v1/auth/link": [UNLINKED],
    "GET /v1/auth/providers": [PROVIDERS],
  });

  render(<SessionGate options={{ baseUrl: "", fetch }} navigate={vi.fn()} />);

  expect(await screen.findByRole("status")).toBeDefined();
  expect(screen.queryByRole("button", { name: "Link GitHub" })).toBeNull();
  expect(routesOf(requests)).toEqual(["GET /v1/auth/session", "GET /v1/auth/link"]);
});

test.each([
  ["a linked session", LINKED, PROVIDERS],
  [
    "a plane with no github provider",
    UNLINKED,
    [200, { providers: [{ id: "t", kind: "PROVIDER_KIND_TOKEN" }] }] as Reply,
  ],
])("%s gets no entry", async (_, link, providers) => {
  const { fetch } = stubFetch({
    "GET /v1/auth/session": [SESSION],
    "GET /v1/auth/link": [link],
    "GET /v1/auth/providers": [providers],
  });

  render(<SessionGate options={{ baseUrl: "", fetch }} navigate={vi.fn()} />);

  expect(await screen.findByRole("button", { name: "Log out" })).toBeDefined();
  expect(screen.queryByRole("button", { name: "Link GitHub" })).toBeNull();
});

test("a child's link_changed event reads the link again", async () => {
  const { fetch, requests } = stubFetch({
    "GET /v1/auth/session": [SESSION],
    "GET /v1/auth/link": [UNLINKED, LINKED],
    "GET /v1/auth/providers": [PROVIDERS],
    "GET /v1/watch/events:subscribe": [
      [200, { event: { kind: "availability.link_changed", subject: {} } }],
    ],
  });

  render(
    <SessionGate options={{ baseUrl: "", fetch }} navigate={vi.fn()}>
      <ItemView />
    </SessionGate>,
  );

  expect(await screen.findByText("Signed in as octocat on GitHub.")).toBeDefined();
  await waitFor(() => {
    expect(routesOf(requests).filter((route) => route === "GET /v1/auth/link")).toHaveLength(2);
  });
});

const CLOSES_AT = "2026-12-31T12:30:00Z";

test("an open admin window shows the time it closes, from GetSession", async () => {
  const { fetch } = stubFetch({
    "GET /v1/auth/session": [
      [
        200,
        {
          session: {
            id: "s",
            provider: "github",
            interactive: true,
            adminWindow: { open: true, purpose: "ACTION_KIND_ACCEPT_OWNERS", closesAt: CLOSES_AT },
          },
        },
      ],
    ],
    "GET /v1/auth/link": [LINKED],
  });

  render(<SessionGate options={{ baseUrl: "", fetch }} navigate={vi.fn()} />);

  const open = await screen.findByText(/^Admin window open until/);
  expect(open.querySelector("time")?.getAttribute("dateTime")).toBe(CLOSES_AT);
});

test.each([
  ["a closed window", { open: false }],
  ["an absent window", undefined],
])("%s shows the admin window closed", async (_, adminWindow) => {
  const { fetch } = stubFetch({
    "GET /v1/auth/session": [
      [200, { session: { id: "s", provider: "github", interactive: true, adminWindow } }],
    ],
    "GET /v1/auth/link": [LINKED],
  });

  render(<SessionGate options={{ baseUrl: "", fetch }} navigate={vi.fn()} />);

  expect(await screen.findByText("Admin window closed.")).toBeDefined();
});

/** A child that rereads the session through the confirm context when its button is clicked. */
function Rechecker() {
  const confirm = useConfirm();
  return (
    <button type="button" onClick={confirm?.recheck}>
      Recheck
    </button>
  );
}

test("a recheck that reads an open window turns the header to open", async () => {
  const { fetch, requests } = stubFetch({
    "GET /v1/auth/session": [
      [200, { session: { id: "s", provider: "github", interactive: true } }],
      [
        200,
        {
          session: {
            id: "s",
            provider: "github",
            interactive: true,
            adminWindow: { open: true, closesAt: CLOSES_AT },
          },
        },
      ],
    ],
    "GET /v1/auth/link": [LINKED],
  });

  render(
    <SessionGate options={{ baseUrl: "", fetch }} navigate={vi.fn()}>
      <Rechecker />
    </SessionGate>,
  );
  expect(await screen.findByText("Admin window closed.")).toBeDefined();
  fireEvent.click(screen.getByRole("button", { name: "Recheck" }));

  const open = await screen.findByText(/^Admin window open until/);
  expect(open.querySelector("time")?.getAttribute("dateTime")).toBe(CLOSES_AT);
  expect(screen.getByText("Signed in as octocat on GitHub.")).toBeDefined();
  expect(routesOf(requests)).toEqual([
    "GET /v1/auth/session",
    "GET /v1/auth/link",
    "GET /v1/auth/session",
  ]);
});
