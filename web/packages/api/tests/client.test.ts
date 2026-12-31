import { readFileSync } from "node:fs";
import { describe, expect, expectTypeOf, it } from "vitest";
import { CSRF_HEADER, openRequest, readStatus } from "../src/client";
import { ControlApiError, createClient } from "../src/index";

interface Document {
  readonly paths: Readonly<
    Record<string, Readonly<Record<string, { operationId: string; tags?: readonly string[] }>>>
  >;
}

const document = JSON.parse(
  readFileSync(
    new URL("../../../../api/openapi/mintswarm.control.v1.openapi.json", import.meta.url),
    "utf8",
  ),
) as Document;

/** A `fetch` that always gives `status` and `body`, and the requests it got. */
function stubFetch(status: number, body: string) {
  const requests: Request[] = [];
  const fetch: typeof globalThis.fetch = (input, init) => {
    requests.push(new Request(input, init));
    return Promise.resolve(new Response(body, { status }));
  };
  return { fetch, requests };
}

/** What `promise` rejects with. */
async function rejection(promise: Promise<unknown>): Promise<unknown> {
  return promise.then(
    () => {
      throw new Error("the promise resolved");
    },
    (error: unknown) => error,
  );
}

const baseUrl = "http://plane.test";

describe("createClient", () => {
  it("has one function for each ObserveService operation of the committed document", () => {
    const names = Object.values(document.paths)
      .flatMap((verbs) => Object.values(verbs))
      .filter(({ tags }) => tags?.includes("ObserveService"))
      .map(({ operationId }) => operationId.replace("ObserveService.", ""))
      .map((name) => `${name.charAt(0).toLowerCase()}${name.slice(1)}`);

    expect(names).toHaveLength(12);
    expect(Object.keys(createClient({ baseUrl })).sort()).toEqual(names.sort());
  });

  it("reads typed items through listItems", async () => {
    const body = { items: [{ number: "42", title: { value: "An item" } }], nextPageToken: "next" };
    const { fetch, requests } = stubFetch(200, JSON.stringify(body));
    const client = createClient({ baseUrl, fetch, clientName: "ui" });

    const page = await client.listItems({ project: "p", states: ["a", "b"], page_size: 10 });

    expect(requests).toHaveLength(1);
    expect(requests[0]?.method).toBe("GET");
    expect(requests[0]?.url).toBe(`${baseUrl}/v1/projects/p/items?states=a&states=b&page_size=10`);
    expect(requests[0]?.headers.get("accept")).toBe("application/json");
    expect(requests[0]?.headers.get("x-mintswarm-client")).toBe("ui");

    const item = page.items?.[0];
    expect(item?.number).toBe("42");
    expect(page.nextPageToken).toBe("next");
    expectTypeOf<NonNullable<typeof item>["number"]>().toEqualTypeOf<string | undefined>();
    expectTypeOf(page.nextPageToken).toEqualTypeOf<string | undefined>();
  });

  it("escapes path parameters, and leaves out unset query parameters and the client name", async () => {
    const { fetch, requests } = stubFetch(200, "{}");

    await createClient({ baseUrl, fetch }).getItem({ project: "a/b c", number: "7" });

    expect(requests[0]?.url).toBe(`${baseUrl}/v1/projects/a%2Fb%20c/items/7`);
    expect(requests[0]?.headers.has("x-mintswarm-client")).toBe(false);
  });

  it("throws a ControlApiError with the reason of a Status body", async () => {
    const { fetch } = stubFetch(
      404,
      JSON.stringify({
        code: 5,
        message: "no such item",
        details: [
          { "@type": "type.googleapis.com/google.rpc.Help" },
          {
            "@type": "type.googleapis.com/google.rpc.ErrorInfo",
            domain: "mintswarm.dev",
            reason: "ITEM_NOT_FOUND",
          },
        ],
      }),
    );

    const error = await rejection(
      createClient({ baseUrl, fetch }).getItem({ project: "p", number: "7" }),
    );

    expect(error).toBeInstanceOf(ControlApiError);
    expect(error).toMatchObject({
      status: 404,
      code: 5,
      message: "no such item",
      reason: "ITEM_NOT_FOUND",
    });
  });

  it("throws a ControlApiError with the HTTP status alone when the body is no Status", async () => {
    const { fetch } = stubFetch(502, "<html>bad gateway</html>");

    const error = await rejection(createClient({ baseUrl, fetch }).listProjects({}));

    expect(error).toBeInstanceOf(ControlApiError);
    expect(error).toMatchObject({ status: 502, code: undefined, reason: undefined });
  });
});

