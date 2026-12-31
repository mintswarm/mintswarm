import { CSRF_HEADER, type ActionKindJson } from "@mintswarm/api";
import { cleanup, fireEvent, render, screen, waitFor } from "@testing-library/react";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { ActionControl } from "./action-control";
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

/** The `METHOD /path` of each request. */
function routesOf(requests: readonly Request[]): string[] {
  return requests.map((request) => `${request.method} ${new URL(request.url).pathname}`);
}

const PROVIDERS: Reply = [
  200,
  {
    providers: [
      { id: "github", displayName: "GitHub", kind: "PROVIDER_KIND_GITHUB" },
      { id: "ci", displayName: "CI", kind: "PROVIDER_KIND_TOKEN" },
      { id: "sso", displayName: "SSO", kind: "PROVIDER_KIND_OIDC" },
    ],
  },
];
const LINKED: Reply = [200, { link: { state: "LINK_STATE_ACTIVE", login: "octocat" } }];
const UNLINKED: Reply = [200, {}];
const CODE: Reply = [200, { code: "XKCD-1234", expiresAt: "2026-12-31T12:05:00Z" }];

/** The confirm availability of `action`, `accept_owners` unless set. */
function Confirmable({ action = "ACTION_KIND_ACCEPT_OWNERS" }: { action?: ActionKindJson }) {
  return (
    <ActionControl
      availability={{ action, state: "AVAILABILITY_STATE_CONFIRM" }}
      label="Act"
      onAct={vi.fn()}
    />
  );
}

beforeEach(() => {
  history.replaceState(null, "", "/");
});

afterEach(cleanup);

test("a github session gets 'Sign in again', which starts a fresh sign-in", async () => {
  history.replaceState(null, "", "/admin?repo=a%2Fb");
  const { fetch } = stubFetch({
    "GET /v1/auth/session": [
      [200, { session: { id: "s", provider: "github", interactive: true } }],
    ],
    "GET /v1/auth/link": [LINKED],
    "GET /v1/auth/providers": [PROVIDERS],
  });
  const navigate = vi.fn();

  render(
    <SessionGate options={{ baseUrl: "", fetch }} navigate={navigate}>
      <Confirmable />
    </SessionGate>,
  );
  fireEvent.click(await screen.findByRole("button", { name: "Sign in again" }));

  expect(navigate).toHaveBeenCalledExactlyOnceWith(
    "/auth/github/start?provider=github&return_to=%2Fadmin%3Frepo%3Da%252Fb&purpose=fresh_sign_in",
  );
  expect(screen.queryByRole("button", { name: "Confirm on the host" })).toBeNull();
});

test("a token-provider session gets the host confirmation code and the host command", async () => {
  const { fetch, requests } = stubFetch({
    "GET /v1/auth/session": [[200, { session: { id: "s", provider: "ci" } }]],
    "GET /v1/auth/link": [UNLINKED],
    "GET /v1/auth/providers": [PROVIDERS],
    "POST /v1/auth/host-confirmations": [CODE],
  });

  render(
    <SessionGate options={{ baseUrl: "", fetch, clientName: "web" }} navigate={vi.fn()}>
      <Confirmable />
    </SessionGate>,
  );
  fireEvent.click(await screen.findByRole("button", { name: "Confirm on the host" }));

  expect((await screen.findByText(/^mintswarm-server confirm/)).textContent).toBe(
    "mintswarm-server confirm XKCD-1234",
  );
  expect(document.querySelector("time")?.getAttribute("dateTime")).toBe("2026-12-31T12:05:00Z");
  expect(screen.queryByRole("button", { name: "Sign in again" })).toBeNull();
  const posts = requests.filter((request) => request.method === "POST");
  expect(posts).toHaveLength(1);
  expect(new URL(posts[0]?.url ?? "").pathname).toBe("/v1/auth/host-confirmations");
  expect(await posts[0]?.text()).toBe('{"purpose":"ACTION_KIND_ACCEPT_OWNERS"}');
  expect(posts[0]?.headers.get(CSRF_HEADER)).toBe("1");
  expect(posts[0]?.headers.get("content-type")).toBe("application/json");

  fireEvent.click(screen.getByRole("button", { name: "Check again" }));

  await waitFor(() => {
    expect(routesOf(requests).filter((route) => route === "GET /v1/auth/session")).toHaveLength(2);
  });
});

