import {
  type AcceptedBranchStateJson,
  type BranchRuleJson,
  type BranchRuleKindJson,
  type ClientOptions,
  createAuthClient,
  createClient,
  type GetAcceptedStateResponseJson,
  isConfirmRefusal,
  type OwnershipPolicyJson,
  type PendingChangeJson,
  type RuleSourceJson,
  type SessionJson,
} from "@mintswarm/api";
import { useEffect, useMemo, useState } from "react";
import { ActionControl } from "./action-control";
import { ConfirmPrompt } from "./confirm";
import { useSession } from "./session";

/** The message of `error`. */
function messageOf(error: unknown): string {
  return error instanceof Error ? error.message : String(error);
}

/** What a read gives: still reading, read, or failed with a message. */
type Read<T> =
  | { readonly state: "reading" }
  | { readonly state: "read"; readonly value: T }
  | { readonly state: "failed"; readonly message: string };

/** The name of each branch rule; a name the plane added later has none. */
const RULE_NAMES: Readonly<Partial<Record<BranchRuleKindJson, string>>> = {
  BRANCH_RULE_KIND_UNSPECIFIED: "An unknown rule",
  BRANCH_RULE_KIND_CODE_OWNER_REVIEW: "Code Owners review",
  BRANCH_RULE_KIND_DISMISS_STALE_APPROVALS: "Dismiss stale approvals",
};

/** The marker of each rule source: read from GitHub or stated by the operator. */
const SOURCE_MARKERS: Readonly<Partial<Record<RuleSourceJson, string>>> = {
  RULE_SOURCE_UNSPECIFIED: "source unknown",
  RULE_SOURCE_GITHUB: "read from GitHub",
  RULE_SOURCE_OPERATOR: "stated by the operator",
};

/** The policy in force: how owners' changes take effect, and whether an owner may bypass it. */
function Policy({ policy }: { readonly policy: OwnershipPolicyJson | undefined }) {
  const changes =
    policy?.changes === "OWNERSHIP_CHANGES_REVIEWED"
      ? "Changes to the owners count only once an administrator accepts them."
      : "Changes to the owners count once they are on the branch, as GitHub counts them.";
  return (
    <>
      <p>{changes}</p>
      <p>
        {policy?.bypassByOwner === true
          ? "An owner may bypass the policy for a change of their own."
          : "No owner may bypass the policy."}
      </p>
    </>
  );
}

/** One rule of a branch: its kind, whether it is required, and where its value comes from. */
function RuleRow({ rule }: { readonly rule: BranchRuleJson }) {
  return (
    <tr>
      <td>{RULE_NAMES[rule.rule ?? "BRANCH_RULE_KIND_UNSPECIFIED"] ?? "An unknown rule"}</td>
      <td>{rule.required === true ? "required" : "not required"}</td>
      <td>{SOURCE_MARKERS[rule.source ?? "RULE_SOURCE_UNSPECIFIED"] ?? "source unknown"}</td>
    </tr>
  );
}

/** The logins of `logins` joined, or `none`. */
function loginList(logins: readonly string[] | undefined): string {
  return logins === undefined || logins.length === 0 ? "none" : logins.join(", ");
}

/**
 * The pending change: the CODEOWNERS or settings diff, which GitHub users wrote and which is shown
 * only as text, or the owners that accepting gives.
 */
function PendingView({ pending }: { readonly pending: PendingChangeJson }) {
  if (pending.diff !== undefined) {
    return (
      <>
        <pre>{pending.diff.text ?? ""}</pre>
        {pending.diff.truncated === true && (
          <p>
            The diff is cut short; the whole is {String(pending.diff.originalLength ?? 0)} bytes.
          </p>
        )}
      </>
    );
  }
  return (
    <>
      <p>The owners once accepted:</p>
      <ul>
        {(pending.resultingOwners?.logins ?? []).map((login) => (
          <li key={login}>{login}</li>
        ))}
      </ul>
    </>
  );
}

/** What the dialog shows below the change: the buttons, a confirm prompt, or a refusal. */
type DialogStep =
  | { readonly state: "asking" }
  | { readonly state: "sending" }
  | { readonly state: "confirm" }
  | { readonly state: "failed"; readonly message: string };