describe("openRequest", () => {
  it("sends a generated read with credentials, and with no CSRF or authorization header", async () => {
    const { fetch, requests } = stubFetch(200, "{}");

    await createClient({ baseUrl, fetch }).listProjects({});

    expect(requests).toHaveLength(1);
    expect(requests[0]?.credentials).toBe("include");
    expect(requests[0]?.headers.has(CSRF_HEADER)).toBe(false);
    expect(requests[0]?.headers.has("authorization")).toBe(false);
  });

  it.each(["POST", "PUT", "PATCH", "DELETE"])(
    "sends the CSRF header and credentials with %s",
    async (method) => {
      const { fetch, requests } = stubFetch(200, "{}");

      await openRequest({ baseUrl, fetch }, { method, path: "/v1/x", accept: "application/json" });

      expect(requests[0]?.method).toBe(method);
      expect(requests[0]?.url).toBe(`${baseUrl}/v1/x`);
      expect(requests[0]?.headers.get(CSRF_HEADER)).toBe("1");
      expect(requests[0]?.credentials).toBe("include");
      expect(requests[0]?.headers.has("authorization")).toBe(false);
    },
  );

  it.each(["GET", "HEAD", "OPTIONS"])("sends no CSRF header with %s", async (method) => {
    const { fetch, requests } = stubFetch(200, "");

    await openRequest({ baseUrl, fetch }, { method, path: "/v1/x", accept: "application/json" });

    expect(requests[0]?.method).toBe(method);
    expect(requests[0]?.headers.has(CSRF_HEADER)).toBe(false);
    expect(requests[0]?.credentials).toBe("include");
  });

  it("sends a body as JSON with its content type and the CSRF header", async () => {
    const { fetch, requests } = stubFetch(200, "{}");

    await openRequest(
      { baseUrl, fetch, clientName: "web" },
      { method: "POST", path: "/v1/x", accept: "application/json", body: { purpose: "p" } },
    );

    expect(requests[0]?.headers.get("content-type")).toBe("application/json");
    expect(requests[0]?.headers.get(CSRF_HEADER)).toBe("1");
    expect(requests[0]?.headers.get("x-mintswarm-client")).toBe("web");
    expect(requests[0]?.headers.get("accept")).toBe("application/json");
    expect(requests[0]?.credentials).toBe("include");
    expect(await requests[0]?.text()).toBe('{"purpose":"p"}');
  });

  it("sends no content type and no body without a body", async () => {
    const { fetch, requests } = stubFetch(200, "{}");

    await openRequest(
      { baseUrl, fetch },
      { method: "POST", path: "/v1/x", accept: "application/json" },
    );

    expect(requests[0]?.headers.has("content-type")).toBe(false);
    expect(await requests[0]?.text()).toBe("");
  });
});

describe("readStatus", () => {
  it("reads the ErrorInfo metadata state", () => {
    const status = readStatus({
      code: 7,
      message: "needs a window",
      details: [
        {
          "@type": "type.googleapis.com/google.rpc.ErrorInfo",
          reason: "ACTION_REFUSED",
          domain: "mintswarm.dev",
          metadata: { state: "confirm" },
        },
      ],
    });

    expect(status).toEqual({
      code: 7,
      message: "needs a window",
      reason: "ACTION_REFUSED",
      state: "confirm",
    });
  });

  it.each([
    ["no metadata", { "@type": "type.googleapis.com/google.rpc.ErrorInfo", reason: "R" }],
    [
      "a state that is no string",
      { "@type": "type.googleapis.com/google.rpc.ErrorInfo", reason: "R", metadata: { state: 1 } },
    ],
  ])("leaves the state undefined for %s", (_, detail) => {
    expect(readStatus({ code: 7, details: [detail] }).state).toBeUndefined();
  });

  it("gives the refusal's state on the thrown ControlApiError", async () => {
    const refused = {
      code: 7,
      details: [
        {
          "@type": "type.googleapis.com/google.rpc.ErrorInfo",
          reason: "ACTION_REFUSED",
          metadata: { state: "confirm" },
        },
      ],
    };
    const { fetch } = stubFetch(403, JSON.stringify(refused));

    const error = await rejection(
      openRequest(
        { baseUrl, fetch },
        { method: "POST", path: "/v1/x", accept: "application/json" },
      ),
    );

    expect(error).toBeInstanceOf(ControlApiError);
    expect(error).toMatchObject({ code: 7, reason: "ACTION_REFUSED", state: "confirm" });
  });
});
