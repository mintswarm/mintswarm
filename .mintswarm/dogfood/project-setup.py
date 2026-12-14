#!/usr/bin/env python3
"""Read the project setup: the dogfood stand-in for the project record.

    project-setup.py work-branch    print the work branch
    project-setup.py repository     print the repository, as owner/name
    project-setup.py diff-check     git diff --check origin/<work branch>...HEAD
    project-setup.py packs-check    mintswarm-runner tool guideline-pack --worktree . check --base origin/<work branch>

The setup is project-setup.yaml beside this script, read from the checkout
and never at a ref, with `yq -o=json . FILE`. It stands in for the project
record (design #892 §4, §5.7) and is a mapping with six keys, each required,
checked in this order:

    project           a non-empty string
    repositories      a non-empty list of {repo_key, repo, work_branch, required_ci}
    trackers          a non-empty list of {tracker_key, repo, role, mapping, target}
    locations         {definitions, settings}, each {repo, ref, path}
    memories          {backend: github-branch, repo, branch}
    decision_tracker  the tracker_key of one of the trackers

A repository's required_ci is optional: the check names github-actions posts
on every pull request into the work branch, [gates] when absent, and [] when
no particular CI check is required. After work_branch it is refused when it is
not a list, then item by item at required_ci[i] when the item is not a string
or is empty.

A tracker's role (tracking or source, tracking when absent), mapping (a
mapping name, default when absent) and target (a tracker key) are optional,
and are checked in that order after its repo. locations.settings is optional:
setup proposes it later, and this reader resolves no settings document.

Each mapping's type is checked first, then its keys: any other key is refused
as `unknown key` at its path, and a value of the wrong type at its own path.
A repo key or tracker key is one path component: not empty, not starting
with `.`, with no `/` or NUL. A repo is `owner/name`: two non-empty parts
without whitespace, split by one `/`. A location path is empty or
`/`-separated segments none of which is empty, `.` or `..`. A branch name
(work_branch, ref, branch) is valid when it does not start with `-`, is not
`HEAD`, and `git check-ref-format refs/heads/<name>` accepts it. After an
entry's own checks, a repo key or tracker key already given is refused at the
entry's key, and a repo already given, compared in ASCII lower case, at its
repo. A mapping name follows the key rule.

After decision_tracker's key, the trackers are checked as a whole: trackers is
refused when none has the tracking role, decision_tracker when it is not one of
the trackers and then when it is a source tracker, and then, tracker by
tracker, trackers[i].target when it is missing on a source tracker, given on a
tracking tracker, not one of the trackers, or a source tracker.

The work branch and the repository are those of the repository entry whose
remote is the checkout's. When the file lists one repository it is that one,
without asking git.
With several, `git -C <this file's directory> remote get-url origin` names
the remote: a trailing `/` and `.git` are dropped, and its last two segments,
split on `/` or `:`, give `owner/name`, matched against each repo ignoring
ASCII case. No origin, or no match, is refused at `repositories`.

This is the one reader of the file outside Rust, where crates/config's
load_project_setup is its schema; the case table
crates/config/tests/conformance/project-setup.json holds both to the same
rules, and .mintswarm/dogfood/github/selftest.sh runs it against this script.

The whitespace and packs-check gates run diff-check and packs-check, which
read the work branch and then run the check against origin/<work branch> from
the current directory, the repository root; common.sh wraps work-branch as
msw_work_branch; and the Python tools load this script by path with
importlib.util, without writing bytecode, and call work_branch() or
repository(), which raise SetupError naming the key path on any failure.
common.sh acts on repository() unless
MSW_REPO is set. load_setup() returns the checked document.

work-branch and repository exit 0 with the value on stdout. diff-check and
packs-check exit with the check's status, or 1 when it cannot be started. All
four exit 2 on a
usage error or when the setup cannot be read, with
`project-setup: <path>: <what>` on stderr, and then run nothing.
"""

import json
import subprocess
import sys
from pathlib import Path

