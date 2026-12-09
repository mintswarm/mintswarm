#!/usr/bin/env python3
"""Land one mintswarm PR as the keeper, at the head the maintainer approved.

    land.py PR --sha SHA --base REF --issue N [--dry-run]
    land.py PR --sha SHA --base REF --glossary [--dry-run]

The session runs it from the main checkout, with --base origin/WORK, when the
maintainer approves a PR in the session (README.md, "Session procedure", step
13). It acts only as the keeper, the control plane's App (README.md, Roles):
the App config is $MSW_KEEPER_CONFIG, or ~/.config/mintswarm/keeper-app.json
when that is unset. land.py reads the config of the repository it runs in:
tracker.actions.merge.apps from REF:.mintswarm/config.yaml, through git show
and yq. The keeper's config is refused, and the script exits 1 before anything
is minted, when it is the bee's config file, when its slug is missing,
malformed, equal to the bee's or not in that merge.apps, or when it names no
keychain_service.

The bee's login, <slug>[bot], is derived from the bee's config,
$MSW_APP_CONFIG or ~/.config/mintswarm/bee-app.json, read before anything
else, since the subprocesses get MSW_APP_CONFIG set to the keeper's config.
The keeper's login, <slug>[bot], is derived from the keeper's config once it
has been checked.
The keeper's key is read from the key store recorded in the keeper's config,
without per-use confirmation, so the script needs no GUI session and asks nobody
anything: it works on a remote runner.

Token: one installation token is minted with mint-token.sh token (with
MSW_APP_CONFIG set to the keeper's config) and the permissions contents and
pull_requests write, checks (check runs and suites), statuses, metadata and
issues read; issues read is for the facts it records after the merge, which
read the issue. It must start with
ghs_. It is held in a variable and passed to every bot-gh.sh call as MSW_TOKEN
in the child's environment only; it is never printed and never in any argv.

The approval steer is a comment on the PR by the keeper, posted by the
session with mintswarm-server comment right before this script runs, that opens with
exactly these three lines, the maintainer's quoted words and the time following them:

    <!-- mintswarm: steer -->
    <!-- mintswarm: steer approval -->
    Approved head: SHA

A steer is counted as .mintswarm/dogfood/landing/collect-facts.py counts one:
any comment, inline review comment or submitted review by an account that is
not a bot (user.type is not Bot and the login does not end in [bot]), and any
comment or review by the keeper with a line that, trimmed of whitespace, is
exactly the steer marker; a bee item is never a steer. The latest approval
steer naming SHA (by created_at, then id) is the approval, and any other
steer withdraws it: a comment created after it (by created_at, then id), a comment whose updated_at
is after its created_at (an earlier comment may have been edited into a
steer), an inline review comment (pulls/PR/comments) created at or after its
created_at, or edited after it (an earlier one, in a resolved thread, may have
been edited into a steer), or a review whose submitted_at is not before its
created_at (reviews in state PENDING or without submitted_at are skipped;
reviews have no updated_at, so an edited review body is not seen). So any
later steer, relayed or the maintainer's own, a "Request changes" or comment
review included, withdraws an approval. The approval itself is strict: the
three lines count only at the top of a comment by the keeper.

The work branch is the branch the factory integrates into, read when the
script starts by ../project-setup.py (loaded by path, without writing
bytecode) from the project-setup.yaml beside it. The repository is a
non-empty $MSW_REPO, else the repository project-setup.py reads from that
file; either must be owner/name, as common.sh checks it, and it is exported
as MSW_REPO to every script land.py runs, so gh and the checks below name
the same repository. It is compared ignoring ASCII case, as GitHub does.

Checks, all made with the keeper's token; every failure is collected and
printed on stderr, and nothing is merged unless all of them hold:

- pulls/PR: open, not a draft, base the work branch, head ref mintswarm/* (in
  glossary mode, mintswarm-glossary/* instead), head repo
  the repository, head sha equal to SHA; no label named hold; mergeable
  true and mergeable_state not dirty. While mergeable is null on an open PR,
  pulls/PR is read again up to 5 times, $MSW_LAND_RETRY_DELAY seconds apart
  (default 3); after that it refuses.
- commits/SHA/check-runs?filter=latest and commits/SHA/check-suites, every
  page: at least one run named gates-matrix created by the github-actions App;
  the check suite of each such run is among the commit's suites and holds at
  least one other run (a gate) by github-actions, since the gates workflow
  creates the gate runs only once gates-matrix has completed; every suite with
  check runs is completed with conclusion success, or skipped outside the
  gates workflow's suite; every run is completed with conclusion success, or
  skipped when it is outside the gates workflow's suite, as GitHub itself
  counts a skipped check as passing (a release workflow skips its build jobs
  on a pull request). A skipped gate, neutral and every other conclusion
  refuse.
- commits/SHA/status: every status success, and no more than the 100 one page
  holds.
- GraphQL pullRequest.reviewThreads, paged: no unresolved thread.
- issues/PR/comments, pulls/PR/comments and pulls/PR/reviews, every page: an
  approval steer naming SHA, with no steer that withdraws it.

When all hold and --dry-run is not given, it reads pulls/PR, the check runs,
check suites and statuses, the review threads, the comments, the inline review
comments and the reviews again, and refuses if any of the fields checked above
(or the title) changed, a check or status no longer passes, a thread is
unresolved or a steer now withdraws the approval, since GitHub does not
re-check a ruleset bypass actor's merge for them; then it calls PUT
repos/{owner}/{repo}/pulls/PR/merge with {"merge_method": "squash", "sha":
SHA, "commit_title": "TITLE (#PR)"}, so GitHub refuses the merge if the head
moved after the checks, then reads pulls/PR again and prints merge_commit_sha
and merged_by.

Glossary mode (--glossary) lands a glossary PR, which `mintswarm-runner tool
glossary propose` opens, with no approval steer: its approval is upstream, in the
source it cites. The gates workflow runs no gate on a glossary PR, only its one
entry named "no gates: glossary PR", and the glossary workflow checks it instead.
Every check above still holds except the approval steer, which is replaced by
these:

- the head branch is mintswarm-glossary/*, in place of mintswarm/*: the
  mintswarm-glossary-branches ruleset lets only the bee create, update or
  delete such a branch, so the branch namespace is what qualifies a glossary
  PR. The label mintswarm:glossary that the tool adds is decoration and is
  not checked;
- commits/SHA/check-runs: also a run named glossary by the github-actions
  App, completed with conclusion success;
- the PR was opened by the bee;
- pulls/PR/files, every page: every file (and a rename's previous name) is
  .mintswarm/glossary.yaml or under .mintswarm/glossary/;
- the body's first line is <!-- mintswarm: glossary -->, and a line
  "Source: URL" names a comment on an issue or PR of this repository, as
  https://github.com/OWNER/NAME/(issues|pull)/N#issuecomment-ID; that
  comment exists, was written before the PR, and is either
  - a comment by a person (not a bot) for whom
    repos/{owner}/{repo}/collaborators/LOGIN/permission, read with the
    keeper's token for the comment's user.login, answers a role_name of admin
    or maintain: approval authority is the person's permission on the
    repository, verified with GitHub, never the comment's author_association,
    which says CONTRIBUTOR for a member whose organisation membership is
    private. A permission read that fails, including a 404, refuses the
    source;
  - or an approval record by the keeper of a plan or a design: its first line
    is <!-- mintswarm: plan approved --> or <!-- mintswarm: design approved -->,
    its second <!-- mintswarm: steer -->, and a line of it, trimmed of
    whitespace, is exactly "- Plan sha256: HEX" or "- Design sha256: HEX"
    (64 lowercase hex digits), of the record's kind, naming the approved
    artefact; the PR's diff is not compared with that artefact. No permission
    is read for it: only the keeper writes records. A keeper comment that is not such a record, and a
    comment by any other bot, the bee included, refuse the source;
- no steer at all is on the PR: a person who comments or reviews takes the PR
  out of the glossary workflow, and it lands like any other, on an approval
  steer.

The issue: outside --glossary, --issue N names the issue the PR is for, and is
required. Right after the first pulls/PR read, before any other check, a
mintswarm/* head ref that is not mintswarm/N-... is refused with exit 1 and
nothing merged; a head outside mintswarm/* is refused by the pulls/PR check.

Facts: after the merge, its last tracker write, and only outside --dry-run and
--glossary, it records the merge in the fact journal
(docs/architecture/metrics.md, "Who records what") through the seam: the
command is $MSW_RUST_BIN tool fact ... when MSW_RUST_BIN is set, and bash
../runner-at-base.sh fact ... otherwise, run in the current directory, the
checkout both calls name with --worktree ., with the keeper's token as
MSW_TOKEN in its environment only. It runs, in order:

- fact --worktree . append --repo REPO --issue N --base COMMIT, COMMIT the
  commit --base names, with a pr_merged fact at the PR's merged_at:
  mintswarm.pr.number the PR and mintswarm.pr.authored_by factory, the head
  being a mintswarm/* branch;
- when a line of the PR body is exactly Closes #N, fact --worktree . root --repo
  REPO --issue N --base COMMIT --outcome merged --landed-by PR
  --end MERGED_AT --require-kind implementation, the item root of an
  implementation issue; a Refs #N PR leaves its issue open and records none.

Each failing call is one land.py: line on stderr, and the second call runs even
when the first fails. When any call fails it exits 3: merged, a fact not
recorded.

Exit codes: 0 when merged, or when --dry-run passes every check; 3 when merged
with a fact not recorded; 1 on any refusal or GitHub failure, including a refused merge call, which is what
removing the keeper from the bypass list of the ruleset on the work branch
(`master` here; the kill switch) causes; 2 on bad arguments or when the work
branch or the repository cannot be read. Standard library only.
"""

