import type {
  ActionKindJson,
  AuthClient,
  BeginHostConfirmResponseJson,
  ProviderKindJson,
} from "@mintswarm/api";
import { createContext, useContext, useEffect, useState } from "react";
import type { Navigate } from "./login";
import { returnTo } from "./return-to";

/** The host command that confirms a host confirmation code. */
const HOST_COMMAND = "mintswarm-server confirm";

/**
 * The endpoint admin rows: the actions a window opens only after a GitHub fresh sign-in. Kept by
 * hand with the plane's `ENDPOINT_ADMIN_ROWS` in `crates/core/src/admin_window.rs`.
 */
const ENDPOINT_ADMIN_ROWS: ReadonlySet<ActionKindJson> = new Set<ActionKindJson>([
  "ACTION_KIND_BRANCH_PROTECTION",
  "ACTION_KIND_RULESETS",
  "ACTION_KIND_REPOSITORY_SETTINGS",
  "ACTION_KIND_ISSUE_TYPES",
  "ACTION_KIND_ISSUE_FIELDS",
]);

/** What `ListProviders` says for the prompt: the session's provider's kind and a github provider. */
export interface ProviderFacts {
  /** The kind of the session's provider; `undefined` when it is unlisted or unread. */
  readonly kind: ProviderKindJson | undefined;
  /** The id of the first listed github provider; `undefined` when none is listed or unread. */
  readonly github: string | undefined;
}

/** What opens the admin window of the current session: a fresh sign-in or a host confirmation. */
export interface Confirm {
  /** What `ListProviders` says, read once. */
  readonly providers: () => Promise<ProviderFacts>;
  /** Whether the session's GitHub link is active, from one `GetLink` read; false when it fails. */
  readonly linked: () => Promise<boolean>;
  /**
   * Sends the browser to the github start route for a fresh sign-in with `providerId`, the
   * session's own provider when unset.
   */
  readonly startFreshSignIn: (providerId?: string) => void;
  /** Sends the browser to the oidc start route for a fresh sign-in with the session's provider. */
  readonly startOidcFreshSignIn: () => void;
  /** Asks the plane for a host confirmation code for `purpose`. */
  readonly beginHostConfirm: (purpose: ActionKindJson) => Promise<BeginHostConfirmResponseJson>;
  /** Reads the session again, after the host command ran. */
  readonly recheck: () => void;
}

/** The confirm context the gate gives a signed-in session; `undefined` outside one. */
export const ConfirmContext = createContext<Confirm | undefined>(undefined);

/** The gate's confirm context, or `undefined` outside a signed-in session. */
export function useConfirm(): Confirm | undefined {
  return useContext(ConfirmContext);
}

/**
 * The confirm context of a session signed in with `providerId`. The providers are read from
 * `ListProviders` on the first ask only, and a failed read is passed to `report` and gives no
 * kind and no github provider; a failed `GetLink` is passed to `report` and gives no link, and a
 * failed `BeginHostConfirm` is passed to `report` and still rejects. Its fresh sign-ins return to
 * the location at the time of the click.
 */
export function confirmer(
  auth: AuthClient,
  providerId: string | undefined,
  navigate: Navigate,
  recheck: () => void,
  report: (error: unknown) => void,
): Confirm {
  let facts: Promise<ProviderFacts> | undefined;
  return {
    providers: () => {
      facts ??= auth.listProviders().then(
        (response) => {
          const providers = response.providers ?? [];
          return {
            kind: providers.find((provider) => provider.id === providerId)?.kind,
            github: providers.find((provider) => provider.kind === "PROVIDER_KIND_GITHUB")?.id,
          };
        },
        (error: unknown) => {
          report(error);
          return { kind: undefined, github: undefined };
        },
      );
      return facts;
    },
    linked: () =>
      auth.getLink().then(
        (response) => response.link?.state === "LINK_STATE_ACTIVE",
        (error: unknown) => {
          report(error);
          return false;
        },
      ),
    startFreshSignIn: (named) => {
      navigate(
        auth.startUrl(named ?? providerId ?? "", returnTo(window.location), "fresh_sign_in"),
      );
    },
    startOidcFreshSignIn: () => {
      navigate(auth.oidcStartUrl(providerId ?? "", returnTo(window.location), "fresh_sign_in"));
    },
    beginHostConfirm: (purpose) =>
      auth.beginHostConfirm(purpose).catch((error: unknown) => {
        report(error);
        throw error;
      }),
    recheck,
  };
}

/** A served timestamp as a `time` element, shown in the page's locale when it parses. */
export function Time({ value }: { readonly value: string }) {
  const date = new Date(value);
  const shown = Number.isNaN(date.getTime())
    ? value
    : date.toLocaleString(undefined, { dateStyle: "medium", timeStyle: "short" });
  return <time dateTime={value}>{shown}</time>;
}