test("the providers are read once, for the first confirm prompt only", async () => {
  const { fetch, requests } = stubFetch({
    "GET /v1/auth/session": [[200, { session: { id: "s", provider: "ci" } }]],
    "GET /v1/auth/link": [UNLINKED],
    "GET /v1/auth/providers": [PROVIDERS],
  });

  render(
    <SessionGate options={{ baseUrl: "", fetch }} navigate={vi.fn()}>
      <Confirmable />
      <Confirmable />
    </SessionGate>,
  );

  expect(await screen.findAllByRole("button", { name: "Confirm on the host" })).toHaveLength(2);
  expect(routesOf(requests)).toEqual([
    "GET /v1/auth/session",
    "GET /v1/auth/link",
    "GET /v1/auth/providers",
  ]);
});

test("an oidc session gets 'Sign in again' at the oidc start route, with no host arm", async () => {
  history.replaceState(null, "", "/admin?repo=a%2Fb");
  const { fetch, requests } = stubFetch({
    "GET /v1/auth/session": [[200, { session: { id: "s", provider: "sso", interactive: true } }]],
    "GET /v1/auth/link": [LINKED],
    "GET /v1/auth/providers": [PROVIDERS],
  });
  const navigate = vi.fn();

  render(
    <SessionGate options={{ baseUrl: "", fetch }} navigate={navigate}>
      <Confirmable />
    </SessionGate>,
  );
  fireEvent.click(await screen.findByRole("button", { name: "Sign in again" }));

  expect(navigate).toHaveBeenCalledExactlyOnceWith(
    "/auth/oidc/start?provider=sso&return_to=%2Fadmin%3Frepo%3Da%252Fb&purpose=fresh_sign_in",
  );
  expect(screen.queryByRole("button", { name: "Confirm on the host" })).toBeNull();
  expect(routesOf(requests)).toEqual([
    "GET /v1/auth/session",
    "GET /v1/auth/link",
    "GET /v1/auth/providers",
  ]);
});

test("a github session's endpoint row starts its own fresh sign-in, with no link read", async () => {
  const { fetch, requests } = stubFetch({
    "GET /v1/auth/session": [
      [200, { session: { id: "s", provider: "github", interactive: true } }],
    ],
    "GET /v1/auth/link": [LINKED],
    "GET /v1/auth/providers": [PROVIDERS],
  });
  const navigate = vi.fn();

  render(
    <SessionGate options={{ baseUrl: "", fetch }} navigate={navigate}>
      <Confirmable action="ACTION_KIND_BRANCH_PROTECTION" />
    </SessionGate>,
  );
  fireEvent.click(await screen.findByRole("button", { name: "Sign in again" }));

  expect(navigate).toHaveBeenCalledExactlyOnceWith(
    "/auth/github/start?provider=github&return_to=%2F&purpose=fresh_sign_in",
  );
  expect(routesOf(requests).filter((route) => route === "GET /v1/auth/link")).toHaveLength(1);
});

test.each(["sso", "ci"])(
  "a linked %s session's endpoint row starts the GitHub fresh sign-in after one link read",
  async (provider) => {
    const { fetch, requests } = stubFetch({
      "GET /v1/auth/session": [[200, { session: { id: "s", provider, interactive: true } }]],
      "GET /v1/auth/link": [LINKED],
      "GET /v1/auth/providers": [PROVIDERS],
    });
    const navigate = vi.fn();

    render(
      <SessionGate options={{ baseUrl: "", fetch }} navigate={navigate}>
        <Confirmable action="ACTION_KIND_BRANCH_PROTECTION" />
      </SessionGate>,
    );
    fireEvent.click(await screen.findByRole("button", { name: "Sign in again" }));

    expect(navigate).toHaveBeenCalledExactlyOnceWith(
      "/auth/github/start?provider=github&return_to=%2F&purpose=fresh_sign_in",
    );
    expect(screen.queryByRole("button", { name: "Confirm on the host" })).toBeNull();
    expect(routesOf(requests)).toEqual([
      "GET /v1/auth/session",
      "GET /v1/auth/link",
      "GET /v1/auth/providers",
      "GET /v1/auth/link",
    ]);
  },
);

