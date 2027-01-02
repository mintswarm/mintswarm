import { createAuthClient } from "@mintswarm/api";
import { cleanup, fireEvent, render, screen } from "@testing-library/react";
import { afterEach, expect, test, vi } from "vitest";
import { DeviceLoginPage, LoginPage } from "./login";

afterEach(cleanup);

const providers = {
  providers: [
    { id: "github", displayName: "GitHub", kind: "PROVIDER_KIND_GITHUB" },
    { id: "sso", displayName: "Acme SSO", kind: "PROVIDER_KIND_OIDC" },
    { id: "proxy", displayName: "Company proxy", kind: "PROVIDER_KIND_PROXY" },
    { id: "ops-token", displayName: "Ops token", kind: "PROVIDER_KIND_TOKEN" },
  ],
};

/** An auth client whose `fetch` answers every request with `status` and `body`. */
function authAnswering(status: number, body: unknown) {
  const fetch: typeof globalThis.fetch = () =>
    Promise.resolve(new Response(JSON.stringify(body), { status }));
  return createAuthClient({ baseUrl: "", fetch });
}

test("lists every provider ListProviders returns, by display name", async () => {
  render(<LoginPage auth={authAnswering(200, providers)} returnTo="/" navigate={vi.fn()} />);

  expect(await screen.findByRole("button", { name: "GitHub" })).toBeDefined();
  expect(screen.getByText(/Ops token/)).toBeDefined();
});

test("a github provider navigates to the start route with the return path", async () => {
  const navigate = vi.fn();
  render(
    <LoginPage
      auth={authAnswering(200, providers)}
      returnTo="/items?state=open#top"
      navigate={navigate}
    />,
  );

  fireEvent.click(await screen.findByRole("button", { name: "GitHub" }));

  expect(navigate).toHaveBeenCalledExactlyOnceWith(
    "/auth/github/start?provider=github&return_to=%2Fitems%3Fstate%3Dopen%23top",
  );
});

test("an oidc provider navigates to the oidc start route with the return path", async () => {
  const navigate = vi.fn();
  render(
    <LoginPage
      auth={authAnswering(200, providers)}
      returnTo="/items?state=open#top"
      navigate={navigate}
    />,
  );

  fireEvent.click(await screen.findByRole("button", { name: "Acme SSO" }));

  expect(navigate).toHaveBeenCalledExactlyOnceWith(
    "/auth/oidc/start?provider=sso&return_to=%2Fitems%3Fstate%3Dopen%23top",
  );
});

test("a proxy provider navigates to the proxy start route with the return path", async () => {
  const navigate = vi.fn();
  render(
    <LoginPage
      auth={authAnswering(200, providers)}
      returnTo="/items?state=open#top"
      navigate={navigate}
    />,
  );

  const button = await screen.findByRole("button", { name: "Company proxy" });
  expect(button.closest("li")?.textContent).not.toContain("mintswarm login");
  fireEvent.click(button);

  expect(navigate).toHaveBeenCalledExactlyOnceWith(
    "/auth/proxy/start?provider=proxy&return_to=%2Fitems%3Fstate%3Dopen%23top",
  );
});

test("a token provider has no button and names the CLI command", async () => {
  render(<LoginPage auth={authAnswering(200, providers)} returnTo="/" navigate={vi.fn()} />);

  const entry = await screen.findByText(/Ops token/);
  expect(entry.closest("li")?.querySelector("button")).toBeNull();
  expect(entry.closest("li")?.textContent).toContain("mintswarm login --provider ops-token");
  expect(screen.getAllByRole("button")).toHaveLength(3);
});

test("a failed read shows the error's message", async () => {
  const auth = authAnswering(503, { code: 14, message: "the plane is starting" });
  render(<LoginPage auth={auth} returnTo="/" navigate={vi.fn()} />);

  expect((await screen.findByRole("alert")).textContent).toBe("the plane is starting");
});

test("the device page shows the user code and links the verification URI", () => {
  render(
    <DeviceLoginPage
      challenge={{
        state: "pending",
        userCode: "ABCD-1234",
        verificationUri: "https://github.com/login/device",
        intervalSeconds: 5,
        expiresInSeconds: 900,
      }}
    />,
  );

  expect(screen.getByText("ABCD-1234")).toBeDefined();
  expect(screen.getByRole("link").getAttribute("href")).toBe("https://github.com/login/device");
});
