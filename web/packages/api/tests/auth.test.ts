import { describe, expect, it } from "vitest";
import {
  ControlApiError,
  createAuthClient,
  CSRF_HEADER,
  isConfirmRefusal,
  isUnauthenticated,
} from "../src/index";
import { WatchStreamError } from "../src/watch";

/** A `fetch` that answers each request with the next of `replies`, and the requests it got. */
function stubFetch(...replies: readonly (readonly [number, string])[]) {
  const requests: Request[] = [];
  const fetch: typeof globalThis.fetch = (input, init) => {
    requests.push(new Request(input, init));
    const [status, body] = replies[requests.length - 1] ?? [200, "{}"];
    return Promise.resolve(new Response(body, { status }));
  };
  return { fetch, requests };
}

const baseUrl = "http://plane.test";

describe("createAuthClient", () => {
  it("reads the providers, the session and the link with GETs that carry no CSRF header", async () => {
    const providers = { providers: [{ id: "github", kind: "PROVIDER_KIND_GITHUB" }] };
    const { fetch, requests } = stubFetch(
      [200, JSON.stringify(providers)],
      [200, JSON.stringify({ session: { id: "s" } })],
      [200, JSON.stringify({ link: { state: "LINK_STATE_ACTIVE", login: "octocat" } })],
    );
    const auth = createAuthClient({ baseUrl, fetch, clientName: "web" });

    expect(await auth.listProviders()).toEqual(providers);
    expect((await auth.getSession()).session?.id).toBe("s");
    expect((await auth.getLink()).link?.login).toBe("octocat");

    expect(requests.map((request) => `${request.method} ${request.url}`)).toEqual([
      `GET ${baseUrl}/v1/auth/providers`,
      `GET ${baseUrl}/v1/auth/session`,
      `GET ${baseUrl}/v1/auth/link`,
    ]);
    for (const request of requests) {
      expect(request.headers.has(CSRF_HEADER)).toBe(false);
      expect(request.headers.has("authorization")).toBe(false);
      expect(request.headers.get("x-mintswarm-client")).toBe("web");
      expect(request.credentials).toBe("include");
    }
  });

  it("polls the device fallback and logs out with POSTs that carry the CSRF header", async () => {
    const pending = {
      state: "pending",
      userCode: "ABCD-1234",
      verificationUri: "https://github.com/login/device",
      intervalSeconds: 5,
      expiresInSeconds: 900,
    };
    const { fetch, requests } = stubFetch(
      [200, JSON.stringify(pending)],
      [200, JSON.stringify({ state: "signed_in" })],
      [200, "{}"],
    );
    const auth = createAuthClient({ baseUrl, fetch, clientName: "web" });

    expect(await auth.pollDevice()).toEqual(pending);
    expect(await auth.pollDevice()).toEqual({ state: "signed_in" });
    await auth.logout();

    expect(requests.map((request) => `${request.method} ${request.url}`)).toEqual([
      `POST ${baseUrl}/auth/github/device/poll`,
      `POST ${baseUrl}/auth/github/device/poll`,
      `POST ${baseUrl}/auth/logout`,
    ]);
    for (const request of requests) {
      expect(request.headers.get(CSRF_HEADER)).toBe("1");
      expect(request.headers.has("authorization")).toBe(false);
      expect(request.headers.has("x-mintswarm-client")).toBe(false);
      expect(request.credentials).toBe("include");
    }
  });

  it("throws a ControlApiError with the reason of a refused poll", async () => {
    const refused = {
      code: 7,
      message: "no pre-session",
      details: [
        { "@type": "type.googleapis.com/google.rpc.ErrorInfo", reason: "PRE_SESSION_INVALID" },
      ],
    };
    const { fetch } = stubFetch([403, JSON.stringify(refused)]);

    const error = await createAuthClient({ baseUrl, fetch })
      .pollDevice()
      .catch((caught: unknown) => caught);

    expect(error).toBeInstanceOf(ControlApiError);
    expect(error).toMatchObject({ status: 403, code: 7, reason: "PRE_SESSION_INVALID" });
  });

  it("encodes the provider and the return path as one query value each", () => {
    const auth = createAuthClient({ baseUrl });

    expect(auth.startUrl("github", "/items?state=open#top")).toBe(
      `${baseUrl}/auth/github/start?provider=github&return_to=%2Fitems%3Fstate%3Dopen%23top`,
    );
    expect(createAuthClient({ baseUrl: "" }).startUrl("a b", "/")).toBe(
      "/auth/github/start?provider=a%20b&return_to=%2F",
    );
  });

  it("encodes the oidc start route's query as the github one's", () => {
    const auth = createAuthClient({ baseUrl });

    expect(auth.oidcStartUrl("sso", "/items?state=open#top")).toBe(
      `${baseUrl}/auth/oidc/start?provider=sso&return_to=%2Fitems%3Fstate%3Dopen%23top`,
    );
    expect(createAuthClient({ baseUrl: "" }).oidcStartUrl("a b", "/")).toBe(
      "/auth/oidc/start?provider=a%20b&return_to=%2F",
    );
  });

  it("encodes the proxy start route's query as the github one's", () => {
    const auth = createAuthClient({ baseUrl });

    expect(auth.proxyStartUrl("proxy", "/items?state=open#top")).toBe(
      `${baseUrl}/auth/proxy/start?provider=proxy&return_to=%2Fitems%3Fstate%3Dopen%23top`,
    );
    expect(createAuthClient({ baseUrl: "" }).proxyStartUrl("a b", "/")).toBe(
      "/auth/proxy/start?provider=a%20b&return_to=%2F",
    );
  });

  it("appends the purpose when it is given", () => {
    const auth = createAuthClient({ baseUrl });

    expect(auth.startUrl("github", "/items?x=1", "link")).toBe(
      `${baseUrl}/auth/github/start?provider=github&return_to=%2Fitems%3Fx%3D1&purpose=link`,
    );
    expect(auth.startUrl("github", "/", "fresh_sign_in")).toBe(
      `${baseUrl}/auth/github/start?provider=github&return_to=%2F&purpose=fresh_sign_in`,
    );
    expect(auth.oidcStartUrl("sso", "/items?x=1", "fresh_sign_in")).toBe(
      `${baseUrl}/auth/oidc/start?provider=sso&return_to=%2Fitems%3Fx%3D1&purpose=fresh_sign_in`,
    );
    expect(auth.oidcStartUrl("sso", "/", "login")).toBe(
      `${baseUrl}/auth/oidc/start?provider=sso&return_to=%2F&purpose=login`,
    );
  });

  it("begins a host confirmation with a JSON POST to the API listener", async () => {
    const answer = { code: "XKCD-1234", expiresAt: "2026-12-31T12:05:00Z" };
    const { fetch, requests } = stubFetch([200, JSON.stringify(answer)]);
    const auth = createAuthClient({ baseUrl, fetch, clientName: "web" });

    expect(await auth.beginHostConfirm("ACTION_KIND_ACCEPT_OWNERS")).toEqual(answer);

    const [request] = requests;
    expect(requests.map((sent) => `${sent.method} ${sent.url}`)).toEqual([
      `POST ${baseUrl}/v1/auth/host-confirmations`,
    ]);
    expect(await request?.text()).toBe('{"purpose":"ACTION_KIND_ACCEPT_OWNERS"}');
    expect(request?.headers.get("content-type")).toBe("application/json");
    expect(request?.headers.get(CSRF_HEADER)).toBe("1");
    expect(request?.headers.get("x-mintswarm-client")).toBe("web");
    expect(request?.credentials).toBe("include");
  });

  it("reads a repository's accepted state with a GET that carries no CSRF header", async () => {
    const answer = {
      policy: { changes: "OWNERSHIP_CHANGES_GITHUB" },
      branches: [{ branch: "ACCEPTED_BRANCH_DEFAULT", branchName: "master" }],
    };
    const { fetch, requests } = stubFetch([200, JSON.stringify(answer)]);
    const auth = createAuthClient({ baseUrl, fetch, clientName: "web" });

    expect(await auth.getAcceptedState("acme/widgets")).toEqual(answer);

    const [request] = requests;
    expect(requests.map((sent) => `${sent.method} ${sent.url}`)).toEqual([
      `GET ${baseUrl}/v1/auth/accepted-state?repository=acme%2Fwidgets`,
    ]);
    expect(request?.headers.has(CSRF_HEADER)).toBe(false);
    expect(request?.headers.get("x-mintswarm-client")).toBe("web");
  });

  it("accepts owners with a JSON POST of the repository, branch and commit", async () => {
    const { fetch, requests } = stubFetch([200, "{}"]);
    const auth = createAuthClient({ baseUrl, fetch, clientName: "web" });

    await auth.acceptOwners({
      repository: "acme/widgets",
      branch: "ACCEPTED_BRANCH_SETTINGS",
      commit: "abc123",
    });

    const [request] = requests;
    expect(requests.map((sent) => `${sent.method} ${sent.url}`)).toEqual([
      `POST ${baseUrl}/v1/auth/accepted-state/accept`,
    ]);
    expect(JSON.parse((await request?.text()) ?? "")).toEqual({
      repository: "acme/widgets",
      branch: "ACCEPTED_BRANCH_SETTINGS",
      commit: "abc123",
    });
    expect(request?.headers.get(CSRF_HEADER)).toBe("1");
    expect(request?.headers.get("x-mintswarm-client")).toBe("web");
  });
});