interface AcceptOwnersDialogProps {
  readonly options: ClientOptions;
  readonly repository: string;
  readonly branch: AcceptedBranchStateJson;
  readonly pending: PendingChangeJson;
  readonly report: (error: unknown) => void;
  /** Called after the owners were accepted. */
  readonly onAccepted: () => void;
  readonly onClose: () => void;
}

/**
 * The accept-owners dialog: the pending commit and its diff or resulting owners. It calls
 * `AcceptOwners` for the shown commit only on 'Accept'; a refusal that needs an open admin window
 * shows the {@link ConfirmPrompt}.
 */
function AcceptOwnersDialog({
  options,
  repository,
  branch,
  pending,
  report,
  onAccepted,
  onClose,
}: AcceptOwnersDialogProps) {
  const auth = useMemo(() => createAuthClient(options), [options]);
  const [step, setStep] = useState<DialogStep>({ state: "asking" });
  const name = branch.branchName ?? "";
  const accept = () => {
    setStep({ state: "sending" });
    auth
      .acceptOwners({
        repository,
        ...(branch.branch === undefined ? {} : { branch: branch.branch }),
        ...(pending.commit === undefined ? {} : { commit: pending.commit }),
      })
      .then(onAccepted, (error: unknown) => {
        if (isConfirmRefusal(error)) {
          setStep({ state: "confirm" });
          return;
        }
        report(error);
        setStep({ state: "failed", message: messageOf(error) });
      });
  };
  return (
    <div role="dialog" aria-label={`Accept the owners of ${name}`}>
      <p>
        Accept the owners of {name} at <code>{pending.commit ?? ""}</code>?
      </p>
      <PendingView pending={pending} />
      {step.state === "confirm" && (
        <p>
          Accepting owners needs an open admin window.{" "}
          <ConfirmPrompt purpose="ACTION_KIND_ACCEPT_OWNERS" />
        </p>
      )}
      {step.state === "failed" && <p role="alert">{step.message}</p>}
      <button type="button" onClick={accept} disabled={step.state === "sending"}>
        Accept
      </button>
      <button type="button" onClick={onClose}>
        Cancel
      </button>
    </div>
  );
}

/** One branch's accepted state, its rules with their markers, and its accept-owners control. */
function BranchView({
  branch,
  onAccept,
}: {
  readonly branch: AcceptedBranchStateJson;
  readonly onAccept: () => void;
}) {
  const name = branch.branchName ?? "";
  return (
    <section aria-label={`Branch ${name}`}>
      <h3>{name}</h3>
      {branch.acceptedCommit === undefined || branch.acceptedCommit === "" ? (
        <p>None accepted yet.</p>
      ) : (
        <p>
          Accepted commit <code>{branch.acceptedCommit}</code>.
        </p>
      )}
      {branch.drift !== undefined && branch.drift !== "" && (
        <p>
          Drift: the first commit that did not count is <code>{branch.drift}</code>.
        </p>
      )}
      <p>Owners: {loginList(branch.owners?.logins)}.</p>
      <table>
        <caption>Rules</caption>
        <tbody>
          {(branch.rules ?? []).map((rule, index) => (
            <RuleRow key={index} rule={rule} />
          ))}
        </tbody>
      </table>
      {branch.codeOwnerReviewWarning === true && (
        <p>Warning: this branch does not require a Code Owners review.</p>
      )}
      {branch.pending === undefined ? (
        <p>Nothing is pending.</p>
      ) : (
        <ActionControl availability={branch.acceptOwners} label="Accept owners" onAct={onAccept} />
      )}
    </section>
  );
}

/** The repositories of the served projects, each once: tracker repositories first per project. */
function repositoriesOf(
  projects: readonly { trackerRepository?: string; repositories?: string[] }[],
): string[] {
  const seen = new Set<string>();
  for (const project of projects) {
    for (const repository of [project.trackerRepository, ...(project.repositories ?? [])]) {
      if (repository !== undefined && repository !== "") {
        seen.add(repository);
      }
    }
  }
  return [...seen];
}

interface AcceptedStateViewProps {
  readonly options: ClientOptions;
  readonly session: SessionJson;
  readonly report: (error: unknown) => void;
}

