import { describe, expect, it } from "vitest";
import { ControlApiError, createAuthClient, CSRF_HEADER, isUnauthenticated } from "../src/index";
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

  it("appends the purpose when it is given", () => {
    const auth = createAuthClient({ baseUrl });

    expect(auth.startUrl("github", "/items?x=1", "link")).toBe(
      `${baseUrl}/auth/github/start?provider=github&return_to=%2Fitems%3Fx%3D1&purpose=link`,
    );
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