import argparse
import importlib.util
import json
import os
import re
import subprocess
import sys
import time
import urllib.parse
from datetime import datetime, timezone
from pathlib import Path

HERE = Path(__file__).resolve().parent
BOT_GH = HERE / "bot-gh.sh"
RUNNER_AT_BASE = HERE.parent / "runner-at-base.sh"
MINT_TOKEN = HERE / "mint-token.sh"

# The repository as owner/name, its two parts, and the work branch, set by main() from
# $MSW_REPO and ../project-setup.yaml before any check.
REPO = ""
OWNER = NAME = ""
BASE = ""
# common.sh's owner/name rule for MSW_REPO.
REPO_RE = re.compile(r"[A-Za-z0-9][A-Za-z0-9-]*/[A-Za-z0-9_-][A-Za-z0-9._-]*", re.ASCII)
BRANCH_PREFIX = "mintswarm/"
HOLD_LABEL = "hold"
GLOSSARY_BRANCH_PREFIX = "mintswarm-glossary/"
GLOSSARY_MARKER = "<!-- mintswarm: glossary -->"
GLOSSARY_FILE = ".mintswarm/glossary.yaml"
GLOSSARY_DIR = ".mintswarm/glossary/"
# The Source: line of a glossary PR, built by main() from REPO.
SOURCE_RE = re.compile(r"(?!)")
REQUIRED_CHECK = "gates-matrix"
GLOSSARY_CHECK = "glossary"
ACTIONS_APP = "github-actions"
STEER_MARKER = "<!-- mintswarm: steer -->"
APPROVAL_MARKER = "<!-- mintswarm: steer approval -->"
# The approval records a glossary PR may cite as its source, by kind.
SOURCE_RECORDS = {"<!-- mintswarm: plan approved -->": "Plan", "<!-- mintswarm: design approved -->": "Design"}
DIGEST_LINE_RE = re.compile(r"- (Plan|Design) sha256: [0-9a-f]{64}")
PERMISSIONS = {
    "contents": "write",
    "pull_requests": "write",
    "checks": "read",
    "statuses": "read",
    "metadata": "read",
    "issues": "read",
}
# A line of a PR body that closes its issue.
CLOSES_RE = re.compile(r"Closes #([0-9]+)")
# The exit of a merge whose facts were not all recorded.
NOT_RECORDED = 3
MERGEABLE_RETRIES = 5
SHA_RE = re.compile(r"^[0-9a-f]{40}$")
SLUG_RE = re.compile(r"[A-Za-z0-9-]+")
CONFIG_DIR = Path.home() / ".config" / "mintswarm"

