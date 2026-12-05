#!/usr/bin/env python3
"""Re-classify an implementation issue as a plan when its analysis splits it.

    reclassify.py split ISSUE --analysis PATH --analysis-url URL [--base origin/<work branch>] [--dry-run]
    reclassify.py check-parent PARENT [--base origin/<work branch>]

Dogfooding stand-in for the runner's re-classification before decomposition.
Every GitHub call goes through bot-gh.sh, so as the bee, the runner App.

Both subcommands read .mintswarm/config.yaml at the base ref (--base, resolved
with `git rev-parse --verify` in the current directory), never the worktree's
copy: `git show COMMIT:.mintswarm/config.yaml` piped to
`yq -o=json . /dev/stdin`. The issue types are tracker.kinds:

    tracker:
      kinds:
        design:         {issue_type: Design}
        plan:           {issue_type: Plan}
        implementation: {issue_type: Task}

split reads the `split` key of the frontmatter of the analysis at PATH:

    split: {proposed: true, reason: components, components: [agents, docs],
            finding: one line}

It reads the frontmatter through `mintswarm-runner tool frontmatter show`, the
command floor.py's frontmatter_command gives ($MSW_RUST_BIN when it is set,
runner-at-base.sh otherwise; ../plan-approval/floor.py is loaded by path, only
when needed, without writing bytecode), so the domain reader has checked it:
reason is components, other or none, with proposed true it is not none and
finding is not empty, and an absent or null components list reads as none. The
prose is never read. A file that cannot be read, a runner that cannot be run, a
frontmatter the runner refuses, another kind's frontmatter and one without
`split` (as a failed analysis may leave it out) exit 2. URL is the analysis
artifact's html_url and must start with https://github.com/. With proposed
false split prints
`kind: implementation` and writes nothing. Otherwise it reads the issue:

- typed as the plan type already: it lists the issue's comments and, when none
  holds the marker `<!-- mintswarm: reclassified -->`, posts the comment
  below with the implementation type as the old type; either way it prints the
  four lines below with that comment's URL, so a re-run after a failed comment
  finishes the re-classification and a later re-run writes nothing;
- typed as anything but the implementation type (or not typed): exit 2;
- typed as the implementation type: it PATCHes the issue with
  {"type": "<plan type>"} on stdin and checks that the response's type.name
  is the plan type (exit 1 otherwise, with no comment posted), then posts one
  comment with the marker `<!-- mintswarm: reclassified -->`, the old and new
  types, the reason, the components, the finding and the analysis URL.

After a re-classification it prints, one per line:

    kind: plan
    state: Decomposing (re-classified as plan)
    comment: <the comment's html_url>
    package: Re-classified from <old> to <new>: <finding> (<the comment's html_url>)

With --dry-run split reads the issue, prints the lines without the comment's
URL and writes nothing.

check-parent reads the parent and exits 0 when its type is the plan or the
design type; otherwise it exits 1 with
`refusing to file children under #N: type <name or none> is neither Plan nor Design`.

Exits 0 on success or a no-op; 1 on a refusal, or when git, yq or a request
fails or GitHub does not do what was asked; 2 on bad arguments, analysis or
configuration. Standard library only.
"""

import argparse
import importlib.util
import json
import subprocess
import sys
from pathlib import Path

HERE = Path(__file__).resolve().parent
BOT_GH = HERE / "bot-gh.sh"
FLOOR = HERE.parent / "plan-approval" / "floor.py"
CONFIG = ".mintswarm/config.yaml"
MARKER = "<!-- mintswarm: reclassified -->"
STATE = "Decomposing (re-classified as plan)"
KINDS = ("implementation", "plan", "design")


class UsageError(Exception):
    pass


class RunnerError(Exception):
    """floor.py cannot be loaded, or the runner it names cannot be run."""


class FrontmatterError(Exception):
    """The runner refuses the document's frontmatter, or prints no JSON object for it."""


def run(argv: list, data: str = None) -> str:
    try:
        proc = subprocess.run(argv, input=data, capture_output=True, text=True)
    except OSError as exc:
        raise RuntimeError(f"cannot run {argv[0]}: {exc}") from exc
    if proc.returncode != 0:
        raise RuntimeError(f"{' '.join(argv[:2])} failed: {proc.stderr.strip()}")
    return proc.stdout


