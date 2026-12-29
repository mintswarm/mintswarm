import { cleanup, render, screen, waitFor } from "@testing-library/react";
import { afterEach, expect, test } from "vitest";
import { App } from "./app";

afterEach(cleanup);

test("renders the mintswarm heading and asks for the session first", async () => {
  const requests: Request[] = [];
  const fetch: typeof globalThis.fetch = (input, init) => {
    requests.push(
      new Request(new URL(input instanceof Request ? input.url : input, "http://ui.test"), init),
    );
    return Promise.resolve(new Response(JSON.stringify({ session: { provider: "github" } })));
  };

  render(<App options={{ baseUrl: "", fetch, clientName: "web" }} />);

  expect(screen.getByRole("heading", { level: 1 }).textContent).toBe("mintswarm");
  await waitFor(() => {
    expect(requests.length).toBeGreaterThan(0);
  });
  expect(requests[0]?.method).toBe("GET");
  expect(new URL(requests[0]?.url ?? "").pathname).toBe("/v1/auth/session");
});