THREADS_QUERY = """
query($owner: String!, $name: String!, $number: Int!, $after: String) {
  repository(owner: $owner, name: $name) {
    pullRequest(number: $number) {
      reviewThreads(first: 100, after: $after) {
        nodes { isResolved }
        pageInfo { hasNextPage endCursor }
      }
    }
  }
}
"""


class UsageError(Exception):
    pass


class Refused(Exception):
    pass


def read_role_config(path: Path, role: str) -> dict:
    """The role's App config at path, with a checked slug: a non-empty string of [A-Za-z0-9-] only."""
    if not path.is_file():
        raise Refused(f"no {role} config at {path} (see README.md, Roles)")
    try:
        config = json.loads(path.read_text())
    except (OSError, json.JSONDecodeError, UnicodeDecodeError) as err:
        raise Refused(f"cannot read the {role} config {path}: {err} (see README.md, Roles)")
    if not isinstance(config, dict):
        raise Refused(f"the {role} config {path} is not a JSON object (see README.md, Roles)")
    slug = config.get("slug")
    if not isinstance(slug, str) or not SLUG_RE.fullmatch(slug):
        raise Refused(f"the {role} config {path} has no usable slug ({slug!r}; see README.md, Roles)")
    return config


def bee_path() -> Path:
    return Path(os.environ.get("MSW_APP_CONFIG") or CONFIG_DIR / "bee-app.json")


BEE = {}


def bee_login() -> str:
    """The bee's bot login, <slug>[bot], from its config; read once, before any subprocess env names the keeper's."""
    if "login" not in BEE:
        BEE["slug"] = read_role_config(bee_path(), "bee")["slug"]
        BEE["login"] = f"{BEE['slug']}[bot]"
    return BEE["login"]


def merge_apps(base: str) -> list:
    """tracker.actions.merge.apps in base:.mintswarm/config.yaml of the repository in the current directory."""
    try:
        shown = subprocess.run(["git", "show", f"{base}:.mintswarm/config.yaml"], capture_output=True)
    except OSError as err:
        raise Refused(f"cannot run git: {err}")
    if shown.returncode != 0:
        raise Refused(f"cannot read .mintswarm/config.yaml at {base!r} in {Path.cwd()}")
    try:
        proc = subprocess.run(["yq", "-p=yaml", "-o=json", "."], input=shown.stdout, capture_output=True)
    except OSError as err:
        raise Refused(f"cannot run yq: {err}")
    if proc.returncode != 0:
        raise Refused(f"yq cannot read .mintswarm/config.yaml at {base}")
    try:
        config = json.loads(proc.stdout)
    except (json.JSONDecodeError, UnicodeDecodeError) as err:
        raise Refused(f"yq gave no JSON for .mintswarm/config.yaml at {base}: {err}")
    node = config
    for key in ("tracker", "actions", "merge", "apps"):
        node = node.get(key) if isinstance(node, dict) else None
    if not isinstance(node, list) or not all(isinstance(app, str) for app in node):
        raise Refused(f"tracker.actions.merge.apps in .mintswarm/config.yaml at {base} is not a list of slugs")
    return node


KEEPER = {}


def keeper_login() -> str:
    """The keeper's bot login, <slug>[bot], recorded by keeper_config() once its config is checked."""
    if "login" not in KEEPER:
        raise RuntimeError("the keeper's config has not been read")
    return KEEPER["login"]


def keeper_config(base: str) -> Path:
    path = Path(os.environ.get("MSW_KEEPER_CONFIG") or CONFIG_DIR / "keeper-app.json")
    bee_login()
    if path.resolve() == bee_path().resolve():
        raise Refused(f"the keeper config {path} is the bee's config: land.py acts only as the keeper")
    config = read_role_config(path, "keeper")
    slug = config["slug"]
    if slug == BEE["slug"]:
        raise Refused(f"{path} names the App {slug!r}, which is the bee's: land.py acts only as the keeper")
    apps = merge_apps(base)
    if slug not in apps:
        raise Refused(
            f"{path} names the App {slug!r}, which is not in tracker.actions.merge.apps {apps} at {base}: "
            "land.py acts only as the keeper"
        )
    service = config.get("keychain_service")
    if not isinstance(service, str) or not service:
        raise Refused(f"{path} names no keychain_service: land.py uses only the keeper's key")
    KEEPER["login"] = f"{slug}[bot]"
    return path