SETUP = Path(__file__).with_name("project-setup.yaml")
USAGE = "usage: project-setup.py work-branch|repository|diff-check|packs-check"
ROOT_KEYS = (
    "project",
    "repositories",
    "trackers",
    "locations",
    "memories",
    "decision_tracker",
)


class SetupError(Exception):
    """The setup cannot be read; `path` is the key path, empty for the file as a whole."""

    def __init__(self, path: str, message: str):
        super().__init__(f"{path}: {message}" if path else message)
        self.path = path
        self.message = message


def valid_branch(name: str) -> bool:
    """Whether NAME is a valid branch name, by git's own rule and the two extra ones."""
    if name.startswith("-") or name == "HEAD":
        return False
    try:
        done = subprocess.run(
            ["git", "check-ref-format", f"refs/heads/{name}"],
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
        )
    except (OSError, ValueError):
        # ValueError: a name with a NUL, which no argv can carry.
        return False
    return done.returncode == 0


def load(path: Path = SETUP) -> dict:
    """The setup file at PATH, as yq reads it."""
    try:
        done = subprocess.run(
            ["yq", "-o=json", ".", str(path)],
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
        )
    except OSError:
        raise SetupError("", f"cannot run yq on {path.name}") from None
    if done.returncode != 0:
        raise SetupError("", f"cannot read {path.name}")
    try:
        return json.loads(done.stdout or "null")
    except ValueError:
        raise SetupError("", f"cannot read {path.name}") from None


def only_keys(mapping: dict, prefix: str, keys: tuple) -> None:
    for key in sorted(mapping):
        if key not in keys:
            raise SetupError(f"{prefix}{key}", "unknown key")


def join(prefix: str, key: str) -> str:
    return f"{prefix}.{key}" if prefix else key


def mapping(value, path: str, message: str = "must be a mapping") -> dict:
    if not isinstance(value, dict):
        raise SetupError(path, message)
    return value


def field(mapping: dict, prefix: str, key: str):
    """The value of KEY in MAPPING, refused at its path when it is missing."""
    if key not in mapping:
        raise SetupError(join(prefix, key), "is missing")
    return mapping[key]


def string(value, path: str) -> str:
    if not isinstance(value, str):
        raise SetupError(path, "must be a string")
    return value


def non_empty_list(value, path: str) -> list:
    if not isinstance(value, list):
        raise SetupError(path, "must be a list")
    if not value:
        raise SetupError(path, "must not be empty")
    return value


def valid_key(key: str) -> bool:
    """Whether KEY is one path component, the rule of repo keys, tracker keys and mapping names."""
    return key != "" and not key.startswith(".") and "/" not in key and "\0" not in key


def owner_and_name(repo: str) -> bool:
    """Whether REPO is `owner/name`: two non-empty parts without whitespace, split by one `/`."""
    owner, slash, name = repo.partition("/")
    if not slash:
        return False
    return all(part and not any(c in part for c in "/ \t\n\r") for part in (owner, name))


def location_path(path: str) -> bool:
    """Whether PATH is empty or `/`-separated segments, none empty, `.` or `..`."""
    return path == "" or all(s not in ("", ".", "..") for s in path.split("/"))


ASCII_LOWER = {c: c + 32 for c in range(ord("A"), ord("Z") + 1)}


def fold(text: str) -> str:
    """TEXT with A-Z in lower case and nothing else changed, as Rust's to_ascii_lowercase."""
    return text.translate(ASCII_LOWER)


def check_branch(value, path: str) -> str:
    name = string(value, path)
    if not valid_branch(name):
        raise SetupError(path, "is not a valid branch name")
    return name


def check_key(value, path: str, what: str) -> str:
    key = string(value, path)
    if not valid_key(key):
        raise SetupError(path, f"is not a {what}")
    return key


def check_repo(value, path: str) -> str:
    repo = string(value, path)
    if not owner_and_name(repo):
        raise SetupError(path, "must be owner/name")
    return repo