def issue_types(ref: str) -> dict:
    try:
        commit = run(["git", "rev-parse", "--verify", "--quiet", "--end-of-options", f"{ref}^{{commit}}"]).strip()
    except RuntimeError as exc:
        raise RuntimeError(f"base ref {ref!r} does not resolve to a commit") from exc
    text = run(["git", "show", f"{commit}:{CONFIG}"])
    config = json.loads(run(["yq", "-o=json", ".", "/dev/stdin"], text) or "null")
    if not isinstance(config, dict):
        raise UsageError(f"{CONFIG} at {ref} is not a mapping")
    kinds = (config.get("tracker") or {}).get("kinds") if isinstance(config.get("tracker"), dict) else None
    if not isinstance(kinds, dict):
        raise UsageError(f"tracker.kinds at {ref} must be a mapping")
    types = {}
    for kind in KINDS:
        entry = kinds.get(kind)
        name = entry.get("issue_type") if isinstance(entry, dict) else None
        if not isinstance(name, str) or not name.strip():
            raise UsageError(f"tracker.kinds.{kind}.issue_type at {ref} must be a type name")
        types[kind] = name
    return types


def shown_frontmatter(path: str) -> dict:
    """The frontmatter of the document at path, as `mintswarm-runner tool frontmatter show` prints it.

    The command is floor.py's frontmatter_command, floor.py loaded by path, only when this is called, without
    writing bytecode. Raises RunnerError when floor.py cannot be loaded or the runner cannot be run, and
    FrontmatterError when the runner refuses the frontmatter or prints no JSON object."""
    written = sys.dont_write_bytecode
    sys.dont_write_bytecode = True  # leave no __pycache__ next to floor.py or errors.py
    try:
        spec = importlib.util.spec_from_file_location("msw_plan_floor", FLOOR)
        floor = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(floor)
    except Exception:
        raise RunnerError("cannot load floor.py") from None
    finally:
        sys.dont_write_bytecode = written
    try:
        command = floor.frontmatter_command(path)
    except floor.InputError as err:
        raise RunnerError(err.message) from None
    try:
        shown = subprocess.run(command, capture_output=True)
    except OSError:
        raise RunnerError(f"cannot run {command[0]}") from None
    if shown.returncode != 0:
        detail = shown.stderr.decode("utf-8", "replace").strip()
        raise FrontmatterError(
            f"the frontmatter is not usable: {detail}" if detail else "the frontmatter is not usable"
        )
    try:
        frontmatter = json.loads(shown.stdout.decode("utf-8"))
    except (UnicodeDecodeError, ValueError):
        raise FrontmatterError("the frontmatter is not usable: the runner printed no JSON") from None
    if not isinstance(frontmatter, dict):
        raise FrontmatterError("the frontmatter is not usable: the runner printed no JSON object")
    return frontmatter


def read_split(path: str) -> dict:
    """The analysis's frontmatter split, its components a list; UsageError when there is none to read."""
    try:
        Path(path).read_text(encoding="utf-8")
    except (OSError, UnicodeDecodeError) as exc:
        raise UsageError(f"cannot read the analysis: {exc}") from exc
    try:
        frontmatter = shown_frontmatter(path)
    except (RunnerError, FrontmatterError) as err:
        raise UsageError(f"the analysis: {err}") from None
    if frontmatter.get("artefact") != "analysis":
        raise UsageError(f"the document is a {frontmatter.get('artefact')}, not an analysis")
    split = frontmatter.get("split")
    if not isinstance(split, dict):
        raise UsageError("the analysis frontmatter holds no split")
    return {**split, "components": split.get("components") or []}


def gh(args: list, body: dict = None):
    argv = [str(BOT_GH), "api"] + args
    if body is not None:
        argv += ["--input", "-"]
    return json.loads(run(argv, json.dumps(body) if body is not None else None) or "null")


def type_of(issue) -> str:
    if not isinstance(issue, dict):
        raise RuntimeError("GitHub returned no issue")
    kind = issue.get("type")
    name = kind.get("name") if isinstance(kind, dict) else None
    return name if isinstance(name, str) else None


def comment_body(old: str, new: str, split: dict, url: str) -> str:
    components = ", ".join(f"`{c}`" for c in split["components"]) or "(none named)"
    return "\n".join(
        [
            MARKER,
            f"Re-classified from `{old}` to `{new}`: the analysis proposes splitting this issue,"
            " so it goes to decomposition as a plan issue.",
            "",
            f"- **Reason:** {split['reason']}",
            f"- **Components:** {components}",
            f"- **Finding:** {split['finding']}",
            f"- **Analysis:** {url}",
        ]
    )


def split_issue(number: int, analysis: str, url: str, base: str, dry_run: bool) -> int:
    if not url.startswith("https://github.com/"):
        raise UsageError(f"--analysis-url must be a https://github.com/ URL, not {url!r}")
    split = read_split(analysis)
    if not split["proposed"]:
        print("kind: implementation")
        return 0
    types = issue_types(base)
    current = type_of(gh([f"repos/{{owner}}/{{repo}}/issues/{number}"]))
    if current == types["plan"]:
        print(f"reclassify.py: #{number} is already a {types['plan']} issue", file=sys.stderr)
        old, new = types["implementation"], types["plan"]
        link = marked_comment(number)
        if link is None and dry_run:
            report(old, new, split, None)
            return 0
        if link is None:
            link = post_comment(number, old, new, split, url)
        report(old, new, split, link)
        return 0
    if current != types["implementation"]:
        raise UsageError(
            f"#{number} has type {current or 'none'}, not {types['implementation']}; only an"
            " implementation issue is re-classified"
        )
    old, new = current, types["plan"]
    if dry_run:
        report(old, new, split, None)
        return 0
    patched = gh(["--method", "PATCH", f"repos/{{owner}}/{{repo}}/issues/{number}"], {"type": new})
    if type_of(patched) != new:
        print(
            f"reclassify.py: GitHub did not set #{number}'s type to {new} (it reports"
            f" {type_of(patched) or 'none'}); no comment was posted",
            file=sys.stderr,
        )
        return 1
    report(old, new, split, post_comment(number, old, new, split, url))
    return 0