def mint(config: Path) -> str:
    env = dict(os.environ)
    env.pop("MSW_TOKEN", None)
    env["MSW_APP_CONFIG"] = str(config)
    proc = subprocess.run(
        [str(MINT_TOKEN), "token", json.dumps(PERMISSIONS, separators=(",", ":"))],
        env=env,
        capture_output=True,
        text=True,
    )
    if proc.returncode != 0:
        raise RuntimeError(f"minting the keeper's token failed: {proc.stderr.strip()}")
    token = proc.stdout.strip()
    if not token.startswith("ghs_") or len(token) <= 4:
        raise RuntimeError("mint-token.sh gave no installation token (expected ghs_...)")
    return token


class Keeper:
    def __init__(self, config: Path, token: str):
        self.env = dict(os.environ)
        self.env["MSW_APP_CONFIG"] = str(config)
        self.env["MSW_TOKEN"] = token

    def gh(self, args: list, body=None):
        if body is not None:
            args = args + ["--input", "-"]
        proc = subprocess.run(
            [str(BOT_GH), "api"] + args,
            env=self.env,
            input=json.dumps(body) if body is not None else None,
            capture_output=True,
            text=True,
        )
        if proc.returncode != 0:
            raise RuntimeError(f"gh api {' '.join(args)} failed: {proc.stderr.strip()}")
        return json.loads(proc.stdout or "null")

    def pages(self, path: str) -> list:
        pages = self.gh(["--paginate", "--slurp", path])
        if not isinstance(pages, list):
            raise RuntimeError(f"gh api {path} gave no pages")
        return pages


def pull(keeper: Keeper, pr: int) -> dict:
    data = keeper.gh([f"repos/{{owner}}/{{repo}}/pulls/{pr}"])
    if not isinstance(data, dict):
        raise RuntimeError(f"pulls/{pr} is not an object")
    return data


def pull_settled(keeper: Keeper, pr: int, delay: float) -> dict:
    data = pull(keeper, pr)
    for _ in range(MERGEABLE_RETRIES):
        if data.get("mergeable") is not None or data.get("state") != "open":
            break
        time.sleep(delay)
        data = pull(keeper, pr)
    return data


def project_setup():
    """../project-setup.py, loaded by path; UsageError when it cannot be loaded."""
    sys.dont_write_bytecode = True  # leave no __pycache__ next to project-setup.py
    try:
        spec = importlib.util.spec_from_file_location("msw_project_setup", HERE.parent / "project-setup.py")
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
    except Exception:
        raise UsageError("cannot load project-setup.py") from None
    return module


def work_branch() -> str:
    """The work branch, from ../project-setup.py; UsageError when it cannot be read."""
    module = project_setup()
    try:
        return module.work_branch()
    except module.SetupError as err:
        raise UsageError(f"cannot read the work branch: {err}") from None


def repository() -> str:
    """A non-empty $MSW_REPO, else the repository from ../project-setup.py, as owner/name;
    UsageError when it cannot be read or is not owner/name."""
    repo = os.environ.get("MSW_REPO", "")
    if not repo:
        module = project_setup()
        try:
            repo = module.repository()
        except module.SetupError as err:
            raise UsageError(f"MSW_REPO is unset and the repository cannot be read: {err}") from None
    if not REPO_RE.fullmatch(repo):
        raise UsageError(f"MSW_REPO must be owner/name, not {repo}")
    return repo


def ascii_fold(text: str) -> str:
    """TEXT with A-Z in lower case and nothing else changed, as project-setup.py's fold."""
    return text.translate({c: c + 32 for c in range(ord("A"), ord("Z") + 1)})


def source_re(repo: str) -> re.Pattern:
    """The Source: line citing a comment on an issue or PR of REPO, REPO matched ignoring ASCII case."""
    return re.compile(
        r"^Source: https://github\.com/(?i:" + re.escape(repo) + r")/(?:issues|pull)/[0-9]+#issuecomment-([0-9]+)\s*$",
        re.ASCII,
    )


def check_pull(data: dict, sha: str, glossary: bool = False) -> list:
    reasons = []
    prefix = GLOSSARY_BRANCH_PREFIX if glossary else BRANCH_PREFIX
    head = data.get("head") or {}
    base = data.get("base") or {}
    head_repo = (head.get("repo") or {}).get("full_name")
    if data.get("state") != "open":
        reasons.append(f"the PR is {data.get('state')}, not open")
    if data.get("draft") is not False:
        reasons.append("the PR is a draft")
    if base.get("ref") != BASE:
        reasons.append(f"the PR targets {base.get('ref')!r}, not {BASE}")
    if not str(head.get("ref") or "").startswith(prefix):
        reasons.append(f"the head branch {head.get('ref')!r} is not a {prefix}* branch")
    if not isinstance(head_repo, str) or ascii_fold(head_repo) != ascii_fold(REPO):
        reasons.append(f"the head branch is in {head_repo!r}, not {REPO}")
    if head.get("sha") != sha:
        reasons.append(f"the head is {head.get('sha')}, not the approved {sha}: it moved since the approval")
    labels = [label.get("name") for label in data.get("labels") or [] if isinstance(label, dict)]
    if HOLD_LABEL in labels:
        reasons.append(f"the PR carries the {HOLD_LABEL} label")
    if data.get("mergeable") is None:
        reasons.append("GitHub has not worked out whether the PR is mergeable")
    elif data.get("mergeable") is not True:
        reasons.append("GitHub reports the PR not mergeable")
    if data.get("mergeable_state") == "dirty":
        reasons.append(f"the PR conflicts with {BASE}")
    return reasons