test.each([
  ["an unlinked oidc", "sso", [UNLINKED]],
  ["a token", "ci", [[200, { link: { state: "LINK_STATE_REFRESH_FAILED", login: "octocat" } }]]],
  ["an oidc", "sso", [LINKED, [500, { code: 13, message: "broken" }]]],
] satisfies [string, string, Reply[]][])(
  "%s session's endpoint row without an active link shows no prompt",
  async (_, provider, links) => {
    const { fetch, requests } = stubFetch({
      "GET /v1/auth/session": [[200, { session: { id: "s", provider, interactive: true } }]],
      "GET /v1/auth/link": links,
      "GET /v1/auth/providers": [PROVIDERS],
    });

    render(
      <SessionGate options={{ baseUrl: "", fetch }} navigate={vi.fn()}>
        <Confirmable action="ACTION_KIND_BRANCH_PROTECTION" />
      </SessionGate>,
    );

    await waitFor(() => {
      expect(routesOf(requests).filter((route) => route === "GET /v1/auth/link")).toHaveLength(2);
    });
    await new Promise((resolve) => setTimeout(resolve, 20));
    expect(screen.queryByRole("button", { name: "Sign in again" })).toBeNull();
    expect(screen.queryByRole("button", { name: "Confirm on the host" })).toBeNull();
    expect(requests.filter((request) => request.method === "POST")).toHaveLength(0);
  },
);

test("a refused BeginHostConfirm shows an alert", async () => {
  const { fetch } = stubFetch({
    "GET /v1/auth/session": [[200, { session: { id: "s", provider: "ci" } }]],
    "GET /v1/auth/link": [UNLINKED],
    "GET /v1/auth/providers": [PROVIDERS],
    "POST /v1/auth/host-confirmations": [[403, { code: 7, message: "refused here" }]],
  });

  render(
    <SessionGate options={{ baseUrl: "", fetch }} navigate={vi.fn()}>
      <Confirmable />
    </SessionGate>,
  );
  fireEvent.click(await screen.findByRole("button", { name: "Confirm on the host" }));

  expect((await screen.findByRole("alert")).textContent).toBe("refused here");
  expect(screen.queryByText(/^mintswarm-server confirm/)).toBeNull();
});

test.each([
  ["a provider ListProviders does not list", "gone", [PROVIDERS]],
  ["a failed ListProviders read", "github", [[500, { code: 13, message: "broken" }]]],
] satisfies [string, string, Reply[]][])(
  "%s gives the host arm",
  async (_, provider, providers) => {
    const { fetch } = stubFetch({
      "GET /v1/auth/session": [[200, { session: { id: "s", provider, interactive: true } }]],
      "GET /v1/auth/link": [LINKED],
      "GET /v1/auth/providers": providers,
    });

    render(
      <SessionGate options={{ baseUrl: "", fetch }} navigate={vi.fn()}>
        <Confirmable />
      </SessionGate>,
    );

    expect(await screen.findByRole("button", { name: "Confirm on the host" })).toBeDefined();
    expect(screen.queryByRole("button", { name: "Sign in again" })).toBeNull();
  },
);

test("an UNAUTHENTICATED BeginHostConfirm leads to the login page", async () => {
  const { fetch } = stubFetch({
    "GET /v1/auth/session": [[200, { session: { id: "s", provider: "ci" } }]],
    "GET /v1/auth/link": [UNLINKED],
    "GET /v1/auth/providers": [PROVIDERS],
    "POST /v1/auth/host-confirmations": [[401, { code: 16, message: "no session" }]],
  });

  render(
    <SessionGate options={{ baseUrl: "", fetch }} navigate={vi.fn()}>
      <Confirmable />
    </SessionGate>,
  );
  fireEvent.click(await screen.findByRole("button", { name: "Confirm on the host" }));

  expect(await screen.findByRole("button", { name: "GitHub" })).toBeDefined();
  expect(screen.queryByRole("button", { name: "Confirm on the host" })).toBeNull();
});