def check_required_ci(entry: dict, at: str) -> None:
    """The optional `required_ci` of the repository ENTRY at AT: a list of non-empty strings."""
    if "required_ci" not in entry:
        return
    path = f"{at}.required_ci"
    names = entry["required_ci"]
    if not isinstance(names, list):
        raise SetupError(path, "must be a list")
    for i, name in enumerate(names):
        if string(name, f"{path}[{i}]") == "":
            raise SetupError(f"{path}[{i}]", "must not be empty")


def check_tracker_keys(entry: dict, at: str) -> None:
    """A tracker entry's optional `role`, `mapping` and `target`, in that order."""
    if "role" in entry and string(entry["role"], f"{at}.role") not in ("tracking", "source"):
        raise SetupError(f"{at}.role", "must be tracking or source")
    if "mapping" in entry:
        check_key(entry["mapping"], f"{at}.mapping", "mapping name")
    if "target" in entry:
        check_key(entry["target"], f"{at}.target", "tracker key")


def check_entries(value, path: str, key: str, what: str, noun: str, branch_keys: tuple, tracker: bool = False) -> list:
    """The non-empty list at PATH: each entry a mapping of KEY (a WHAT), `repo` and the
    branch-valued BRANCH_KEYS, with a tracker's optional keys when TRACKER and a repository's
    optional `required_ci` otherwise, and neither its KEY nor its `repo` (a NOUN) given before."""
    entries = non_empty_list(value, path)
    optional = ("role", "mapping", "target") if tracker else ("required_ci",)
    for i, entry in enumerate(entries):
        at = f"{path}[{i}]"
        mapping(entry, at)
        only_keys(entry, f"{at}.", (key, "repo") + branch_keys + optional)
        check_key(field(entry, at, key), f"{at}.{key}", what)
        check_repo(field(entry, at, "repo"), f"{at}.repo")
        for branch in branch_keys:
            check_branch(field(entry, at, branch), f"{at}.{branch}")
        if tracker:
            check_tracker_keys(entry, at)
        else:
            check_required_ci(entry, at)
        earlier = entries[:i]
        if any(e[key] == entry[key] for e in earlier):
            raise SetupError(f"{at}.{key}", f"is a {what} already given")
        if any(fold(e["repo"]) == fold(entry["repo"]) for e in earlier):
            raise SetupError(f"{at}.repo", f"is a {noun} already given")
    return entries


def check_location(value, path: str) -> None:
    location = mapping(value, path)
    only_keys(location, f"{path}.", ("repo", "ref", "path"))
    check_repo(field(location, path, "repo"), f"{path}.repo")
    check_branch(field(location, path, "ref"), f"{path}.ref")
    if not location_path(string(field(location, path, "path"), f"{path}.path")):
        raise SetupError(
            f"{path}.path",
            "is not empty or a relative path without empty, `.` or `..` segments",
        )


def load_setup(path: Path = SETUP) -> dict:
    """The setup at PATH, checked as load_project_setup checks it; SetupError if refused."""
    setup = mapping(load(path), "", "the project setup must be a mapping")
    only_keys(setup, "", ROOT_KEYS)
    project = string(field(setup, "", "project"), "project")
    if project == "":
        raise SetupError("project", "must not be empty")

    check_entries(
        field(setup, "", "repositories"),
        "repositories",
        "repo_key",
        "repo key",
        "repository",
        ("work_branch",),
    )
    trackers = check_entries(
        field(setup, "", "trackers"), "trackers", "tracker_key", "tracker key", "tracker", (), tracker=True
    )
    locations = mapping(field(setup, "", "locations"), "locations")
    only_keys(locations, "locations.", ("definitions", "settings"))
    check_location(field(locations, "locations", "definitions"), "locations.definitions")
    if "settings" in locations:
        check_location(locations["settings"], "locations.settings")
    memories = mapping(field(setup, "", "memories"), "memories")
    only_keys(memories, "memories.", ("backend", "repo", "branch"))
    if string(field(memories, "memories", "backend"), "memories.backend") != "github-branch":
        raise SetupError("memories.backend", "must be github-branch")
    check_repo(field(memories, "memories", "repo"), "memories.repo")
    check_branch(field(memories, "memories", "branch"), "memories.branch")
    decision = check_key(field(setup, "", "decision_tracker"), "decision_tracker", "tracker key")
    roles = {tracker["tracker_key"]: tracker.get("role", "tracking") for tracker in trackers}
    if "tracking" not in roles.values():
        raise SetupError("trackers", "has no tracker with the tracking role")
    if decision not in roles:
        raise SetupError("decision_tracker", "is not one of the trackers")
    if roles[decision] == "source":
        raise SetupError("decision_tracker", "is a source tracker")
    for i, tracker in enumerate(trackers):
        check_target(tracker, roles, f"trackers[{i}].target")
    return setup