def app_slug(item: dict):
    return (item.get("app") or {}).get("slug")


def suite_id(run: dict):
    return (run.get("check_suite") or {}).get("id")


def check_runs(keeper: Keeper, sha: str, glossary: bool = False) -> list:
    reasons = []
    runs = []
    for page in keeper.pages(f"repos/{{owner}}/{{repo}}/commits/{sha}/check-runs?filter=latest&per_page=100"):
        runs.extend(run for run in (page or {}).get("check_runs") or [] if isinstance(run, dict))
    suites = []
    for page in keeper.pages(f"repos/{{owner}}/{{repo}}/commits/{sha}/check-suites?per_page=100"):
        suites.extend(suite for suite in (page or {}).get("check_suites") or [] if isinstance(suite, dict))
    suites_by_id = {suite.get("id"): suite for suite in suites}

    if glossary and not any(
        run.get("name") == GLOSSARY_CHECK
        and app_slug(run) == ACTIONS_APP
        and run.get("status") == "completed"
        and run.get("conclusion") == "success"
        for run in runs
    ):
        reasons.append(f"no completed, successful {GLOSSARY_CHECK} check run by {ACTIONS_APP} on {sha}")
    matrices = [run for run in runs if run.get("name") == REQUIRED_CHECK and app_slug(run) == ACTIONS_APP]
    gate_suites = {suite_id(run) for run in matrices}
    if not matrices:
        reasons.append(f"no {REQUIRED_CHECK} check run by {ACTIONS_APP} on {sha}")
    for matrix in matrices:
        sid = suite_id(matrix)
        if sid is None or sid not in suites_by_id:
            reasons.append(f"the check suite {sid} of {REQUIRED_CHECK} is not among the check suites of {sha}")
            continue
        gates = [run for run in runs if run is not matrix and suite_id(run) == sid]
        if not gates:
            reasons.append(f"the gates workflow (check suite {sid}) has no gate check run yet: the gates have not run")
        for gate in gates:
            if app_slug(gate) != ACTIONS_APP:
                reasons.append(
                    f"the check run {gate.get('name')} in check suite {sid} is by {app_slug(gate)!r}, not {ACTIONS_APP}"
                )
    for suite in suites:
        if not suite.get("latest_check_runs_count"):
            continue
        label = f"the check suite {suite.get('id')} of {app_slug(suite)}"
        if suite.get("status") != "completed":
            reasons.append(f"{label} is {suite.get('status')}, not completed")
        elif suite.get("conclusion") != "success" and not (
            suite.get("conclusion") == "skipped" and suite.get("id") not in gate_suites
        ):
            reasons.append(f"{label} concluded {suite.get('conclusion')}, not success")
    for run in runs:
        name = run.get("name")
        if run.get("status") != "completed":
            reasons.append(f"the check run {name} is {run.get('status')}, not completed")
        elif run.get("conclusion") != "success" and not (
            run.get("conclusion") == "skipped" and suite_id(run) not in gate_suites
        ):
            reasons.append(f"the check run {name} concluded {run.get('conclusion')}, not success")
    return reasons


def check_statuses(keeper: Keeper, sha: str) -> list:
    reasons = []
    combined = keeper.gh([f"repos/{{owner}}/{{repo}}/commits/{sha}/status?per_page=100"]) or {}
    statuses = combined.get("statuses") or []
    total = combined.get("total_count", len(statuses))
    if total > 100 or total > len(statuses):
        reasons.append(f"{sha} has {total} statuses, more than one page of 100 shows")
    for status in statuses:
        if status.get("state") != "success":
            reasons.append(f"the status {status.get('context')} is {status.get('state')}, not success")
    return reasons


def check_threads(keeper: Keeper, pr: int) -> list:
    unresolved = 0
    after = None
    while True:
        args = ["graphql", "-f", f"query={THREADS_QUERY}", "-f", f"owner={OWNER}", "-f", f"name={NAME}"]
        args += ["-F", f"number={pr}"]
        if after:
            args += ["-f", f"after={after}"]
        data = keeper.gh(args) or {}
        pull_request = ((data.get("data") or {}).get("repository") or {}).get("pullRequest")
        if not pull_request:
            return [f"GraphQL found no pull request #{pr}"]
        threads = pull_request.get("reviewThreads") or {}
        unresolved += sum(1 for node in threads.get("nodes") or [] if node.get("isResolved") is not True)
        info = threads.get("pageInfo") or {}
        if not info.get("hasNextPage"):
            break
        after = info.get("endCursor")
        if not after:
            raise RuntimeError("GraphQL said there are more review threads but gave no cursor")
    return [f"{unresolved} review thread(s) unresolved"] if unresolved else []


def body_lines(comment: dict) -> list:
    return [line.rstrip("\r") for line in str(comment.get("body") or "").split("\n")]


def author(comment: dict) -> str:
    return str((comment.get("user") or {}).get("login") or "")


def is_bot(comment: dict) -> bool:
    return (comment.get("user") or {}).get("type") == "Bot" or author(comment).endswith("[bot]")


def is_steer(comment: dict) -> bool:
    """A steer as collect-facts.py counts one: any comment by a person, or the keeper's with the marker on a line."""
    if not is_bot(comment):
        return True
    return author(comment) == keeper_login() and any(line.strip() == STEER_MARKER for line in body_lines(comment))