/** The accepted-state view of a signed-in session. */
function AcceptedStateView({ options, session, report }: AcceptedStateViewProps) {
  const observe = useMemo(() => createClient(options), [options]);
  const auth = useMemo(() => createAuthClient(options), [options]);
  const [repositories, setRepositories] = useState<Read<readonly string[]>>({ state: "reading" });
  const [chosen, setChosen] = useState<string | undefined>(undefined);
  // The last read of the accepted state, and the repository it is of.
  const [accepted, setAccepted] = useState<
    { readonly repository: string; readonly read: Read<GetAcceptedStateResponseJson> } | undefined
  >(undefined);
  const [version, setVersion] = useState(0);
  const [dialog, setDialog] = useState<
    { readonly branch: AcceptedBranchStateJson; readonly pending: PendingChangeJson } | undefined
  >(undefined);

  useEffect(() => {
    let live = true;
    observe.listProjects({}).then(
      (response) => {
        if (live) {
          const read = repositoriesOf(response.projects ?? []);
          setRepositories({ state: "read", value: read });
          setChosen((current) => current ?? read[0]);
        }
      },
      (error: unknown) => {
        if (live) {
          report(error);
          setRepositories({ state: "failed", message: messageOf(error) });
        }
      },
    );
    return () => {
      live = false;
    };
  }, [observe, report]);

  // The session is replaced each time the gate reads it again, as after 'Check again', so the
  // accepted state is read again with it.
  useEffect(() => {
    if (chosen === undefined) {
      return;
    }
    let live = true;
    auth.getAcceptedState(chosen).then(
      (response) => {
        if (live) {
          setAccepted({ repository: chosen, read: { state: "read", value: response } });
        }
      },
      (error: unknown) => {
        if (live) {
          report(error);
          setAccepted({
            repository: chosen,
            read: { state: "failed", message: messageOf(error) },
          });
        }
      },
    );
    return () => {
      live = false;
    };
  }, [auth, chosen, session, version, report]);

  if (repositories.state === "reading") {
    return <p>Loading the repositories…</p>;
  }
  if (repositories.state === "failed") {
    return <p role="alert">{repositories.message}</p>;
  }
  if (repositories.value.length === 0 || chosen === undefined) {
    return <p>The plane serves no repository.</p>;
  }
  const shown: Read<GetAcceptedStateResponseJson> =
    accepted?.repository === chosen ? accepted.read : { state: "reading" };
  return (
    <section aria-label="Accepted state">
      <h2>Accepted state</h2>
      <label>
        Repository{" "}
        <select
          value={chosen}
          onChange={(event) => {
            setDialog(undefined);
            setChosen(event.target.value);
          }}
        >
          {repositories.value.map((repository) => (
            <option key={repository} value={repository}>
              {repository}
            </option>
          ))}
        </select>
      </label>
      {shown.state === "reading" && <p>Loading the accepted state…</p>}
      {shown.state === "failed" && <p role="alert">{shown.message}</p>}
      {shown.state === "read" && (
        <>
          <Policy policy={shown.value.policy} />
          {(shown.value.branches ?? []).map((branch) => (
            <BranchView
              key={branch.branch ?? branch.branchName}
              branch={branch}
              onAccept={() => {
                if (branch.pending !== undefined) {
                  setDialog({ branch, pending: branch.pending });
                }
              }}
            />
          ))}
        </>
      )}
      {dialog !== undefined && (
        <AcceptOwnersDialog
          options={options}
          repository={chosen}
          branch={dialog.branch}
          pending={dialog.pending}
          report={report}
          onAccepted={() => {
            setDialog(undefined);
            setVersion((current) => current + 1);
          }}
          onClose={() => {
            setDialog(undefined);
          }}
        />
      )}
    </section>
  );
}

/**
 * The accepted-state page: a repository chosen among the served projects' repositories, its
 * ownership policy and, per branch, the accepted commit, drift, owners, rules with their
 * read-or-stated marker, the Code Owners review warning and the accept-owners control, whose
 * dialog shows the pending change before it calls `AcceptOwners`. Nothing without a signed-in
 * session. An UNAUTHENTICATED read goes to the gate; any other failed read shows as an alert.
 */
export function AcceptedStatePage({ options }: { readonly options: ClientOptions }) {
  const { session, report } = useSession();
  if (session === undefined) {
    return null;
  }
  return <AcceptedStateView options={options} session={session} report={report} />;
}