/**
 * Where the prompt's 'Sign in again' goes, or the host arm: still reading, the github start route
 * with a provider, the oidc start route, the host arm, or nothing.
 */
type Target =
  | { readonly state: "reading" }
  | { readonly state: "github"; readonly providerId: string | undefined }
  | { readonly state: "oidc" }
  | { readonly state: "host" }
  | { readonly state: "none" };

/**
 * The prompt's target for `purpose`, in this order: a github session's own fresh sign-in; for an
 * endpoint admin row on any other session, the GitHub fresh sign-in through the first listed
 * github provider when the link is active, else nothing; an oidc session's own fresh sign-in;
 * and else the host arm.
 */
async function target(confirm: Confirm, purpose: ActionKindJson | undefined): Promise<Target> {
  const facts = await confirm.providers();
  if (facts.kind === "PROVIDER_KIND_GITHUB") {
    return { state: "github", providerId: undefined };
  }
  if (purpose !== undefined && ENDPOINT_ADMIN_ROWS.has(purpose)) {
    return facts.github !== undefined && (await confirm.linked())
      ? { state: "github", providerId: facts.github }
      : { state: "none" };
  }
  return facts.kind === "PROVIDER_KIND_OIDC" ? { state: "oidc" } : { state: "host" };
}

/** What the host arm shows: the button, a code to confirm, or a refusal. */
type HostStep =
  | { readonly state: "idle" }
  | { readonly state: "code"; readonly answer: BeginHostConfirmResponseJson }
  | { readonly state: "failed"; readonly message: string };

export interface ConfirmPromptProps {
  /** The action the admin window is opened for, the host confirmation's purpose. */
  readonly purpose?: ActionKindJson | undefined;
}

/** The host arm: a host confirmation code for `purpose`, and the command that confirms it. */
function HostConfirm({ confirm, purpose }: { confirm: Confirm; purpose: ActionKindJson }) {
  const [step, setStep] = useState<HostStep>({ state: "idle" });
  const begin = () => {
    confirm.beginHostConfirm(purpose).then(
      (answer) => {
        setStep({ state: "code", answer });
      },
      (error: unknown) => {
        setStep({
          state: "failed",
          message: error instanceof Error ? error.message : String(error),
        });
      },
    );
  };
  if (step.state === "code") {
    const code = step.answer.code ?? "";
    const expiresAt = step.answer.expiresAt;
    return (
      <span>
        Run <code>{`${HOST_COMMAND} ${code}`}</code> on the plane&apos;s host
        {expiresAt !== undefined && (
          <>
            {" "}
            before <Time value={expiresAt} />
          </>
        )}
        .{" "}
        <button type="button" onClick={confirm.recheck}>
          Check again
        </button>
      </span>
    );
  }
  return (
    <span>
      <button type="button" onClick={begin}>
        Confirm on the host
      </button>
      {step.state === "failed" && <span role="alert">{step.message}</span>}
    </span>
  );
}

/**
 * The prompt that opens the admin window for an action whose availability is `confirm`, chosen
 * by the session's provider, its GitHub link and `purpose`:
 *
 * - a github session gets a 'Sign in again' button that starts its own fresh sign-in;
 * - any other session, for an endpoint admin row such as `ACTION_KIND_BRANCH_PROTECTION`, reads
 *   its link once: with an active link, 'Sign in again' starts a fresh sign-in at the github start
 *   route with the first listed github provider, and without one nothing shows, since the control
 *   already shows the plane's fallback URL;
 * - an oidc session gets 'Sign in again' at the oidc start route with its own provider;
 * - any other kind, an unlisted one included, gets a host confirmation for `purpose` with the
 *   code and the host command.
 *
 * Nothing outside a signed-in session, while it reads, or on the host arm without a `purpose`.
 */
export function ConfirmPrompt({ purpose }: ConfirmPromptProps) {
  const confirm = useConfirm();
  const [chosen, setChosen] = useState<Target>({ state: "reading" });
  useEffect(() => {
    if (confirm === undefined) {
      return;
    }
    let live = true;
    void target(confirm, purpose).then((read) => {
      if (live) {
        setChosen(read);
      }
    });
    return () => {
      live = false;
    };
  }, [confirm, purpose]);
  if (confirm === undefined) {
    return null;
  }
  switch (chosen.state) {
    case "github":
      return (
        <button
          type="button"
          onClick={() => {
            confirm.startFreshSignIn(chosen.providerId);
          }}
        >
          Sign in again
        </button>
      );
    case "oidc":
      return (
        <button type="button" onClick={confirm.startOidcFreshSignIn}>
          Sign in again
        </button>
      );
    case "host":
      return purpose === undefined ? null : <HostConfirm confirm={confirm} purpose={purpose} />;
    default:
      return null;
  }
}
