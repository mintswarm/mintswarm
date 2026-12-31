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

/** What opens the admin window of the current session: a fresh sign-in or a host confirmation. */
export interface Confirm {
  /** The kind of the session's provider, read once; `undefined` when it is unlisted or unread. */
  readonly providerKind: () => Promise<ProviderKindJson | undefined>;
  /** Sends the browser to the start route for a fresh sign-in with the session's provider. */
  readonly startFreshSignIn: () => void;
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
 * The confirm context of a session signed in with `providerId`. Its provider kind is read from
 * `ListProviders` on the first ask only, and a failed read is passed to `report` and gives
 * `undefined`; a failed `BeginHostConfirm` is passed to `report` and still rejects. Its fresh
 * sign-in returns to the location at the time of the click.
 */
export function confirmer(
  auth: AuthClient,
  providerId: string | undefined,
  navigate: Navigate,
  recheck: () => void,
  report: (error: unknown) => void,
): Confirm {
  let kind: Promise<ProviderKindJson | undefined> | undefined;
  return {
    providerKind: () => {
      kind ??= auth.listProviders().then(
        (response) =>
          (response.providers ?? []).find((provider) => provider.id === providerId)?.kind,
        (error: unknown) => {
          report(error);
          return undefined;
        },
      );
      return kind;
    },
    startFreshSignIn: () => {
      navigate(auth.startUrl(providerId ?? "", returnTo(window.location), "fresh_sign_in"));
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

/** What the prompt knows of the provider kind: still reading, or read. */
type Kind =
  | { readonly state: "reading" }
  | { readonly state: "read"; readonly kind: ProviderKindJson | undefined };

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
 * The prompt that opens the admin window for an action whose availability is `confirm`. On a
 * session whose provider is a github one, a 'Sign in again' button that starts a fresh sign-in;
 * on any other kind, an unlisted one included, a host confirmation for `purpose` with the code
 * and the host command. Nothing outside a signed-in session, while the kind is being read, or on
 * the host arm without a `purpose`.
 */
export function ConfirmPrompt({ purpose }: ConfirmPromptProps) {
  const confirm = useConfirm();
  const [kind, setKind] = useState<Kind>({ state: "reading" });
  useEffect(() => {
    if (confirm === undefined) {
      return;
    }
    let live = true;
    void confirm.providerKind().then((read) => {
      if (live) {
        setKind({ state: "read", kind: read });
      }
    });
    return () => {
      live = false;
    };
  }, [confirm]);
  if (confirm === undefined || kind.state === "reading") {
    return null;
  }
  if (kind.kind === "PROVIDER_KIND_GITHUB") {
    return (
      <button type="button" onClick={confirm.startFreshSignIn}>
        Sign in again
      </button>
    );
  }
  return purpose === undefined ? null : <HostConfirm confirm={confirm} purpose={purpose} />;
}
