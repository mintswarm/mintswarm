import {
  type ActionAvailabilityJson,
  type AvailabilityStateJson,
  createAuthClient,
} from "@mintswarm/api";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, test, vi } from "vitest";
import { ActionControl } from "./action-control";
import { linkStarter, LinkStartContext } from "./link";

const URL_ON_GITHUB = "https://github.com/acme/widgets/pull/9/files";

afterEach(cleanup);

test("act renders the action, which calls onAct once", () => {
  const onAct = vi.fn();

  render(
    <ActionControl
      availability={{ action: "ACTION_KIND_COMMENT", state: "AVAILABILITY_STATE_ACT" }}
      label="Comment"
      onAct={onAct}
    />,
  );
  fireEvent.click(screen.getByRole("button", { name: "Comment" }));

  expect(onAct).toHaveBeenCalledOnce();
});

test("open_on_github renders a link to the given URL and no button", () => {
  render(
    <ActionControl
      availability={{
        action: "ACTION_KIND_REVIEW",
        state: "AVAILABILITY_STATE_OPEN_ON_GITHUB",
        url: URL_ON_GITHUB,
        reason: "AVAILABILITY_REASON_NO_LINK",
      }}
      label="Review"
      onAct={vi.fn()}
    />,
  );

  expect(screen.getByRole("link", { name: "Open on GitHub" }).getAttribute("href")).toBe(
    URL_ON_GITHUB,
  );
  expect(screen.queryByRole("button")).toBeNull();
});

test("act with sent shows the Sent status and no button", () => {
  render(
    <ActionControl
      availability={{ action: "ACTION_KIND_COMMENT", state: "AVAILABILITY_STATE_ACT" }}
      label="Comment"
      onAct={vi.fn()}
      sent
    />,
  );

  expect(screen.getByRole("status").textContent).toBe("Sent");
  expect(screen.queryByRole("button")).toBeNull();
});

test("open_on_github with sent shows the Sent status and no link", () => {
  render(
    <ActionControl
      availability={{
        action: "ACTION_KIND_REVIEW",
        state: "AVAILABILITY_STATE_OPEN_ON_GITHUB",
        url: URL_ON_GITHUB,
        reason: "AVAILABILITY_REASON_NO_LINK",
      }}
      label="Review"
      onAct={vi.fn()}
      sent
    />,
  );

  expect(screen.getByRole("status").textContent).toBe("Sent");
  expect(screen.queryByRole("link")).toBeNull();
});

test.each<[string, ActionAvailabilityJson | undefined]>([
  [
    "hidden",
    { state: "AVAILABILITY_STATE_HIDDEN", reason: "AVAILABILITY_REASON_INSUFFICIENT_ROLE" },
  ],
  ["unspecified", { state: "AVAILABILITY_STATE_UNSPECIFIED" }],
  ["an absent state", {}],
  ["an unknown state", { state: "AVAILABILITY_STATE_LATER" as AvailabilityStateJson }],
  ["an absent entry", undefined],
])("%s renders nothing", (_, availability) => {
  const { container } = render(
    <ActionControl availability={availability} label="Comment" onAct={vi.fn()} />,
  );

  expect(container.innerHTML).toBe("");
});

test.each([["javascript:alert(1)"], ["not a url"], ["data:text/html,<p>x</p>"]])(
  "open_on_github with %s renders no link",
  (url) => {
    const { container } = render(
      <ActionControl
        availability={{ state: "AVAILABILITY_STATE_OPEN_ON_GITHUB", url }}
        label="Comment"
        onAct={vi.fn()}
      />,
    );

    expect(container.innerHTML).toBe("");
  },
);

test("a link_broken reason shows a prompt that navigates to the edge start route", () => {
  const navigate = vi.fn();
  const start = linkStarter(createAuthClient({ baseUrl: "" }), "github", navigate);

  render(
    <LinkStartContext.Provider value={start}>
      <ActionControl
        availability={{
          state: "AVAILABILITY_STATE_OPEN_ON_GITHUB",
          url: URL_ON_GITHUB,
          reason: "AVAILABILITY_REASON_LINK_BROKEN",
        }}
        label="Comment"
        onAct={vi.fn()}
      />
    </LinkStartContext.Provider>,
  );
  fireEvent.click(screen.getByRole("button", { name: "Link GitHub again" }));

  expect(navigate).toHaveBeenCalledOnce();
  const target = new URL(String(navigate.mock.calls[0]?.[0]), "http://ui.test");
  expect(target.pathname).toBe("/auth/github/start");
  expect(target.searchParams.get("purpose")).toBe("link");
});

test("confirm renders nothing outside a confirm context", () => {
  const { container } = render(
    <ActionControl
      availability={{ action: "ACTION_KIND_ACCEPT_OWNERS", state: "AVAILABILITY_STATE_CONFIRM" }}
      label="Accept owners"
      onAct={vi.fn()}
    />,
  );

  expect(container.innerHTML).toBe("");
});