def comment_url(comment, number: int) -> str:
    link = comment.get("html_url") if isinstance(comment, dict) else None
    if not isinstance(link, str) or not link.startswith("https://github.com/"):
        raise RuntimeError(f"GitHub returned no comment URL for #{number}")
    return link


def marked_comment(number: int):
    """The html_url of the first comment on the issue holding the marker, or None."""
    pages = gh(["--paginate", "--slurp", f"repos/{{owner}}/{{repo}}/issues/{number}/comments"]) or []
    if not isinstance(pages, list) or not all(isinstance(page, list) for page in pages):
        raise RuntimeError(f"GitHub returned no comment list for #{number}")
    for comment in (c for page in pages for c in page):
        body = comment.get("body") if isinstance(comment, dict) else None
        if isinstance(body, str) and MARKER in body:
            return comment_url(comment, number)
    return None


def post_comment(number: int, old: str, new: str, split: dict, url: str) -> str:
    posted = gh(
        ["--method", "POST", f"repos/{{owner}}/{{repo}}/issues/{number}/comments"],
        {"body": comment_body(old, new, split, url)},
    )
    return comment_url(posted, number)


def report(old: str, new: str, split: dict, link) -> None:
    """Print the kind, state, comment and package lines; without a link, no comment line."""
    print("kind: plan")
    print(f"state: {STATE}")
    if link is None:
        print(f"package: Re-classified from {old} to {new}: {split['finding']}")
        return
    print(f"comment: {link}")
    print(f"package: Re-classified from {old} to {new}: {split['finding']} ({link})")


def check_parent(number: int, base: str) -> int:
    types = issue_types(base)
    current = type_of(gh([f"repos/{{owner}}/{{repo}}/issues/{number}"]))
    if current in (types["plan"], types["design"]):
        print(f"#{number} is a {current} issue: children may be filed under it")
        return 0
    print(
        f"refusing to file children under #{number}: type {current or 'none'} is neither"
        f" {types['plan']} nor {types['design']}",
        file=sys.stderr,
    )
    return 1


def default_base() -> str:
    """origin/ and the work branch, read by ../project-setup.py loaded by path; RuntimeError when it cannot be."""
    sys.dont_write_bytecode = True  # leave no __pycache__ next to project-setup.py
    try:
        spec = importlib.util.spec_from_file_location("msw_project_setup", HERE.parent / "project-setup.py")
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
    except Exception:
        raise RuntimeError("cannot load project-setup.py") from None
    try:
        return "origin/" + module.work_branch()
    except module.SetupError as err:
        raise RuntimeError(f"cannot read the work branch: {err}") from None


def main(argv: list) -> int:
    parser = argparse.ArgumentParser(description="Re-classify a split issue as a plan, or check a parent's type.")
    sub = parser.add_subparsers(dest="action", required=True)
    s = sub.add_parser("split", help="re-classify an implementation issue whose analysis proposes a split")
    s.add_argument("number", type=int, help="issue number")
    s.add_argument("--analysis", required=True, help="path to the published analysis.md")
    s.add_argument("--analysis-url", required=True, help="the analysis artifact's html_url")
    s.add_argument("--base", default=None, help="ref to read the config at (default origin/<work branch>)")
    s.add_argument("--dry-run", action="store_true", help="print the lines, change nothing")
    c = sub.add_parser("check-parent", help="refuse a parent that is neither a plan nor a design issue")
    c.add_argument("number", type=int, help="parent issue number")
    c.add_argument("--base", default=None, help="ref to read the config at (default origin/<work branch>)")
    args = parser.parse_args(argv)

    try:
        if getattr(args, "base", "") is None:
            args.base = default_base()
        if args.number <= 0:
            raise UsageError("the issue number must be positive")
        if args.action == "split":
            return split_issue(args.number, args.analysis, args.analysis_url, args.base, args.dry_run)
        return check_parent(args.number, args.base)
    except UsageError as err:
        print(f"reclassify.py: {err}", file=sys.stderr)
        return 2
    except (RuntimeError, json.JSONDecodeError, OSError) as err:
        print(f"reclassify.py: {err}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
