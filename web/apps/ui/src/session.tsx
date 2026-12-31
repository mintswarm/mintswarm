import {
  type AdminWindowJson,
  type AuthClient,
  type ClientOptions,
  createAuthClient,
  type DevicePending,
  isUnauthenticated,
  type LinkJson,
  type ProviderJson,
  type SessionJson,
} from "@mintswarm/api";
import {
  createContext,
  type ReactNode,
  useCallback,
  useContext,
  useEffect,
  useMemo,
  useState,
} from "react";
import { AvailabilityProvider } from "./availability";
import { ConfirmContext, confirmer, Time } from "./confirm";
import { LinkEntry, linkProvider, linkStarter, LinkStartContext } from "./link";
import { assignLocation, DeviceLoginPage, LoginPage, type Navigate } from "./login";
import { returnTo } from "./return-to";

/** The gate's state; it lives only in React state, never in storage. */
type GateState =
  | { readonly kind: "loading" }
  | {
      readonly kind: "signed_in";
      readonly session: SessionJson;
      readonly link?: LinkJson;
      /** The provider a 'Link GitHub' entry starts at; unset where none is offered. */
      readonly linkProvider?: string;
    }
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
  /**
   * The signed-in session, replaced each time it is read again; `undefined` without a sign-in,
   * as in the read-only view.
   */
  readonly session?: SessionJson | undefined;
}

const SessionContext = createContext<SessionContextValue>({ report: () => undefined });

/** The gate's context: children report the errors their calls meet through it. */
export function useSession(): SessionContextValue {
  return useContext(SessionContext);
}

/** Whether the admin window is open and, when it is, the time it closes. */
function AdminWindowStatus({ adminWindow }: { readonly adminWindow: AdminWindowJson | undefined }) {
  if (adminWindow?.open !== true) {
    return <p>Admin window closed.</p>;
  }
  return adminWindow.closesAt === undefined ? (
    <p>Admin window open.</p>
  ) : (
    <p>
      Admin window open until <Time value={adminWindow.closesAt} />.
    </p>
  );
}

/** The message of `error`. */
function messageOf(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

/** What the gate knows of a session's GitHub link. */
interface LinkFacts {
  readonly link?: LinkJson;
  readonly linkProvider?: string;
}

/**
 * Reads the caller's GitHub link. An interactive session without an active link also reads the
 * providers, for the one a 'Link GitHub' entry starts at; a failed read offers no entry. The
 * start route refuses a link for any other session, so it gets no entry.
 */
async function readLink(auth: AuthClient, session: SessionJson): Promise<LinkFacts> {
  const { link } = await auth.getLink();
  const facts = link === undefined ? {} : { link };
  if (link?.state === "LINK_STATE_ACTIVE" || session.interactive !== true) {
    return facts;
  }
  const providers = await auth.listProviders().then(
    (response) => response.providers ?? [],
    () => [],
  );
  const provider = linkProvider(session.provider, providers);
  return provider === undefined ? facts : { ...facts, linkProvider: provider };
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
      const session = (await auth.getSession()).session ?? {};
      const facts = await readLink(auth, session);
      if (live()) {
        set({ kind: "signed_in", session, ...facts });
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
 * read-only notice, and an interactive session also the 'Link GitHub' entry. The signed-in header
 * shows the session's admin window, and children get the {@link ConfirmContext} that opens it.
 * A child reporting an UNAUTHENTICATED error sends the user to the login page. Children are inside
 * an {@link AvailabilityProvider}; its `link_changed` reads the link again.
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

  const signedIn = state.kind === "signed_in" ? state : undefined;
  const linkTarget = signedIn?.linkProvider;
  const linkStart = useMemo(
    () =>
      linkTarget === undefined
        ? undefined
        : linkStarter(auth, linkTarget, navigate ?? assignLocation),
    [auth, linkTarget, navigate],
  );
  const session = signedIn?.session;
  const signedInContext = useMemo<SessionContextValue>(
    () => ({ report: context.report, session }),
    [context, session],
  );
  const recheck = useCallback(() => {
    auth.getSession().then(
      (response) => {
        const reread = response.session ?? {};
        setState((current) =>
          current.kind === "signed_in" ? { ...current, session: reread } : current,
        );
      },
      (error: unknown) => {
        context.report(error);
      },
    );
  }, [auth, context]);
  const providerId = signedIn === undefined ? undefined : (session?.provider ?? "");
  const confirm = useMemo(
    () =>
      providerId === undefined
        ? undefined
        : confirmer(auth, providerId, navigate ?? assignLocation, recheck, context.report),
    [auth, providerId, navigate, recheck, context],
  );
  const onLinkChanged = useCallback(() => {
    if (session === undefined) {
      return;
    }
    readLink(auth, session).then(
      (facts) => {
        setState((current) =>
          current.kind === "signed_in" && current.session === session
            ? { kind: "signed_in", session, ...facts }
            : current,
        );
      },
      (error: unknown) => {
        context.report(error);
      },
    );
  }, [auth, session, context]);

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
          <AvailabilityProvider options={options} report={context.report}>
            {children}
          </AvailabilityProvider>
        </SessionContext.Provider>
      );
    case "signed_in": {
      const linked = state.link?.state === "LINK_STATE_ACTIVE" ? state.link.login : undefined;
      return (
        <SessionContext.Provider value={signedInContext}>
          <LinkStartContext.Provider value={linkStart}>
            <ConfirmContext.Provider value={confirm}>
              <header>
                {linked === undefined ? (
                  <>
                    <p>Signed in with {state.session.provider}.</p>
                    <p role="status">Without a GitHub link the interface is read-only.</p>
                    <LinkEntry />
                  </>
                ) : (
                  <p>Signed in as {linked} on GitHub.</p>
                )}
                <AdminWindowStatus adminWindow={state.session.adminWindow} />
                <button type="button" onClick={logout}>
                  Log out
                </button>
              </header>
              <AvailabilityProvider
                options={options}
                report={context.report}
                onLinkChanged={onLinkChanged}
              >
                {children}
              </AvailabilityProvider>
            </ConfirmContext.Provider>
          </LinkStartContext.Provider>
        </SessionContext.Provider>
      );
    }
  }
}