def is_approval(comment: dict, sha: str) -> bool:
    return author(comment) == keeper_login() and body_lines(comment)[:3] == [
        STEER_MARKER,
        APPROVAL_MARKER,
        f"Approved head: {sha}",
    ]


def steer_order(comment: dict):
    cid = comment.get("id")
    return (str(comment.get("created_at") or ""), cid if isinstance(cid, int) else 0)


def check_steer(keeper: Keeper, pr: int, sha: str) -> list:
    comments, inline, reviews = [], [], []
    for page in keeper.pages(f"repos/{{owner}}/{{repo}}/issues/{pr}/comments"):
        comments.extend(page or [])
    for page in keeper.pages(f"repos/{{owner}}/{{repo}}/pulls/{pr}/comments"):
        inline.extend(page or [])
    for page in keeper.pages(f"repos/{{owner}}/{{repo}}/pulls/{pr}/reviews"):
        reviews.extend(page or [])
    steers = [comment for comment in comments if isinstance(comment, dict) and is_steer(comment)]
    approvals = [steer for steer in steers if is_approval(steer, sha)]
    if not approvals:
        return [f"no approval steer by {keeper_login()} names the head {sha}"]
    approval = max(approvals, key=steer_order)
    approved_at = str(approval.get("created_at") or "")
    withdraw = f"withdraws the approval of {sha}: post the approval steer again"
    reasons = []
    for steer in steers:
        if is_approval(steer, sha):
            continue
        who = author(steer) or "a deleted user"
        if steer_order(steer) > steer_order(approval):
            reasons.append(f"a later steer by {who} {withdraw}")
        elif str(steer.get("updated_at") or "") > approved_at:
            reasons.append(f"a steer by {who} edited after the approval {withdraw}")
    for comment in inline:
        if not isinstance(comment, dict) or not is_steer(comment):
            continue
        who = author(comment) or "a deleted user"
        if str(comment.get("created_at") or "") >= approved_at:
            reasons.append(f"a later inline review comment by {who} {withdraw}")
        elif str(comment.get("updated_at") or "") > approved_at:
            reasons.append(f"an inline review comment by {who} edited after the approval {withdraw}")
    for review in reviews:
        if not isinstance(review, dict) or review.get("state") == "PENDING" or not review.get("submitted_at"):
            continue
        if is_steer(review) and str(review.get("submitted_at")) >= approved_at:
            who = author(review) or "a deleted user"
            reasons.append(f"a later review by {who} ({review.get('state')}) {withdraw}")
    return reasons


def is_glossary_path(name) -> bool:
    name = str(name or "")
    return name == GLOSSARY_FILE or (name.startswith(GLOSSARY_DIR) and len(name) > len(GLOSSARY_DIR))


def is_keeper_record(comment: dict) -> bool:
    """A plan or design approval record by the keeper, with the digest line of its kind."""
    lines = body_lines(comment)
    if author(comment) != keeper_login() or len(lines) < 2 or lines[1] != STEER_MARKER:
        return False
    kind = SOURCE_RECORDS.get(lines[0])
    return kind is not None and any(
        (m := DIGEST_LINE_RE.fullmatch(line.strip())) and m.group(1) == kind for line in lines
    )


def check_source_permission(keeper: Keeper, source: str, comment: dict) -> list:
    """The source's author has admin or maintain permission on the repository, as GitHub says."""
    login = str((comment.get("user") or {}).get("login") or "")
    if not login:
        return [f"the source comment {source} has no author login"]
    segment = urllib.parse.quote(login, safe="")
    try:
        answer = keeper.gh([f"repos/{{owner}}/{{repo}}/collaborators/{segment}/permission"])
    except RuntimeError:
        return [f"the permission of {login!r}, who wrote the source comment {source}, cannot be read"]
    role = (answer or {}).get("role_name") if isinstance(answer, dict) else None
    if role not in ("admin", "maintain"):
        return [
            f"the source comment {source} is by {login!r}, whose permission on the repository is {role!r}, not admin or maintain"
        ]
    return []


def check_glossary(keeper: Keeper, pr: int, data: dict) -> list:
    """The glossary workflow's own conditions, in place of an approval steer."""
    reasons = []
    opener = str((data.get("user") or {}).get("login") or "")
    if opener != bee_login():
        reasons.append(f"the PR was opened by {opener!r}, not {bee_login()}")
    files = []
    for page in keeper.pages(f"repos/{{owner}}/{{repo}}/pulls/{pr}/files"):
        files.extend(page or [])
    if not files:
        reasons.append("the PR changes no file")
    for item in files:
        if not isinstance(item, dict):
            reasons.append("pulls/PR/files gave an entry that is not an object")
            continue
        for name in [item.get("filename")] + ([item.get("previous_filename")] if item.get("previous_filename") else []):
            if not is_glossary_path(name):
                reasons.append(f"the PR changes {name!r}, which is not a glossary file")
    lines = str(data.get("body") or "").splitlines()
    if not lines or lines[0].strip() != GLOSSARY_MARKER:
        reasons.append(f"the PR body does not open with {GLOSSARY_MARKER}")
    sources = [m.group(1) for m in (SOURCE_RE.match(line) for line in lines) if m]
    if len(sources) != 1:
        reasons.append("the PR body does not cite exactly one Source: comment of this repository")
        return reasons
    try:
        comment = keeper.gh([f"repos/{{owner}}/{{repo}}/issues/comments/{sources[0]}"])
    except RuntimeError:
        return reasons + [f"the source comment {sources[0]} cannot be read"]
    if not isinstance(comment, dict):
        return reasons + [f"the source comment {sources[0]} is not an object"]
    if is_keeper_record(comment):
        pass  # the keeper's record is the approval: no permission to read
    elif author(comment) == keeper_login():
        reasons.append(
            f"the source comment {sources[0]} by {keeper_login()} is not a plan or design approval record with its digest line"
        )
    elif is_bot(comment):
        reasons.append(f"the source comment {sources[0]} was written by a bot that is not the keeper")
    else:
        reasons.extend(check_source_permission(keeper, sources[0], comment))
    if str(comment.get("created_at") or "") >= str(data.get("created_at") or ""):
        reasons.append(f"the source comment {sources[0]} was not written before the PR")
    return reasons


