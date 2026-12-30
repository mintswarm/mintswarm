import type { AuthClient, ProviderJson } from "@mintswarm/api";
import { createContext, useContext } from "react";
import type { Navigate } from "./login";
import { returnTo } from "./return-to";

/** What starts the GitHub link flow for the current session. */
export interface LinkStart {
  readonly start: () => void;
}

/** The link start the gate gives; `undefined` where the session cannot link. */
export const LinkStartContext = createContext<LinkStart | undefined>(undefined);

/** The link start of the gate, or `undefined` where the session cannot link. */
export function useLinkStart(): LinkStart | undefined {
  return useContext(LinkStartContext);
}

/**
 * The provider a link starts at: the session's own provider when it is a github one, otherwise
 * the first github provider, and `undefined` when the plane serves none.
 */
export function linkProvider(
  sessionProvider: string | undefined,
  providers: readonly ProviderJson[],
): string | undefined {
  const github = providers.filter((provider) => provider.kind === "PROVIDER_KIND_GITHUB");
  const own = github.find((provider) => provider.id === sessionProvider);
  return (own ?? github[0])?.id;
}

/**
 * A link start that sends the browser to the edge's start route for `providerId` with
 * `purpose=link`, returning to the location at the time of the click.
 */
export function linkStarter(auth: AuthClient, providerId: string, navigate: Navigate): LinkStart {
  return {
    start: () => {
      navigate(auth.startUrl(providerId, returnTo(window.location), "link"));
    },
  };
}

/** The 'Link GitHub' entry; nothing where the session cannot link. */
export function LinkEntry() {
  const link = useLinkStart();
  if (link === undefined) {
    return null;
  }
  return (
    <button type="button" onClick={link.start}>
      Link GitHub
    </button>
  );
}

/** The prompt to link GitHub again after the link broke; nothing where the session cannot link. */
export function LinkAgainPrompt() {
  const link = useLinkStart();
  if (link === undefined) {
    return null;
  }
  return (
    <span>
      The GitHub link is broken.{" "}
      <button type="button" onClick={link.start}>
        Link GitHub again
      </button>
    </span>
  );
}
