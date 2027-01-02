import type { AuthClient, DevicePending, ProviderJson } from "@mintswarm/api";
import { useEffect, useState } from "react";

/** Sends the browser to `url`. */
export type Navigate = (url: string) => void;

/** The browser's own navigation. */
export const assignLocation: Navigate = (url) => {
  window.location.assign(url);
};

/** What the login page shows of the providers: still loading, read, or failed. */
type Providers =
  | { readonly state: "loading" }
  | { readonly state: "read"; readonly providers: readonly ProviderJson[] }
  | { readonly state: "failed"; readonly message: string };

export interface LoginPageProps {
  readonly auth: AuthClient;
  /** Where the sign-in returns, already checked against the edge's rules. */
  readonly returnTo: string;
  readonly navigate?: Navigate;
  /** The providers already read; the page reads them with `ListProviders` when absent. */
  readonly providers?: readonly ProviderJson[];
}

/**
 * The login page: every provider `ListProviders` returns, by its display name. A github provider
 * signs in at the edge's start route, an oidc provider at the oidc start route and a proxy
 * provider at the proxy start route; any other kind signs in from the CLI.
 */
export function LoginPage({
  auth,
  returnTo,
  navigate = assignLocation,
  providers,
}: LoginPageProps) {
  const [read, setRead] = useState<Providers>(
    providers === undefined ? { state: "loading" } : { state: "read", providers },
  );
  useEffect(() => {
    if (providers !== undefined) {
      return;
    }
    let live = true;
    auth.listProviders().then(
      (response) => {
        if (live) {
          setRead({ state: "read", providers: response.providers ?? [] });
        }
      },
      (error: unknown) => {
        if (live) {
          setRead({
            state: "failed",
            message: error instanceof Error ? error.message : String(error),
          });
        }
      },
    );
    return () => {
      live = false;
    };
  }, [auth, providers]);

  if (read.state === "loading") {
    return <p>Loading the login providers…</p>;
  }
  if (read.state === "failed") {
    return <p role="alert">{read.message}</p>;
  }
  return (
    <section aria-label="Sign in">
      <h2>Sign in</h2>
      <ul>
        {read.providers.map((provider) => {
          const id = provider.id ?? "";
          const name = provider.displayName ?? id;
          const start =
            provider.kind === "PROVIDER_KIND_GITHUB"
              ? auth.startUrl.bind(auth)
              : provider.kind === "PROVIDER_KIND_OIDC"
                ? auth.oidcStartUrl.bind(auth)
                : provider.kind === "PROVIDER_KIND_PROXY"
                  ? auth.proxyStartUrl.bind(auth)
                  : undefined;
          return (
            <li key={id}>
              {start !== undefined ? (
                <button
                  type="button"
                  onClick={() => {
                    navigate(start(id, returnTo));
                  }}
                >
                  {name}
                </button>
              ) : (
                <>
                  {name}: signs in from the CLI, with <code>mintswarm login --provider {id}</code>
                </>
              )}
            </li>
          );
        })}
      </ul>
    </section>
  );
}

/** The web device fallback: the code to enter at GitHub, while the gate polls. */
export function DeviceLoginPage({ challenge }: { readonly challenge: DevicePending }) {
  return (
    <section aria-label="Sign in at GitHub">
      <h2>Sign in at GitHub</h2>
      <p>
        Enter the code <code>{challenge.userCode}</code> at{" "}
        <a href={challenge.verificationUri}>{challenge.verificationUri}</a>.
      </p>
    </section>
  );
}