def check_target(tracker: dict, roles: dict, path: str) -> None:
    """TRACKER's target against its role: a source tracker names a tracking tracker of ROLES,
    and a tracking tracker names none."""
    source = tracker.get("role", "tracking") == "source"
    target = tracker.get("target")
    if target is None:
        if source:
            raise SetupError(path, "is missing on a source tracker")
        return
    if not source:
        raise SetupError(path, "is given on a tracking tracker")
    if target not in roles:
        raise SetupError(path, "is not one of the trackers")
    if roles[target] == "source":
        raise SetupError(path, "is a source tracker")


def origin_repo(directory: Path) -> str:
    """The `owner/name` of the origin remote of the checkout at DIRECTORY, or ""."""
    try:
        done = subprocess.run(
            ["git", "-C", str(directory), "remote", "get-url", "origin"],
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
        )
    except OSError:
        return ""
    if done.returncode != 0:
        return ""
    url = done.stdout.strip().rstrip("/")
    if url.endswith(".git"):
        url = url[: -len(".git")]
    parts = url.replace(":", "/").split("/")
    if len(parts) < 2 or not parts[-2] or not parts[-1]:
        return ""
    return f"{parts[-2]}/{parts[-1]}"


def repository_entry(path: Path = SETUP) -> dict:
    """The checkout's entry under `repositories` in the setup at PATH: the only one, else
    the one whose repo is the origin's ignoring ASCII case; SetupError when it cannot be
    read or no repository is the checkout's."""
    repositories = load_setup(path)["repositories"]
    if len(repositories) == 1:
        return repositories[0]
    origin = origin_repo(Path(path).parent)
    if not origin:
        raise SetupError("repositories", "the checkout has no origin to choose by")
    for entry in repositories:
        if fold(entry["repo"]) == fold(origin):
            return entry
    raise SetupError("repositories", f"no repository is the checkout's origin {origin}")


def work_branch(path: Path = SETUP) -> str:
    """The work branch of the checkout's repository in the setup at PATH; SetupError as
    repository_entry."""
    return repository_entry(path)["work_branch"]


def repository(path: Path = SETUP) -> str:
    """The checkout's repository, as owner/name, in the setup at PATH; SetupError as
    repository_entry."""
    return repository_entry(path)["repo"]


def check_command(action: str, name: str) -> list:
    """The argv of the check ACTION names, against origin/NAME."""
    if action == "diff-check":
        return ["git", "diff", "--check", f"origin/{name}...HEAD"]
    return [
        "build/target/debug/mintswarm-runner",
        "tool",
        "guideline-pack",
        "--worktree",
        ".",
        "check",
        "--base",
        f"origin/{name}",
    ]


def main(argv: list) -> int:
    if len(argv) != 1 or argv[0] not in ("work-branch", "repository", "diff-check", "packs-check"):
        sys.stderr.write(USAGE + "\n")
        return 2
    try:
        name = repository() if argv[0] == "repository" else work_branch()
    except SetupError as e:
        sys.stderr.write(f"project-setup: {e}\n")
        return 2
    if argv[0] in ("work-branch", "repository"):
        sys.stdout.write(name + "\n")
        return 0
    sys.stdout.flush()
    try:
        return subprocess.run(check_command(argv[0], name)).returncode
    except OSError:
        sys.stderr.write(f"project-setup: cannot run the {argv[0]} check\n")
        return 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