describe("isConfirmRefusal", () => {
  const refusal = (code: number, state: string | undefined) =>
    new ControlApiError(403, { code, message: undefined, reason: "ACTION_REFUSED", state });

  it("is true for PERMISSION_DENIED with the state confirm", () => {
    expect(isConfirmRefusal(refusal(7, "confirm"))).toBe(true);
  });

  it("is false for a PERMISSION_DENIED without the state, other codes and other errors", () => {
    expect(isConfirmRefusal(refusal(7, undefined))).toBe(false);
    expect(isConfirmRefusal(refusal(9, "confirm"))).toBe(false);
    expect(isConfirmRefusal(new Error("confirm"))).toBe(false);
  });
});

describe("isUnauthenticated", () => {
  const status = (code: number | undefined) => ({ code, message: undefined, reason: undefined });

  it("is true for code 16 from the API or the watch, and for a bare 401", () => {
    expect(isUnauthenticated(new ControlApiError(401, status(16)))).toBe(true);
    expect(isUnauthenticated(new WatchStreamError(status(16)))).toBe(true);
    expect(isUnauthenticated(new ControlApiError(401, status(undefined)))).toBe(true);
  });

  it("is false for other codes and other errors", () => {
    expect(isUnauthenticated(new ControlApiError(403, status(7)))).toBe(false);
    expect(isUnauthenticated(new ControlApiError(401, status(7)))).toBe(false);
    expect(isUnauthenticated(new ControlApiError(500, status(undefined)))).toBe(false);
    expect(isUnauthenticated(new WatchStreamError(status(14)))).toBe(false);
    expect(isUnauthenticated(new Error("offline"))).toBe(false);
  });
});
