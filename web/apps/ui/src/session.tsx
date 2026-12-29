import {
  type AuthClient,
  type ClientOptions,
  createAuthClient,
  type DevicePending,
  isUnauthenticated,
  type LinkJson,
  type ProviderJson,
  type SessionJson,
} from "@mintswarm/api";
import { createContext, type ReactNode, useContext, useEffect, useMemo, useState } from "react";
import { DeviceLoginPage, LoginPage, type Navigate } from "./login";
import { returnTo } from "./return-to";

/** The gate's state; it lives only in React state, never in storage. */
type GateState =
  | { readonly kind: "loading" }
  | { readonly kind: "signed_in"; readonly session: SessionJson; readonly link?: LinkJson }
  | { readonly kind: "device"; readonly challenge: DevicePending }
  | { readonly kind: "login"; readonly providers: readonly ProviderJson[] }
  | { readonly kind: "open" }
  | { readonly kind: "failed"; readonly message: string };

/** Where a run of the gate begins: at `GetSession`, or straight at the login page. */
interface Entry {
  readonly from: "start" | "login";
}

/** What the gate gives its children. */
export interface SessionContextValue {
  /** Passes an error a call met; an UNAUTHENTICATED one sends the user to the login page. */
  readonly report: (error: unknown) => void;
}

const SessionContext = createContext<SessionContextValue>({ report: () => undefined });

/** The gate's context: children report the errors their calls meet through it. */
export function useSession(): SessionContextValue {
  return useContext(SessionContext);
}

/** The message of `error`. */
function messageOf(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

/**
 * Runs the gate from `entry` until it settles, giving each state to `set`. Polls the device
 * fallback again after its interval while it is pending. `live` turns false once the run is
 * replaced, and it then sets nothing more.
 */
async function run(
  auth: AuthClient,
  entry: Entry,
  set: (state: GateState) => void,
  live: () => boolean,
  wait: (seconds: number) => Promise<void>,
): Promise<void> {
  const toLogin = async () => {
    const providers = (await auth.listProviders()).providers ?? [];
    if (live()) {
      set(providers.length === 0 ? { kind: "open" } : { kind: "login", providers });
    }
  };
  const start = async (): Promise<void> => {
    try {
      const { session } = await auth.getSession();
      const { link } = await auth.getLink();
      if (live()) {
        set({ kind: "signed_in", session: session ?? {}, ...(link === undefined ? {} : { link }) });
      }
    } catch (error) {
      if (!isUnauthenticated(error)) {
        throw error;
      }
      await poll();
    }
  };
  const poll = async (): Promise<void> => {
    // A refused poll, such as PRE_SESSION_INVALID without a pending device login, leads to the
    // login page.
    const answer = await auth.pollDevice().catch(() => undefined);
    if (answer === undefined) {
      await toLogin();
      return;
    }
    if (!live()) {
      return;
    }
    if (answer.state === "signed_in") {
      await start();
      return;
    }
    set({ kind: "device", challenge: answer });
    await wait(answer.intervalSeconds);
    if (live()) {
      await poll();
    }
  };
  try {
    await (entry.from === "start" ? start() : toLogin());
  } catch (error) {
    if (live()) {
      set({ kind: "failed", message: messageOf(error) });
    }
  }
}

export interface SessionGateProps {
  readonly options: ClientOptions;
  readonly navigate?: Navigate;
  readonly children?: ReactNode;
}

/**
 * Gates the UI on the caller's session. It asks `GetSession` first; without a session it polls
 * the web device fallback once, then shows the login page, or opens the read-only view when the
 * plane serves no login provider. A signed-in person without an active GitHub link gets the
 * read-only notice. A child reporting an UNAUTHENTICATED error sends the user to the login page.
 */
export function SessionGate({ options, navigate, children }: SessionGateProps) {
  const auth = useMemo(() => createAuthClient(options), [options]);
  const [state, setState] = useState<GateState>({ kind: "loading" });
  const [entry, setEntry] = useState<Entry>({ from: "start" });

  useEffect(() => {
    let live = true;
    const timers = new Set<ReturnType<typeof setTimeout>>();
    const wait = (seconds: number) =>
      new Promise<void>((resolve) => {
        const timer = setTimeout(() => {
          timers.delete(timer);
          resolve();
        }, seconds * 1000);
        timers.add(timer);
      });
    void run(auth, entry, setState, () => live, wait);
    return () => {
      live = false;
      for (const timer of timers) {
        clearTimeout(timer);
      }
    };
  }, [auth, entry]);

  const context = useMemo<SessionContextValue>(
    () => ({
      report: (error) => {
        if (isUnauthenticated(error)) {
          setState({ kind: "loading" });
          setEntry({ from: "login" });
        }
      },
    }),
    [],
  );

  const logout = () => {
    auth.logout().then(
      () => {
        setState({ kind: "loading" });
        setEntry({ from: "start" });
      },
      (error: unknown) => {
        setState({ kind: "failed", message: messageOf(error) });
      },
    );
  };

  switch (state.kind) {
    case "loading":
      return <p>Loading…</p>;
    case "failed":
      return <p role="alert">{state.message}</p>;
    case "device":
      return <DeviceLoginPage challenge={state.challenge} />;
    case "login":
      return (
        <LoginPage
          auth={auth}
          returnTo={returnTo(window.location)}
          providers={state.providers}
          {...(navigate === undefined ? {} : { navigate })}
        />
      );
    case "open":
      return (
        <SessionContext.Provider value={context}>
          <p role="status">
            The plane serves no login provider: the interface is read-only, without a sign-in.
          </p>
          {children}
        </SessionContext.Provider>
      );
    case "signed_in": {
      const linked = state.link?.state === "LINK_STATE_ACTIVE" ? state.link.login : undefined;
      return (
        <SessionContext.Provider value={context}>
          <header>
            {linked === undefined ? (
              <>
                <p>Signed in with {state.session.provider}.</p>
                <p role="status">Without a GitHub link the interface is read-only.</p>
              </>
            ) : (
              <p>Signed in as {linked} on GitHub.</p>
            )}
            <button type="button" onClick={logout}>
              Log out
            </button>
          </header>
          {children}
        </SessionContext.Provider>
      );
    }
  }
}