def check_no_steer(keeper: Keeper, pr: int) -> list:
    """No steer on the PR: a person who comments or reviews takes it out of the glossary workflow."""
    reasons = []
    for path in ("issues/{pr}/comments", "pulls/{pr}/comments", "pulls/{pr}/reviews"):
        for page in keeper.pages(f"repos/{{owner}}/{{repo}}/" + path.format(pr=pr)):
            for item in page or []:
                if isinstance(item, dict) and is_steer(item) and item.get("state") != "PENDING":
                    reasons.append(
                        f"a steer by {author(item) or 'a deleted user'} is on the PR: it lands on an approval steer, not as a glossary PR"
                    )
    return reasons


def check_approval(keeper: Keeper, pr: int, sha: str, data: dict, glossary: bool) -> list:
    if glossary:
        return check_glossary(keeper, pr, data) + check_no_steer(keeper, pr)
    return check_steer(keeper, pr, sha)


def snapshot(data: dict) -> dict:
    head = data.get("head") or {}
    return {
        "state": data.get("state"),
        "draft": data.get("draft"),
        "title": data.get("title"),
        "base": (data.get("base") or {}).get("ref"),
        "head_ref": head.get("ref"),
        "head_sha": head.get("sha"),
        "head_repo": (head.get("repo") or {}).get("full_name"),
        "labels": sorted(str(label.get("name")) for label in data.get("labels") or [] if isinstance(label, dict)),
        "mergeable": data.get("mergeable"),
        "mergeable_state": data.get("mergeable_state"),
    }


def recheck(keeper: Keeper, pr: int, sha: str, before: dict, glossary: bool = False) -> list:
    """Read the PR, its checks, threads and steers again right before the merge: a bypass actor's merge is not re-checked."""
    after = pull(keeper, pr)
    reasons = check_pull(after, sha, glossary)
    old, new = snapshot(before), snapshot(after)
    for field in old:
        if old[field] != new[field]:
            reasons.append(f"the PR's {field} changed during the checks, from {old[field]!r} to {new[field]!r}")
    reasons += check_runs(keeper, sha, glossary)
    reasons += check_statuses(keeper, sha)
    reasons += check_threads(keeper, pr)
    reasons += check_approval(keeper, pr, sha, after, glossary)
    return reasons


def merge(keeper: Keeper, pr: int, sha: str, title: str) -> dict:
    body = {"merge_method": "squash", "sha": sha, "commit_title": f"{title} (#{pr})"}
    try:
        keeper.gh(["--method", "PUT", f"repos/{{owner}}/{{repo}}/pulls/{pr}/merge"], body=body)
    except RuntimeError as err:
        raise RuntimeError(f"{err}; nothing was merged")
    data = pull(keeper, pr)
    if data.get("merged") is not True:
        raise RuntimeError(f"the merge call answered, but #{pr} is not merged")
    return data


def fact_command(args: list) -> list:
    """The seam: `$MSW_RUST_BIN tool fact ...` with ARGS when MSW_RUST_BIN is set, else `runner-at-base.sh fact ...`."""
    rust = os.environ.get("MSW_RUST_BIN")
    if rust:
        return [rust, "tool", "fact"] + args
    return ["bash", str(RUNNER_AT_BASE), "fact"] + args


def nanos(stamp: str) -> int:
    """GitHub's YYYY-MM-DDTHH:MM:SSZ as Unix nanoseconds."""
    moment = datetime.strptime(stamp, "%Y-%m-%dT%H:%M:%SZ").replace(tzinfo=timezone.utc)
    return int(moment.timestamp()) * 1_000_000_000


