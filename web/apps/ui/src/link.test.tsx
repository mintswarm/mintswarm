import { createAuthClient, type ProviderJson } from "@mintswarm/api";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import type { ReactNode } from "react";
import { afterEach, beforeEach, expect, test, vi } from "vitest";
import { LinkAgainPrompt, LinkEntry, linkProvider, linkStarter, LinkStartContext } from "./link";

const GITHUB: ProviderJson = { id: "github", kind: "PROVIDER_KIND_GITHUB" };
const GITHUB_ENTERPRISE: ProviderJson = { id: "ghe", kind: "PROVIDER_KIND_GITHUB" };
const TOKEN: ProviderJson = { id: "token", kind: "PROVIDER_KIND_TOKEN" };

beforeEach(() => {
  history.replaceState(null, "", "/");
});

afterEach(cleanup);

test("linkProvider prefers the session's own github provider", () => {
  expect(linkProvider("ghe", [TOKEN, GITHUB, GITHUB_ENTERPRISE])).toBe("ghe");
});

test("linkProvider takes the first github provider for a session on another kind", () => {
  expect(linkProvider("token", [TOKEN, GITHUB, GITHUB_ENTERPRISE])).toBe("github");
});

test("linkProvider is undefined without a github provider", () => {
  expect(linkProvider("token", [TOKEN])).toBeUndefined();
  expect(linkProvider(undefined, [])).toBeUndefined();
});

/** Renders `children` inside a link start for the `github` provider, and its `navigate`. */
function renderLinked(children: ReactNode) {
  const navigate = vi.fn();
  const start = linkStarter(createAuthClient({ baseUrl: "" }), "github", navigate);
  render(<LinkStartContext.Provider value={start}>{children}</LinkStartContext.Provider>);
  return navigate;
}

test("the entry starts the link with the current path, query and hash as return_to", () => {
  const navigate = renderLinked(<LinkEntry />);
  window.history.pushState({}, "", "/items/7?tab=a#c");

  fireEvent.click(screen.getByRole("button", { name: "Link GitHub" }));

  expect(navigate).toHaveBeenCalledExactlyOnceWith(
    "/auth/github/start?provider=github&return_to=%2Fitems%2F7%3Ftab%3Da%23c&purpose=link",
  );
});

test("a location the edge would refuse returns to the root", () => {
  const navigate = renderLinked(<LinkAgainPrompt />);
  window.history.pushState({}, "", "/a:b");

  fireEvent.click(screen.getByRole("button", { name: "Link GitHub again" }));

  expect(navigate).toHaveBeenCalledExactlyOnceWith(
    "/auth/github/start?provider=github&return_to=%2F&purpose=link",
  );
});

test("the entry and the prompt render nothing without a link start", () => {
  const { container } = render(
    <>
      <LinkEntry />
      <LinkAgainPrompt />
    </>,
  );

  expect(container.innerHTML).toBe("");
});
