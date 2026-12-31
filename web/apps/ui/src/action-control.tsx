import type { ActionAvailabilityJson } from "@mintswarm/api";
import { ConfirmPrompt } from "./confirm";
import { LinkAgainPrompt } from "./link";

/** The schemes a fallback URL may have to become a link target. */
const LINK_SCHEMES: ReadonlySet<string> = new Set(["https:", "http:"]);

/** `url` when it parses with an `https:` or `http:` scheme, otherwise `undefined`. */
function linkTarget(url: string | undefined): string | undefined {
  if (url === undefined || !URL.canParse(url)) {
    return undefined;
  }
  return LINK_SCHEMES.has(new URL(url).protocol) ? url : undefined;
}

export interface ActionControlProps {
  /** The action's availability; absent when the plane gave none. */
  readonly availability?: ActionAvailabilityJson | undefined;
  /** The action's name, on its button. */
  readonly label: string;
  /** Takes the action. */
  readonly onAct: () => void;
  /** While `true`, the write was accepted and its echo has not arrived: the control shows Sent. */
  readonly sent?: boolean;
}

/** The control for `state`: the action, a link to `url`, the confirm prompt, or nothing. */
function Control({ availability, label, onAct }: ActionControlProps) {
  switch (availability?.state) {
    case "AVAILABILITY_STATE_ACT":
      return (
        <button type="button" onClick={onAct}>
          {label}
        </button>
      );
    case "AVAILABILITY_STATE_OPEN_ON_GITHUB": {
      const href = linkTarget(availability.url);
      return href === undefined ? null : <a href={href}>Open on GitHub</a>;
    }
    case "AVAILABILITY_STATE_CONFIRM":
      return <ConfirmPrompt purpose={availability.action} />;
    default:
      // hidden, unspecified, absent or unknown: nothing.
      return null;
  }
}

/**
 * One action as its availability allows: `act` as the action, `open_on_github` as a link to its
 * URL when that is an `https` or `http` one, `confirm` as the {@link ConfirmPrompt} that opens the
 * admin window, and anything else as nothing. With `sent` it shows a Sent status in place of the
 * control. A `link_broken` reason still adds the prompt to link GitHub again.
 */
export function ActionControl(props: ActionControlProps) {
  return (
    <>
      {props.sent === true ? <span role="status">Sent</span> : <Control {...props} />}
      {props.availability?.reason === "AVAILABILITY_REASON_LINK_BROKEN" && <LinkAgainPrompt />}
    </>
  );
}