def record_merge(keeper: Keeper, issue: int, base: str, merged: dict) -> bool:
    """Records pr_merged and, for a Closes #ISSUE PR, the item root; whether every call succeeded.

    Every call runs, even after one fails; each failure is one stderr line.
    """
    pr = merged.get("number")
    stamp = merged.get("merged_at")
    proc = subprocess.run(
        ["git", "rev-parse", "--verify", "--quiet", f"{base}^{{commit}}"], capture_output=True, text=True
    )
    commit = proc.stdout.strip()
    if proc.returncode != 0 or not commit:
        print(f"land.py: fact not recorded: {base!r} names no commit", file=sys.stderr)
        return False
    if not isinstance(stamp, str):
        print(f"land.py: fact not recorded: #{pr} has no merged_at", file=sys.stderr)
        return False
    head = str((merged.get("head") or {}).get("ref") or "")
    fact = {
        "kind": "pr_merged",
        "time": nanos(stamp),
        "attributes": {
            "mintswarm.provenance": "live",
            "mintswarm.provenance.source": "tool",
            "mintswarm.pr.number": pr,
            "mintswarm.pr.authored_by": "factory" if head.startswith(BRANCH_PREFIX) else "human",
        },
    }
    item = ["--repo", REPO, "--issue", str(issue), "--base", commit]
    calls = [["append"] + item + ["--json", json.dumps(fact, separators=(",", ":"))]]
    body = merged.get("body") if isinstance(merged.get("body"), str) else ""
    closes = [m.group(1) for line in body.replace("\r\n", "\n").split("\n") if (m := CLOSES_RE.fullmatch(line.strip()))]
    if str(issue) in closes:
        calls.append(
            ["root"]
            + item
            + ["--outcome", "merged", "--landed-by", str(pr), "--end", stamp, "--require-kind", "implementation"]
        )
    recorded = True
    for args in calls:
        try:
            # both read the issue at a commit of this checkout, the job's worktree of the call
            done = subprocess.run(
                fact_command(["--worktree", "."] + args), env=keeper.env, capture_output=True, text=True
            )
        except OSError as err:
            print(f"land.py: fact not recorded: {args[0]}: {err}", file=sys.stderr)
            recorded = False
            continue
        if done.returncode != 0:
            print(f"land.py: fact not recorded: {args[0]}: {done.stderr.strip()}", file=sys.stderr)
            recorded = False
    return recorded


def refuse(pr: int, reasons: list) -> int:
    for reason in reasons:
        print(f"land.py: refused: {reason}", file=sys.stderr)
    print(f"land.py: #{pr} was not merged", file=sys.stderr)
    return 1


def main(argv: list) -> int:
    parser = argparse.ArgumentParser(
        description="Land a PR as the keeper at the approved head. land.py reads the config of the repository it runs in."
    )
    parser.add_argument("pr", type=int, help="pull request number")
    parser.add_argument("--sha", required=True, help="the head commit the maintainer approved (40 hex characters)")
    parser.add_argument(
        "--base",
        required=True,
        help="the revision whose .mintswarm/config.yaml gives tracker.actions.merge.apps, for example origin/WORK, WORK being the work branch",
    )
    parser.add_argument("--issue", type=int, help="the issue the PR is for; required outside --glossary")
    parser.add_argument("--dry-run", action="store_true", help="check everything, merge nothing")
    parser.add_argument(
        "--glossary",
        action="store_true",
        help="land a glossary PR on its cited source, with no approval steer (see Glossary mode)",
    )
    args = parser.parse_args(argv)

    global BASE, REPO, OWNER, NAME, SOURCE_RE
    try:
        BASE = work_branch()
        REPO = repository()
        OWNER, NAME = REPO.split("/")
        SOURCE_RE = source_re(REPO)
        os.environ["MSW_REPO"] = REPO
        if args.pr <= 0:
            raise UsageError("PR must be a positive number")
        if not SHA_RE.match(args.sha):
            raise UsageError("--sha must be 40 lowercase hex characters")
        try:
            delay = float(os.environ.get("MSW_LAND_RETRY_DELAY", "3"))
        except ValueError:
            raise UsageError("MSW_LAND_RETRY_DELAY must be a number of seconds")
        if delay < 0:
            raise UsageError("MSW_LAND_RETRY_DELAY must not be negative")

        if args.base.startswith("-") or not args.base:
            raise UsageError("--base must name a revision")
        if not args.glossary and (args.issue is None or args.issue <= 0):
            raise UsageError("--issue N is required outside --glossary, a positive number")
        bee_login()
        config = keeper_config(args.base)
        keeper = Keeper(config, mint(config))
        data = pull_settled(keeper, args.pr, delay)
        if not args.glossary:
            head = str((data.get("head") or {}).get("ref") or "")
            # A head outside mintswarm/* is refused by check_pull, naming the branch rule.
            if head.startswith(BRANCH_PREFIX) and not head.startswith(f"{BRANCH_PREFIX}{args.issue}-"):
                raise Refused(
                    f"the head branch {head!r} is not {BRANCH_PREFIX}{args.issue}-...: the PR is not for #{args.issue}"
                )
        reasons = check_pull(data, args.sha, args.glossary)
        reasons += check_runs(keeper, args.sha, args.glossary)
        reasons += check_statuses(keeper, args.sha)
        reasons += check_threads(keeper, args.pr)
        reasons += check_approval(keeper, args.pr, args.sha, data, args.glossary)
        if reasons:
            return refuse(args.pr, reasons)
        if args.dry_run:
            print(f"#{args.pr} at {args.sha} passes every check; nothing merged (--dry-run)")
            return 0
        reasons = recheck(keeper, args.pr, args.sha, data, args.glossary)
        if reasons:
            return refuse(args.pr, reasons)
        merged = merge(keeper, args.pr, args.sha, str(data.get("title") or ""))
        print(f"merged #{args.pr} at {args.sha}")
        print(f"merge_commit_sha: {merged.get('merge_commit_sha')}")
        print(f"merged_by: {(merged.get('merged_by') or {}).get('login')}")
        if not args.glossary and not record_merge(keeper, args.issue, args.base, merged):
            print(f"land.py: #{args.pr} is merged, but a fact was not recorded", file=sys.stderr)
            return NOT_RECORDED
        return 0
    except UsageError as err:
        print(f"land.py: {err}", file=sys.stderr)
        return 2
    except Refused as err:
        print(f"land.py: refused: {err}", file=sys.stderr)
        return 1
    except (RuntimeError, json.JSONDecodeError, OSError, AttributeError, TypeError) as err:
        print(f"land.py: {err}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
