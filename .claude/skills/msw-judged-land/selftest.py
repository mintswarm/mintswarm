#!/usr/bin/env python3
"""Offline self-test of the session skills; the `session-skills-selftest` gate runs it.

    python3 -I .claude/skills/msw-judged-land/selftest.py

It checks, with no network and no credential:

- `preconditions.py` (loaded by path from this directory): every case of the landing, plan,
  approval and decomposition checks, each refusal by its `refused:` code alone, never its wording,
  with the `related-stop` refusal of a plan or a decomposition whose related list holds a
  `duplicate` or `contradicts` row, with or without its question; and `maintainer.py`'s output
  form;
- `package.py band` and `preconditions.py decomposition` on assessments whose envelope is in their
  frontmatter, read through `tool frontmatter show`: an envelope without `hard_triggers`, a
  frontmatter the tool refuses and a document with no frontmatter;
- the factory-branch refusal of `common.sh`, in temporary repositories;
- the skills' structure: each `msw-*` directory's `SKILL.md`, its name, invocation and
  `allowed-tools`; the helper ownership map `MSW_HELPERS` of `common.sh`; how every script
  sources `common.sh` and reaches helpers and dogfood scripts; and that every refusal goes
  through `msw_refuse` or the codes of `preconditions.py`;
- the own-helpers runs: a copy of the skills in a temporary repository A, run by absolute path
  from a decoy directory B whose helpers print a marker, refuses with A's code and never runs B's;
- the coverage of the session procedures and the scripts the skills replace;
- `post-review.sh`'s round check and its `no-result-record` refusal; a full run that exits 0 and
  runs, in order, `tool job-inputs`, the publish, `fmt-review.py`'s `tool frontmatter show` and
  `render`, the posts and `tool keep-round`, and posts nothing for a round a review already names;
  and `fmt-review.py`'s summary, findings section and inline comments, which come from the
  frontmatter's findings alone, a fenced findings list in the prose never posted;
- `resolve-threads.sh fixed`, which reads each address artefact by the number of the binding line
  `address.sh` recorded in the job's `address-bindings` (each number once, a number with no
  artefact skipped, no file a single line and every thread open), resolves a
  thread whose finding an address round's frontmatter `responses` marks fixed, leaves the others
  open, leaves every thread of a round whose frontmatter does not read open while it carries on
  with the other rounds, and skips an address artefact without an `# Address round N:` title;
- `address.sh`, which appends the `address-artefact` step's binding line to `address-bindings`,
  also when a later step fails;
- `msw_parent_artefacts`, which hands a child job the artefacts its parent's keeper approval
  records bind, read by number, on the rules crate's approval-record fixture, and ignores a record
  by anyone else;
- `judged-land.sh`'s landing record URL, read from the binding line landing-post keeps, in the
  keeper's review and steer, and its `no-landing-record` refusal without that file, before any
  fetch or tracker call;
- the facts the skills record, through the real `msw_fact` and a stubbed `msw_tool` that logs
  each `tool fact` call as a JSON line and can be made to fail its Nth call: `package-request.sh`,
  `pr-ready.sh`, `record-approval.sh` (with the watcher's exit 3 and 1 through the real
  `preconditions.py`), `land.sh` (with `land.py`'s exit 3 and 1 through the real `finish.sh`) and
  `file-children.py` through the seam, on a decomposition whose children are in its frontmatter,
  with a sibling dependency and an external wait, its issue bodies holding the keyed sections
  with their headings shifted up two levels; the package bodies of `plan-package.sh` and
  `judged-decomposition.sh` hold the related list `tool frontmatter render --key related` prints,
  which the stubbed `msw_tool` answers with the real binary when it has one, else with a fixed
  table; those package bodies also open with the digest line and, from the third line, the
  binding list built from the stubbed publish helper's binding lines (plan, analysis and
  decision; decomposition and analysis); `judged-decomposition.sh` on a decomposition with a
  duplicate row refuses `related-stop`, posting nothing and recording no fact; and both scripts
  fail on a job without `inputs/artefacts/analysis.result.json`, publishing, posting and
  recording nothing;
- `.claude/settings.json`: its top-level keys are only `permissions`, holding only the allow list,
  and `extraKnownMarketplaces`, with no `enabledPlugins`; and its allow list;
- a scan of every tracked file under `.claude/` but this one for home and scratch paths, personal
  tokens, digit runs, GitHub node ids and CODEOWNERS logins.

With MSW_IMPL=rust and MSW_RUST_BIN a mintswarm-runner binary, it runs only the fact cases, the
`file-children.py` cases, and the band and decomposition-precondition cases, which then read the
frontmatter through that binary. It passes `fact request` and `fact decision` to that binary on a
temporary MINTSWARM_JOURNAL seeded with real `stage_run_started` and `confidence_scored` lines,
then reads each line's eventName and attribute keys; `root` and `append --issue`, which read the
tracker, stay logged only. `file-children.py` reads the frontmatter through that binary's
`tool frontmatter show`; without MSW_IMPL=rust, the fake runner answers it from a JSON file, and a
fake `frontmatter show` answers the band, plan-precondition and decomposition-precondition cases
from the document's JSON frontmatter, refusing one without an envelope on a complete assessment or
landing, with an unknown band, or a complete plan without a footprint.

Prints one `ok` or `FAIL` line per check, and exits 1 when any check fails.
"""

import contextlib
import hashlib
import importlib.util
import io
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

sys.dont_write_bytecode = True
HERE = Path(__file__).resolve().parent
SKILLS = HERE.parent
ROOT = SKILLS.parents[1]
SELF = Path(__file__).resolve()
MERGING = ("msw-judged-land", "msw-land", "msw-record-approval", "msw-judged-plan", "msw-judged-decomposition")
NON_MERGING = (
    "msw-new-job",
    "msw-save-output",
    "msw-commit",
    "msw-plan-package",
    "msw-ship",
    "msw-address",
    "msw-post-review",
    "msw-pr-ready",
    "msw-package-request",
    "msw-landing-pre",
    "msw-landing-post",
)
# The session procedures the issue names, and the further ones, each to its skill.
PROCEDURES = {
    "new job": "msw-new-job",
    "save a stage output": "msw-save-output",
    "post a review round": "msw-post-review",
    "address round": "msw-address",
    "ship": "msw-ship",
    "landing preparation": "msw-landing-pre",
    "landing post": "msw-landing-post",
    "judged land": "msw-judged-land",
    "record a plan approval": "msw-record-approval",
    "plan package": "msw-plan-package",
    "judged plan": "msw-judged-plan",
    "commit": "msw-commit",
    "pr ready": "msw-pr-ready",
    "land, with its glossary mode": "msw-land",
    "judged decomposition": "msw-judged-decomposition",
    "record a hand-posted package": "msw-package-request",
}
# The session's hand-written scripts and helpers, each to the checked-in file that replaces it.
REPLACED = {
    "new-job.sh": "msw-new-job/new-job.sh",
    "refresh-issue.sh": "msw-new-job/new-job.sh",
    "msw-set.sh": "msw-new-job/common.sh",
    "save-plan.sh": "msw-save-output/save-output.sh",
    "save-analysis.sh": "msw-save-output/save-output.sh",
    "post-pending.sh": "msw-post-review/post-review.sh",
    "post-review.sh": "msw-post-review/post-review.sh",
    "post-inline.sh": "msw-post-review/fmt-review.py",
    "fmt-review.py": "msw-post-review/fmt-review.py",
    "keep.sh": "msw-post-review/keep.sh",
    "address.sh": "msw-address/address.sh",
    "rebase-round.sh": "msw-address/address.sh",
    "ship-ci.sh": "msw-ship/ship.sh",
    "deps.sh": "msw-ship/deps.sh",
    "landing-pre.sh": "msw-landing-pre/landing-pre.sh",
    "landing-post.sh": "msw-landing-post/landing-post.sh",
    "judged-land.sh": "msw-judged-land/judged-land.sh",
    "record-approval.sh": "msw-record-approval/record-approval.sh",
    "plan-approval.sh": "msw-plan-package/plan-package.sh",
    "plan-approval-widened.sh": "msw-plan-package/plan-package.sh",
    "conf.py": "msw-plan-package/package.py",
    "hits.py": "msw-plan-package/package.py",
    "tldr.py": "msw-plan-package/package.py",
    "resolve-fixed.sh": "msw-land/resolve-threads.sh",
    "resolve-accepted.sh": "msw-land/resolve-threads.sh",
    "merge.sh": "msw-land/land.sh",
    "commit.sh": "msw-commit/commit.sh",
    "pr-ready.sh": "msw-pr-ready/pr-ready.sh",
    "judged-decomp.sh": "msw-judged-decomposition/judged-decomposition.sh",
    "file-children.py": "msw-judged-decomposition/file-children.py",
}
SOURCE_LINE = 'source "$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)/../msw-new-job/common.sh"'
HERMETIC = dict(os.environ, GIT_CONFIG_GLOBAL=os.devnull, GIT_CONFIG_NOSYSTEM="1")
for _name in ("MSW_RUST_BIN", "MINTSWARM_JOURNAL", "MSW_IMPL", "MSW_TOKEN", "MSW_REPO", "MSW_WORK_BRANCH"):
    HERMETIC.pop(_name, None)
# With MSW_IMPL=rust: the real binary request and decision run on, and the journal they write.
REAL = {}
for _name in (
    "MSW_WORK_BRANCH",
    "MSW_SETUP_REPO",
    "MSW_REPO",
    "MSW_TOKEN",
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_INDEX_FILE",
):
    HERMETIC.pop(_name, None)

failures = []


def check(name: str, ok: bool, detail: str = ""):
    print(("ok " if ok else "FAIL ") + name + ("" if ok else f": {detail}"))
    if not ok:
        failures.append(name)


def load(name: str, path: Path):
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


P = load("msw_preconditions", HERE / "preconditions.py")


def run(argv: list) -> tuple:
    """preconditions.main(argv): the exit code, stdout and the refusal code."""
    out, err = io.StringIO(), io.StringIO()
    with contextlib.redirect_stdout(out), contextlib.redirect_stderr(err):
        code = P.main(argv)
    refused = re.search(r"^refused: (\S+)$", err.getvalue(), re.M)
    return code, out.getvalue(), refused.group(1) if refused else None


def expect(name: str, argv: list, refusal: str = None):
    code, _, refused = run(argv)
    if refusal is None:
        check(name, code == 0, f"exit {code}, refused {refused}")
    else:
        wanted = 2 if refusal == "usage" else 1
        check(name, code == wanted and refused == refusal, f"exit {code}, refused {refused}, wanted {refusal}")


def write(directory: Path, name: str, data) -> str:
    path = directory / name
    path.write_text(data if isinstance(data, str) else json.dumps(data))
    return str(path)


HEAD = "a" * 40
BASE = "b" * 40


def floor(*hits: str, reasons: dict = None) -> dict:
    rules = [{"rule": "footprint", "result": "clean", "reasons": []}]
    rules += [{"rule": h, "result": "hit", "reasons": (reasons or {}).get(h, ["x"])} for h in hits]
    return {"status": "usable", "problems": [], "rules": rules, "not_evaluated": []}


def judgement(confidence=92, triggers=()) -> dict:
    return {"status": "usable", "problems": [], "confidence": confidence, "hard_triggers": list(triggers)}


def plan_judgement(confidence=92) -> dict:
    """A plan decision record's judgement layer: the assessment artefact by its number."""
    return dict(judgement(confidence), artefact=7)


def landing_record(hits=(), confidence=92, triggers=(), tool=P.LANDING_TOOL, head=HEAD) -> dict:
    return {
        "tool": tool,
        "version": 5,
        "subject": {"head": {"commit": head}},
        "layers": {"floor": floor(*hits), "judgement": judgement(confidence, triggers)},
    }


def test_landing(tmp: Path):
    checks = write(tmp, "checks.json", [{"bucket": "pass", "name": "a"}, {"bucket": "skipping", "name": "b"}])
    changed = write(tmp, "changed", "crates/runner/src/lib.rs\n")

    def full(name, rec, refusal=None, checks_file=checks, exit_="0", changed_file=changed, head=HEAD):
        record = write(tmp, "landing.json", rec)
        argv = ["landing", "--record", record, "--checks", checks_file, "--checks-exit", exit_]
        expect(f"landing {name}", argv + ["--changed", changed_file, "--head", head], refusal)

    def only(name, rec, refusal=None):
        expect(
            f"landing --record-only {name}",
            ["landing", "--record", write(tmp, "only.json", rec), "--record-only"],
            refusal,
        )

    full("clean record passes", landing_record())
    full("waived require-human-components passes", landing_record(hits=("require-human-components",)))
    full("waived credentials trigger passes", landing_record(triggers=("credentials",)))
    for hit in ("undeclared-files", "protected", "checks", "review", "steers"):
        full(f"{hit} hit refuses", landing_record(hits=(hit,)), "floor-hit")
    for trigger in ("outside-footprint", "weakens-safeguard", "made-up-trigger"):
        full(f"{trigger} trigger refuses", landing_record(triggers=(trigger,)), "hard-trigger")
    for confidence in (79, None, True):
        full(f"confidence {confidence!r} refuses", landing_record(confidence=confidence), "low-confidence")
    full("another head refuses", landing_record(head="c" * 40), "head-mismatch")
    full("another tool refuses", landing_record(tool="mintswarm-landing-floor"), "record-tool")
    full("no checks refuse", landing_record(), "checks-not-green", checks_file=write(tmp, "none.json", []))
    for bucket in ("pending", "fail"):
        bad = write(tmp, f"{bucket}.json", [{"bucket": "pass", "name": "a"}, {"bucket": bucket, "name": "b"}])
        full(f"a {bucket} check refuses", landing_record(), "checks-not-green", checks_file=bad)
    full("a non-zero checks status refuses", landing_record(), "checks-not-green", exit_="8")
    full("no changed path refuses", landing_record(), "no-changes", changed_file=write(tmp, "empty", ""))
    for entry in P.PROTECTED:
        path = entry + "x.txt" if entry.endswith("/") else entry
        full(
            f"a change to {path} refuses", landing_record(), "protected-path", changed_file=write(tmp, "p", path + "\n")
        )
    full("unreadable record refuses", "{not json", "unreadable-input")
    only("clean record passes", landing_record())
    only("79 refuses", landing_record(confidence=79), "low-confidence")
    only("hit refuses", landing_record(hits=("steers",)), "floor-hit")
    only("trigger refuses", landing_record(triggers=("weakens-safeguard",)), "hard-trigger")
    expect("landing usage", ["landing", "--record"], "usage")


def related_rows(*rows) -> list:
    """Related rows, each (item, relation)."""
    return [{"item": item, "relation": relation, "evidence": "A case."} for item, relation in rows]


def plan_text(files=("crates/runner/src/lib.rs",), questions=(), related=None) -> str:
    """A plan whose frontmatter, written as one JSON object, which is YAML, holds its questions, a footprint of
    `files`, a size, empty glossary changes and, when given, the related rows."""
    footprint = {"files": list(files), "new_files": [], "estimated_lines": 1, "production_lines": 1}
    frontmatter = {
        "status": "needs_input" if questions else "complete",
        "artefact": "plan",
        "questions": list(questions),
        "reason": "",
        "footprint": footprint,
        "size": {"value": "XS", "reasons": ["A generated case."]},
        "glossary": {"terms": [], "remove": []},
    }
    if related is not None:
        frontmatter["related"] = related
    return f"---\n{json.dumps(frontmatter)}\n---\n# Plan: x\n"


@contextlib.contextmanager
def show_with(binary: str):
    """MSW_RUST_BIN set to binary for the in-process preconditions.py runs inside."""
    saved = os.environ.get("MSW_RUST_BIN")
    os.environ["MSW_RUST_BIN"] = binary
    try:
        yield
    finally:
        if saved is None:
            os.environ.pop("MSW_RUST_BIN")
        else:
            os.environ["MSW_RUST_BIN"] = saved


def test_plan(tmp: Path):
    with show_with(show_binary(tmp)):
        plan_cases(tmp)


def plan_cases(tmp: Path):
    question = "Which store keeps the keys?"
    long_ = "Which store keeps the keys " + "and which of the rotation schedules applies to each of them " * 4 + "?"
    keeper, bee, cutover = "keeper-app[bot]", "bee-app[bot]", "2026-12-01T00:00:00Z"
    written = {
        "plan": [{"kind": "must_decide", "question": question}, {"kind": "must_decide", "question": long_}],
        "analysis": [{"kind": "recommended", "question": question}],
    }

    def case(
        name,
        refusal=None,
        hits=("require-human-paths",),
        confidence=92,
        text=None,
        comments=(),
        sha=None,
        base=BASE,
        reasons=None,
        records=written,
        version=5,
    ):
        text = plan_text() if text is None else text
        plan = write(tmp, "plan.md", text)
        analysis = write(tmp, "analysis.md", "# Analysis\n")
        for what in ("plan", "analysis"):
            (tmp / f"{what}.result.json").unlink(missing_ok=True)
            if records is not None and what in records:
                write(tmp, f"{what}.result.json", {"questions": records[what]})
        digest = sha or hashlib.sha256(text.encode()).hexdigest()
        rec = {
            "tool": P.PLAN_TOOL,
            "version": version,
            "subject": {"plan": {"sha256": digest}, "base": {"commit": BASE}},
            "layers": {"floor": floor(*hits, reasons=reasons), "judgement": plan_judgement(confidence)},
        }
        argv = ["plan", "--record", write(tmp, "decision.json", rec), "--plan", plan, "--analysis", analysis]
        argv += ["--base", base, "--qa", write(tmp, "qa.json", [list(comments)]), "--keeper", keeper]
        expect(f"plan {name}", argv + ["--bee", bee, "--cutover", cutover], refusal)

    def qa(author, body, created="2026-12-02T10:00:00Z"):
        return {"user": {"login": author}, "body": body, "created_at": created}

    record = f"<!-- mintswarm: steer -->\n**Q&A record**\n\n| {question} | a | **a** |\n"
    case("waived require-human hit passes")
    case("a version 4 plan decision record refuses", "record-tool", version=4)
    asked = {"blocking-questions": [f"plan: blocking question (must_decide): {question}"]}
    case("keeper Q&A record answers", hits=("blocking-questions",), reasons=asked, comments=[qa(keeper, record)])
    case(
        "bee record before the cut-over answers",
        hits=("blocking-questions",),
        reasons=asked,
        comments=[qa(bee, record, "2026-11-30T10:00:00Z")],
    )
    blocking = ("blocking-questions",)
    for hit in ("component-scope", "limit-files", "external-steps", "gate-changes"):
        case(f"{hit} hit refuses", "floor-hit", hits=(hit,))
    case(
        "bee record after the cut-over refuses",
        "unanswered-question",
        hits=blocking,
        reasons=asked,
        comments=[qa(bee, record)],
    )
    case(
        "another author refuses", "unanswered-question", hits=blocking, reasons=asked, comments=[qa("someone", record)]
    )
    case(
        "a record without the marker refuses",
        "unanswered-question",
        hits=blocking,
        reasons=asked,
        comments=[qa(keeper, record[26:])],
    )
    paraphrase = record.replace(question, "Where are the keys kept?")
    case(
        "a paraphrased question refuses",
        "unanswered-question",
        hits=blocking,
        reasons=asked,
        comments=[qa(keeper, paraphrase)],
    )
    in_analysis = {"blocking-questions": [f"analysis: blocking question (recommended): {question}"]}
    case(
        "an analysis question a keeper record answers passes",
        hits=blocking,
        reasons=in_analysis,
        comments=[qa(keeper, record)],
    )
    case("an unanswered analysis question refuses", "unanswered-question", hits=blocking, reasons=in_analysis)
    case("no question in the reasons refuses", "unanswered-question", hits=blocking, reasons={"blocking-questions": []})
    cut = " ".join(long_.split())[:200]
    long_asked = {"blocking-questions": [f"plan: blocking question (must_decide): {cut}"]}
    long_record = f"<!-- mintswarm: steer -->\n**Q&A record**\n\n| {long_} | a | **a** |\n"
    case(
        "a question over 200 characters answered in full passes",
        hits=blocking,
        reasons=long_asked,
        comments=[qa(keeper, long_record)],
    )
    case(
        "a question over 200 characters answered only as the floor cut it refuses",
        "unanswered-question",
        hits=blocking,
        reasons=long_asked,
        comments=[qa(keeper, long_record.replace(long_, cut))],
    )
    case(
        "a reason no question of its document gives refuses",
        "unanswered-question",
        hits=blocking,
        reasons={"blocking-questions": ["plan: blocking question (recommended): Which store keeps the keys?"]},
        comments=[qa(keeper, record)],
    )
    fronted = plan_text(
        questions=[{"id": "q1", "kind": "must_decide", "question": question, "why": "x", "shape": "open"}]
    )
    case(
        "without a record the question comes from the frontmatter",
        hits=blocking,
        text=fronted,
        reasons=asked,
        comments=[qa(keeper, record)],
        records=None,
    )
    unusable = {"blocking-questions": ["plan: the frontmatter is not usable"]}
    case(
        "an unusable frontmatter reason refuses",
        "unanswered-question",
        hits=blocking,
        reasons=unusable,
        comments=[qa(keeper, record)],
    )
    case("another plan's digest refuses", "digest-mismatch", sha="0" * 64)
    case("another base refuses", "base-mismatch", base="c" * 40)
    case("confidence 79 refuses", "low-confidence", confidence=79)
    case("a protected footprint file refuses", "protected-path", text=plan_text([".claude/skills/msw-land/land.sh"]))
    no_footprint = plan_text().replace('"footprint"', '"unused"')
    case("a plan the tool refuses", "unreadable-input", text=no_footprint)
    # A duplicate or contradicts row goes to a person, whether or not its question is answered.
    named = {"id": "q1", "kind": "must_decide", "question": "Is #12 the same change?", "why": "x", "shape": "open"}
    named_asked = {"blocking-questions": ["plan: blocking question (must_decide): Is #12 the same change?"]}
    named_record = "<!-- mintswarm: steer -->\n**Q&A record**\n\n| Is #12 the same change? | a | **a** |\n"
    for relation in ("duplicate", "contradicts"):
        rows = related_rows(("#12", relation))
        case(
            f"a {relation} row without its question refuses",
            "related-stop",
            hits=blocking,
            text=plan_text(related=rows),
            reasons={"blocking-questions": [f"plan: {relation} #12: no must_decide question names it"]},
            records=None,
        )
        case(
            f"a {relation} row with its answered question refuses",
            "related-stop",
            hits=blocking,
            text=plan_text(questions=[named], related=rows),
            reasons=named_asked,
            comments=[qa(keeper, named_record)],
            records=None,
        )
    case("an empty related list passes", text=plan_text(related=[]))
    case("an overlaps row passes", text=plan_text(related=related_rows(("#12", "overlaps"))))
    case("a plan whose frontmatter does not read refuses", "unreadable-input", text="# Plan: x\n")


def test_approval(tmp: Path):
    sha, pkg = "d" * 64, "https://example.invalid/pkg"

    def watch(name, lines, refusal=None, exit_="0", digest=sha):
        argv = ["approval", "--issue", "7", "--hand-set"]
        argv += ["--sha", digest, "--watch", write(tmp, "watch.txt", "\n".join(lines) + "\n"), "--watch-exit", exit_]
        expect(f"approval {name}", argv, refusal)

    watch("hand-set line passes", [f"hand-set #7 by owner package {pkg} sha256 {sha}"])
    watch("no line refuses", [], "no-approval-line")
    watch("an approve line is not a hand-set line", [f"approve #7 comment 42 by owner package {pkg} sha256 {sha}"],
          "no-approval-line")  # fmt: skip
    watch("another issue refuses", [f"hand-set #8 by owner package {pkg} sha256 {sha}"], "no-approval-line")
    watch("another digest refuses", [f"hand-set #7 by owner package {pkg} sha256 {'e' * 64}"], "digest-mismatch")
    line = [f"hand-set #7 by owner package {pkg} sha256 {sha}"]
    watch("--watch-exit 0 passes", line)
    watch("--watch-exit 1 refuses", line, "watcher-failed", exit_="1")
    watch("--watch-exit 2 refuses", line, "watcher-failed", exit_="2")
    watch("--watch-exit 3 passes: the lines stand, a fact was not recorded", line, exit_="3")
    watch("a failed watcher refuses", [], "watcher-failed", exit_="1")
    code, out, _ = run(
        ["approval", "--issue", "7", "--hand-set", "--sha", sha, "--watch",
         write(tmp, "w.txt", f"hand-set #7 by owner package {pkg} sha256 {sha}\n"), "--watch-exit", "0"]
    )  # fmt: skip
    check("approval prints the login and the package", code == 0 and out == f"owner\n{pkg}\n", repr(out))
    expect("approval the watcher --comment form is gone",
           ["approval", "--issue", "7", "--comment", "42", "--sha", sha, "--watch", write(tmp, "w.txt", ""),
            "--watch-exit", "0"], "usage")  # fmt: skip

    def comment(
        name, refusal=None, login="Owner", kind="User", created="2026-12-02T10:00:00Z", edited=None, body="approve",
        of="decomposition",
    ):  # fmt: skip
        data = {
            "user": {"login": login, "type": kind},
            "created_at": created,
            "updated_at": edited or created,
            "body": body,
        }
        package = {"created_at": "2026-12-01T10:00:00Z", "html_url": pkg}
        package["body"] = f"x\n{of.capitalize()} sha256: {sha}\n"
        argv = ["approval", "--kind", of, "--comment-json", write(tmp, "c.json", data)]
        argv += ["--package-json", write(tmp, "p.json", package), "--owner", "owner", "--permission", "admin"]
        code, out, refused = run(argv)
        if refusal is None:
            check(f"approval --kind {of} {name}", code == 0 and out == f"{login}\n{pkg}\n{sha}\n", f"{code} {refused}")
        else:
            check(f"approval --kind {of} {name}", code == 1 and refused == refusal, f"exit {code}, refused {refused}")

    comment("approve by the owner passes")
    comment("/approve-plan refuses", "not-approve", body="/approve-plan")
    comment("approve by the owner passes", of="plan")
    comment("Approve in any case passes", body="Approve\nlooks good", of="plan")
    comment("/approve-plan passes", body="/approve-plan", of="plan")
    comment("another first line refuses", "not-approve", body="changes\napprove", of="plan")
    comment("an edited comment refuses", "comment-edited", edited="2026-12-02T11:00:00Z", of="plan")
    comment("a comment before the package refuses", "comment-before-package", created="2026-11-30T10:00:00Z", of="plan")
    comment("another author refuses", "approver-not-owner", login="someone", of="plan")
    comment("/approve-plan refuses for a design", "not-approve", body="/approve-plan", of="design")
    comment("another author refuses", "approver-not-owner", login="someone")
    comment("a bot refuses", "approver-bot", login="owner[bot]", kind="Bot")
    comment("an edited comment refuses", "comment-edited", edited="2026-12-02T11:00:00Z")
    comment("a comment before the package refuses", "comment-before-package", created="2026-11-30T10:00:00Z")
    comment("another first line refuses", "not-approve", body="changes\napprove")
    data = {"user": {"login": "owner", "type": "User"}, "created_at": "2026-12-02T10:00:00Z", "body": "approve"}
    data["updated_at"] = data["created_at"]
    package = {"created_at": "2026-12-01T10:00:00Z", "html_url": pkg, "body": f"x\nDecomposition sha256: {sha}\n"}
    argv = ["approval", "--kind", "decomposition", "--comment-json", write(tmp, "c.json", data)]
    argv += ["--package-json", write(tmp, "p.json", package), "--owner", "owner", "--permission", "read"]
    expect("approval --kind read permission refuses", argv, "approver-no-write")


FAKE_SHOW = r"""#!/usr/bin/env bash
# tool frontmatter show PATH: the document's frontmatter, written as one JSON object, refused (exit 2)
# when it is not one, when a complete assessment or landing has no envelope, when the envelope's band is
# unknown, or when a complete plan has no footprint.
exec python3 -I -c '
import json, sys
lines = open(sys.argv[1], encoding="utf-8").read().split("\n")
if lines[0] != "---" or "---" not in lines[1:]:
    sys.exit(2)
try:
    shown = json.loads("\n".join(lines[1 : lines.index("---", 1)]))
except ValueError:
    sys.exit(2)
envelope = shown.get("envelope") if isinstance(shown, dict) else None
if not isinstance(shown, dict):
    sys.exit(2)
complete = shown.get("status") == "complete"
if complete and shown.get("artefact") in ("assessment", "landing") and envelope is None:
    sys.exit(2)
if complete and shown.get("artefact") == "plan" and not isinstance(shown.get("footprint"), dict):
    sys.exit(2)
bands = ("blocked", "uncertain", "needs-review", "likely-safe", "safe")
if envelope is not None and envelope.get("band") not in bands:
    sys.exit(2)
print(json.dumps(shown))
' "$4"
"""


def show_binary(tmp: Path) -> str:
    """The binary `tool frontmatter show` runs on: the real one under MSW_IMPL=rust, else FAKE_SHOW."""
    if REAL:
        return REAL["MSW_STUB_REAL"]
    fake = tmp / "fake-show"
    fake.write_text(FAKE_SHOW)
    fake.chmod(0o755)
    return str(fake)


def assessment_document(envelope) -> str:
    """An assessment with envelope in its frontmatter, written as one JSON object, which is YAML."""
    frontmatter = {"status": "complete", "artefact": "assessment", "questions": [], "reason": ""}
    if envelope is not None:
        frontmatter["envelope"] = envelope
    return f"---\n{json.dumps(frontmatter)}\n---\n# Assessment\n\nThe judgement.\n"


def decomposition_envelope(confidence: int, band: str, triggers=None) -> dict:
    envelope = {"confidence": confidence, "band": band, "reason": "small", "doubts": []}
    if triggers is not None:
        envelope["hard_triggers"] = triggers
    return envelope


def decomposition_text(questions=(), related=None) -> str:
    """A decomposition of one child whose frontmatter, one JSON object, holds questions and, when given, the
    related rows."""
    child = {"key": "a", "kind": "implementation", "title": "A", "components": ["agents"], "depends_on": []}
    head = {"status": "needs_input" if questions else "complete", "artefact": "decomposition"}
    head |= {"questions": list(questions), "reason": "", "children": [child]}
    if related is not None:
        head["related"] = related
    return f"---\n{json.dumps(head)}\n---\n# Decomposition: x\n"


def test_decomposition(tmp: Path):
    binary = show_binary(tmp)

    def case(name, text, refusal=None, exit_="0", decomposition=None):
        argv = ["decomposition", "--decomposition", write(tmp, "d.md", decomposition or decomposition_text())]
        argv += ["--assessment", write(tmp, "a.md", text), "--floor-exit", exit_]
        with show_with(binary):
            expect(f"decomposition {name}", argv, refusal)

    def judged(confidence, band, triggers=None):
        return assessment_document(decomposition_envelope(confidence, band, triggers))

    case("confidence 85 passes", judged(85, "likely-safe", []))
    case("confidence 79 refuses", judged(79, "needs-review", []), "low-confidence")
    case("a trigger refuses", judged(90, "likely-safe", ["outside-scope"]), "hard-trigger")
    case("the credentials trigger passes", judged(90, "likely-safe", ["credentials"]))
    case("a failed floor refuses", judged(90, "likely-safe", []), "floor-failed", exit_="1")
    case("an envelope without hard_triggers passes at 85", judged(85, "likely-safe"))
    case("a frontmatter the tool refuses", judged(85, "risky", []), "unreadable-input")
    case("no frontmatter", "# Assessment\n\nThe judgement.\n", "unreadable-input")
    passing = judged(90, "likely-safe", [])
    named = {"id": "q1", "kind": "must_decide", "question": "Is #12 the same change?", "why": "x", "shape": "open"}
    for relation in ("duplicate", "contradicts"):
        rows = related_rows(("#12", relation))
        for label, questions in (("without its question", ()), ("with its question", (named,))):
            case(
                f"a {relation} row {label} refuses",
                passing,
                "related-stop",
                decomposition=decomposition_text(questions, rows),
            )
    case("an empty related list passes", passing, decomposition=decomposition_text(related=[]))
    case("an overlaps row passes", passing, decomposition=decomposition_text(related=related_rows(("#12", "overlaps"))))
    case(
        "a related row refuses before a failed floor",
        passing,
        "related-stop",
        exit_="1",
        decomposition=decomposition_text(related=related_rows(("#12", "duplicate"))),
    )
    case("a decomposition without frontmatter refuses", passing, "unreadable-input", decomposition="# Decomposition\n")


def test_band(tmp: Path):
    """`package.py band` on assessments whose envelope is in their frontmatter."""
    binary = show_binary(tmp)
    package = SKILLS / "msw-plan-package" / "package.py"
    cases = (
        ("a full envelope", assessment_document(decomposition_envelope(88, "likely-safe", [])), "Likely safe · 88|likely-safe|small"),
        ("an envelope without hard_triggers", assessment_document(decomposition_envelope(88, "likely-safe")), "Likely safe · 88|likely-safe|small"),
        ("a frontmatter the tool refuses", assessment_document(decomposition_envelope(88, "risky", [])), "unusable|unusable|"),
        ("no frontmatter", "# Assessment\n\nThe judgement.\n", "unusable|unusable|"),
    )  # fmt: skip
    for name, text, want in cases:
        path = write(tmp, "assessment.md", text)
        done = subprocess.run([sys.executable, "-I", str(package), "band", path], capture_output=True, text=True,
                              env=dict(HERMETIC, MSW_RUST_BIN=binary))  # fmt: skip
        check(
            f"band {name}", done.returncode == 0 and done.stdout == want + "\n", f"{done.stdout!r} {done.stderr[-300:]}"
        )


def test_maintainer(tmp: Path):
    path = write(tmp, "decision.json", {"tool": "t", "judged_decision": "human", "decision": "human"})
    done = subprocess.run(
        [sys.executable, "-I", str(SKILLS / "msw-record-approval" / "maintainer.py"), path, "approved", "owner",
         "2026-12-02T10:00:00Z", "https://example.invalid/r"], capture_output=True, text=True
    )  # fmt: skip
    data = json.loads(Path(path).read_text())
    expected = {"ruling": "approved", "approver": "owner", "time": "2026-12-02T10:00:00Z", "agrees": False}
    expected["record"] = "https://example.invalid/r"
    ok = done.returncode == 0 and list(data)[-1] == "maintainer" and data["maintainer"] == expected
    check("maintainer.py appends the maintainer object last", ok, done.stderr)
    check("maintainer.py writes the disk form", Path(path).read_text() == json.dumps(data, indent=2) + "\n")


def git(cwd: Path, *args: str) -> str:
    return subprocess.run(
        ["git", "-C", str(cwd), *args], capture_output=True, text=True, env=HERMETIC, check=True
    ).stdout


def repository(path: Path, skills: bool = True) -> Path:
    path.mkdir(parents=True)
    git(path, "init", "-q", "-b", "feat/1-x")
    if skills:
        shutil.copytree(SKILLS, path / ".claude" / "skills", ignore=shutil.ignore_patterns("__pycache__"))
    else:
        (path / "f").write_text("f\n")
    git(path, "add", "-A")
    git(path, "-c", "user.name=selftest", "-c", "user.email=selftest", "commit", "-q", "-m", "x")
    return path


def bash(script: str, cwd: Path) -> subprocess.CompletedProcess:
    return subprocess.run(["bash", "-c", script], cwd=cwd, capture_output=True, text=True, env=HERMETIC)


def refused(done: subprocess.CompletedProcess) -> str:
    match = re.search(r"^refused: (\S+)$", done.stderr, re.M)
    return match.group(1) if match else None


def test_factory_branch(tmp: Path):
    repo = repository(tmp / "factory")
    common = repo / ".claude" / "skills" / "msw-new-job" / "common.sh"
    for branch in ("mintswarm/1-x", "mintswarm-glossary/x", None, "feat/1-x"):
        if branch is None:
            git(repo, "checkout", "-q", "--detach")
        else:
            git(repo, "checkout", "-q", "-B", branch)
        done = bash(f'set -euo pipefail; source "{common}"; msw_refuse_factory_branch; echo passed', tmp)
        name = f"factory branch {branch or 'detached HEAD'}"
        if branch == "feat/1-x":
            check(f"{name} passes", done.returncode == 0 and "passed" in done.stdout, done.stderr)
        else:
            check(f"{name} refuses", done.returncode == 1 and refused(done) == "factory-branch", done.stderr)


def test_setup_repository(tmp: Path):
    repo = repository(tmp / "setup")
    dogfood = repo / ".mintswarm" / "dogfood"
    dogfood.mkdir(parents=True)
    shutil.copy(SKILLS.parent.parent / ".mintswarm" / "dogfood" / "project-setup.py", dogfood / "project-setup.py")
    (dogfood / "project-setup.yaml").write_text(
        "project: widgets\n"
        "repositories:\n  - {repo_key: widgets, repo: acme/widgets, work_branch: develop}\n"
        "trackers:\n  - {tracker_key: widgets, repo: acme/widgets}\n"
        "locations:\n  definitions: {repo: acme/widgets, ref: develop, path: .mintswarm}\n"
        "memories: {backend: github-branch, repo: acme/widgets, branch: memories}\n"
        "decision_tracker: widgets\n"
    )
    common = repo / ".claude" / "skills" / "msw-new-job" / "common.sh"
    script = f'set -euo pipefail; source "{common}"; msw_setup; echo "$MSW_REPO $MSW_SETUP_REPO $MSW_WORK_BRANCH"'
    done = subprocess.run(["bash", "-c", script], cwd=tmp, capture_output=True, text=True,
                          env=dict(HERMETIC, MSW_REPO="other/repo"))  # fmt: skip
    check(
        "msw_setup takes the repository from the project setup over MSW_REPO",
        done.returncode == 0 and done.stdout.split() == ["acme/widgets", "acme/widgets", "develop"],
        done.stdout + done.stderr,
    )
    (dogfood / "project-setup.yaml").unlink()
    done = subprocess.run(["bash", "-c", script], cwd=tmp, capture_output=True, text=True,
                          env=dict(HERMETIC, MSW_REPO="other/repo", MSW_WORK_BRANCH="develop"))  # fmt: skip
    check(
        "msw_setup exits 2 when the repository cannot be read",
        done.returncode == 2 and "cannot read the repository from project-setup.yaml" in done.stderr,
        f"exit {done.returncode}, {done.stderr.strip()[-300:]}",
    )


def test_rename(tmp: Path):
    repo = repository(tmp / "rename")
    git(repo, "mv", ".claude/skills/msw-judged-land/preconditions.py", "p.py")
    git(repo, "-c", "user.name=selftest", "-c", "user.email=selftest", "commit", "-q", "-m", "rename")
    common = repo / ".claude" / "skills" / "msw-new-job" / "common.sh"
    done = bash(f'set -euo pipefail; source "{common}"; msw_changed_paths HEAD~1 HEAD', tmp)
    changed = write(tmp, "renamed", done.stdout)
    checks = write(tmp, "checks.json", [{"bucket": "pass", "name": "a"}])
    record = write(tmp, "landing.json", landing_record())
    argv = [
        "landing",
        "--record",
        record,
        "--checks",
        checks,
        "--checks-exit",
        "0",
        "--changed",
        changed,
        "--head",
        HEAD,
    ]
    expect("landing a rename out of a protected path refuses", argv, "protected-path")


def frontmatter(text: str) -> dict:
    match = re.match(r"^---\n(.*?)\n---\n", text, re.S)
    fields = {}
    for line in match.group(1).splitlines() if match else []:
        key, _, value = line.partition(":")
        fields[key.strip()] = value.strip().strip('"')
    return fields


def helpers() -> dict:
    text = (SKILLS / "msw-new-job" / "common.sh").read_text()
    table = re.search(r'^MSW_HELPERS="(.*?)"$', text, re.S | re.M).group(1)
    return dict(line.split() for line in table.splitlines())


def entry_scripts(skill: str) -> list:
    return sorted(p.name for p in (SKILLS / skill).glob("*.sh") if p.name not in helpers())


def test_structure():
    skills = sorted(p.name for p in SKILLS.iterdir() if p.is_dir() and p.name.startswith("msw-"))
    check("16 msw-* skills", skills == sorted(MERGING + NON_MERGING), str(skills))
    check("no .claude/skills/lib/", not (SKILLS / "lib").exists())
    owners = helpers()
    forms = {}
    for skill in skills:
        path = SKILLS / skill / "SKILL.md"
        text = path.read_text() if path.exists() else ""
        fields = frontmatter(text)
        check(f"{skill} SKILL.md names the skill", fields.get("name") == skill, str(fields.get("name")))
        invocable = fields.get("disable-model-invocation") != "true" and fields.get("user-invocable") != "false"
        check(f"{skill} is user- and model-invoked", invocable)
        scripts = entry_scripts(skill)
        if skill in MERGING:
            body = re.sub(r"^---\n.*?\n---\n", "", text, count=1, flags=re.S)
            wanted = [f"Bash(bash ${{CLAUDE_SKILL_DIR}}/{s} *)" for s in scripts]
            fallback = [f"Bash(bash .claude/skills/{skill}/{s} *)" for s in scripts]
            allowed = fields.get("allowed-tools")
            if allowed == ", ".join(wanted):
                form = "skill-dir"
                ok = all(f"bash ${{CLAUDE_SKILL_DIR}}/{s}" in body for s in scripts)
            elif allowed == ", ".join(fallback):
                form = "relative"
                ok = "cd " in body and all(f"bash .claude/skills/{skill}/{s}" in body for s in scripts)
            else:
                form, ok = "none", False
            forms[skill] = form
        else:
            wanted = [f"Bash(bash .claude/skills/{skill}/{s} *)" for s in scripts]
            ok = fields.get("allowed-tools") == ", ".join(wanted)
        check(
            f"{skill} allowed-tools names exactly its entry scripts",
            ok and len(scripts) == 1,
            fields.get("allowed-tools"),
        )
        named = [h for h in owners if h in (fields.get("allowed-tools") or "")]
        check(f"{skill} allowed-tools names no helper", not named, str(named))
    check("the five merge and approval skills use one form", len(set(forms.values())) == 1, str(forms))
    for helper, owner in owners.items():
        homes = sorted(p.parent.name for p in SKILLS.glob(f"*/{helper}"))
        check(f"helper {helper} lives only in {owner}", homes == [owner], str(homes))
    for script in sorted(SKILLS.glob("*/*.sh")):
        text = script.read_text()
        name = f"{script.parent.name}/{script.name}"
        lines = [line for line in text.splitlines() if line.strip() and not line.lstrip().startswith("#")]
        if script.name == "common.sh":
            check(
                "common.sh resolves its root from its own location",
                'git -C "$MSW_SKILLS" rev-parse --show-toplevel' in text,
            )
        else:
            check(f"{name} sources common.sh first", lines[1:2] == [SOURCE_LINE] and lines[0] == "set -euo pipefail"
                  if script.name != "plan-record.sh" else lines[0] == SOURCE_LINE, str(lines[:2]))  # fmt: skip
        if script.parent.name in MERGING and script.name in entry_scripts(script.parent.name):
            check(f"{name} refuses factory branches next", lines[2:3] == ["msw_refuse_factory_branch"], str(lines[2:3]))
        exits = [line for line in lines if re.search(r"\bexit 1\b", line)]
        allowed = ["    exit 1"] if script.name == "common.sh" else []
        check(f"{name} exits 1 only through msw_refuse", exits == allowed, str(exits))
        for helper in owners:
            direct = [line for line in lines if helper in line and "msw_helper" not in line and line != SOURCE_LINE]
            direct = [line for line in lines if re.search(rf"/{re.escape(helper)}\b", line) and line in direct]
            check(f"{name} reaches {helper} only through msw_helper", not direct, str(direct))
        relative = [line for line in lines if relative_reference(line)]
        check(f"{name} holds no working-directory-relative path", not relative, str(relative))
    pre = (HERE / "preconditions.py").read_text()
    codes = set(re.findall(r'refuse\("([a-z-]+)"', pre))
    check("preconditions.py refuses only with its codes", codes <= set(P.CODES), str(codes - set(P.CODES)))
    for script in sorted(SKILLS.glob("*/*.py")):
        if script == SELF:
            continue
        bad = python_relative(script)
        check(f"{script.parent.name}/{script.name} anchors paths on its own location", not bad, str(bad))


def relative_reference(line: str) -> bool:
    """A `.claude/skills/` or `.mintswarm/` path the line uses relative to the shell's directory:
    not anchored by a `/` (as in "$MSW_ROOT/.mintswarm/..."), not a `REV:path` git path, not a
    git archive pathspec, and not the job's own `.mintswarm/job/` data, which the scripts read
    after changing to the job's worktree."""
    if line.lstrip().startswith("git archive") or "git archive" in line:
        return False
    for match in re.finditer(r"\.claude/skills/|\.mintswarm/", line):
        before = line[match.start() - 1] if match.start() else ""
        if before in ("/", ":"):
            continue
        if line.startswith(".mintswarm/job", match.start()):
            continue
        return True
    return False


def python_relative(path: Path) -> list:
    import ast

    tree = ast.parse(path.read_text())
    docstrings = {id(n.body[0].value) for n in ast.walk(tree) if isinstance(n, (ast.Module, ast.FunctionDef))
                  and n.body and isinstance(n.body[0], ast.Expr) and isinstance(n.body[0].value, ast.Constant)}  # fmt: skip
    protected = set()
    for node in ast.walk(tree):
        if isinstance(node, ast.Assign) and any(getattr(t, "id", "") == "PROTECTED" for t in node.targets):
            protected |= {id(n) for n in ast.walk(node.value)}
    # A constant joined onto a path with `/`, as in ROOT / ".mintswarm/...", is anchored.
    joined = {id(n.right) for n in ast.walk(tree) if isinstance(n, ast.BinOp) and isinstance(n.op, ast.Div)}
    found = []
    for node in ast.walk(tree):
        skip = docstrings | protected | joined
        if isinstance(node, ast.Constant) and isinstance(node.value, str) and id(node) not in skip:
            if node.value.startswith((".claude/skills", ".mintswarm/")):
                found.append(node.value)
    return found


def test_own_helpers(tmp: Path):
    a = repository(tmp / "a")
    b = tmp / "b"
    for rel in ("msw-new-job/common.sh", "msw-judged-land/preconditions.py", "msw-land/finish.sh"):
        decoy = b / ".claude" / "skills" / rel
        decoy.parent.mkdir(parents=True, exist_ok=True)
        if rel.endswith(".py"):
            decoy.write_text("print('DECOY-B preconditions')\n")
        else:
            decoy.write_text(f"echo DECOY-B {rel}\nexit 0\n")
    skills = a / ".claude" / "skills"

    def decoy_run(name: str, script: str, code: str):
        done = bash(script, b)
        clean = "DECOY-B" not in done.stdout + done.stderr
        ok = done.returncode == 1 and refused(done) == code and clean
        check(
            f"own helpers: {name}", ok, f"exit {done.returncode}, refused {refused(done)}, {done.stderr.strip()[:200]}"
        )

    git(a, "checkout", "-q", "-B", "mintswarm/1-x")
    decoy_run(
        "judged-land refuses factory-branch", f'bash "{skills}/msw-judged-land/judged-land.sh" 1 x', "factory-branch"
    )
    git(a, "checkout", "-q", "feat/1-x")
    outputs = a / ".mintswarm" / "worktrees" / "mintswarm-1-x" / ".mintswarm" / "job" / "outputs"
    outputs.mkdir(parents=True)
    (outputs / "landing.json").write_text(json.dumps(landing_record(confidence=79)))
    decoy_run(
        "judged-land reaches A's preconditions.py",
        f'bash "{skills}/msw-judged-land/judged-land.sh" 1 x',
        "low-confidence",
    )
    finish = f'set -euo pipefail; source "{skills}/msw-new-job/common.sh"; bash "$(msw_helper finish.sh)" 2 y'
    decoy_run("finish.sh refuses no-job-dir", finish, "no-job-dir")


def test_split_read(tmp: Path):
    common = SKILLS / "msw-new-job" / "common.sh"
    envelope = {"confidence": 88, "band": "likely-safe", "reason": "small"}
    assessment = write(tmp, "assessment.md", assessment_document(envelope))
    done = bash(
        f'set -euo pipefail; source "{common}"; package="$(msw_helper package.py)"; '
        f'IFS="|" read -r confidence _ why < <(MSW_RUST_BIN="{show_binary(tmp)}" python3 -I "$package" band '
        f'"{assessment}"); '
        'printf "%s\\n%s\\n" "$confidence" "$why"',
        tmp,
    )
    ok = done.returncode == 0 and refused(done) is None and done.stdout == "Likely safe · 88\nsmall\n"
    check("plan-package's split read finds package.py", ok, f"exit {done.returncode}, {done.stderr.strip()[:200]}")
    # Why the path is resolved first: msw_helper run with IFS='|' cannot find package.py. Bash 3.2 passes
    # the IFS of `IFS='|' read … < <(…)` into the process substitution, bash 5 does not, so the case
    # sets IFS on the call itself, which every bash honours.
    done = bash(f'set -euo pipefail; source "{common}"; IFS="|" msw_helper package.py', tmp)
    check(
        "msw_helper under IFS='|' refuses unknown-helper", refused(done) == "unknown-helper", done.stderr.strip()[:200]
    )


# Stubs appended to a copied common.sh: no network, every outside effect logged to $MSW_STUB/log.
STUBS = r"""
msw_setup() { MSW_WORK_BRANCH=feat/1-x MSW_REPO=example/repo; export MSW_WORK_BRANCH MSW_REPO; }
msw_fetch() { msw_setup; }
msw_stub_log() { printf '%s\n' "$*" >>"$MSW_STUB/log"; }
# The publish helpers: publish ISSUE RECORD logs the record's file name, publish-kind ISSUE KIND
# FILE the kind and the file name; each prints a binding line, the kind named by the record, the
# stub digest $MSW_STUB_SHA and artefact number 9, whose URL is the artefact's.
msw_publish() {
    msw_stub_log "publish $1 $(basename "$2")"
    echo "$(basename "$2" .result.json) $MSW_STUB_SHA 9 https://example.invalid/artefact/$1"
}
msw_publish_kind() { msw_stub_log "publish-kind $1 $2 $(basename "$3")"; echo "$2 $MSW_STUB_SHA 9 https://example.invalid/artefact/$1"; }
msw_publish_state() { msw_stub_log "publish-state $1"; echo "https://example.invalid/state/$1"; }
msw_short_title() { msw_stub_log "short-title $1 [$2]"; }
msw_pipeline_state() { msw_stub_log "pipeline-state $1 $2"; }
msw_state() { msw_stub_log "state $1 $2"; }
msw_keeper_comment() { msw_stub_log "record"; cat "$2" >>"$MSW_STUB/log"; echo https://example.invalid/record; }
msw_keeper_comment_at() { msw_stub_log "record"; cat "$2" >>"$MSW_STUB/log"; echo https://example.invalid/record 2026-12-03T11:00:00Z; }
msw_comment_at() {
    msw_stub_log "comment $1"
    cat "$2" >>"$MSW_STUB/comments.md"
    echo https://example.invalid/comment 2026-12-03T10:00:00Z
}
msw_keeper() {
    msw_stub_log "keeper $*"
    case "$*" in
    *pulls/*/reviews*) echo "APPROVED https://example.invalid/keeper-review 2026-12-03T13:00:00Z keeper[bot]" ;;
    esac
}
msw_mint() { [ -z "${MSW_STUB_MINT_FAIL:-}" ] || return "$MSW_STUB_MINT_FAIL"; msw_token=stub-token; }
# msw_stub_save [--text] --round N INPUT OUTPUT: tool save-output. With --text, INPUT without its
# fence lines; a transcript (first byte `{`) as a fixed document; anything else refused, as the
# tool refuses it. A record goes beside OUTPUT. $MSW_STUB_SAVE_FAIL, when set, is its exit code.
msw_stub_save() {
    local text=0
    if [ "$1" = --text ]; then
        text=1
        shift
    fi
    shift 2
    [ -z "${MSW_STUB_SAVE_FAIL:-}" ] || return "$MSW_STUB_SAVE_FAIL"
    if [ "$text" = 1 ]; then
        sed '1d;$d' "$1" >"$2"
    elif [ "$(head -c1 "$1")" = "{" ]; then
        printf -- '---\nstatus: complete\n---\n# From the transcript\n' >"$2"
    else
        echo "save-output: no assistant text in the transcript" >&2
        return 1
    fi
    printf '{"outputs": [{"path": "%s"}]}\n' "$2" >"${2%.md}.result.json"
}
# msw_tool --head REF TOOL [--worktree DIR] ARGS...: a worker tool without --worktree or a
# path-only tool with one fails the case; the --worktree is then dropped but for fact:
# save-output ARGS...: msw_stub_save; job-inputs RECORD: logs the record's name,
# then exits $MSW_STUB_JOB_INPUTS (0 when unset); keep-round KIND N: logs both; frontmatter show
# PATH: $MSW_STUB/frontmatter/<the path's name without .md>.json, or exit 2 when the case has none,
# as for a frontmatter that does not read;
# frontmatter render ARGS...: that binary's output with $MSW_STUB_REAL, else a fixed related table;
# artefact-name --kind K --issue N --round R: the name in the renderer's form, `<Kind> N rR`;
# address N ARGS...: logs `address N` and prints the step lines, the address-artefact step's binding
# line naming artefact 1N, failing the step after it with exit 2 when $MSW_STUB_ADDRESS_FAIL is set,
# or failing before it with no binding line when $MSW_STUB_ADDRESS_EARLY is set;
# new-packages ARGS...: nothing;
# approval-record ARGS...: logs `approval-record ARGS`, its package file's first line and whether
# MSW_TOKEN was set, then prints the fixture record the plane's test pins, or, with
# $MSW_STUB_BINDING set, names a changed artefact on stderr and exits 1;
# fact [--worktree DIR] ARGS...: one JSON line in $MSW_STUB/facts.jsonl, ARGS with DIR beside them;
# the call numbered $MSW_STUB_FACT_FAIL exits 2; with $MSW_STUB_REAL, request and decision run on
# that binary too.
msw_tool() {
    local n
    if [ "${1:-}" = --head ]; then shift 2; fi
    # as the binary: a worker tool needs --worktree right after its name, a path-only tool refuses
    # it; then it goes, but for fact, which keeps its own for the fact log to check
    case "${1:-}" in
    save-output | artefact | artefact-name | size | frontmatter | check | prefetch | screen | approval-record)
        [ "${2:-}" != --worktree ] || msw_fail "path-only tool $1 given --worktree: $*"
        ;;
    fact | corpus | related | tracker) ;;
    *)
        [ "${2:-}" = --worktree ] && [ -n "${3:-}" ] || msw_fail "worker tool ${1:-} without --worktree: $*"
        ;;
    esac
    if [ "${1:-}" != fact ] && [ "${2:-}" = --worktree ]; then set -- "$1" "${@:4}"; fi
    if [ "${1:-}" = artefact-name ]; then
        msw_stub_log "artefact-name $3 $5 $7"
        printf '%s%s %s r%s\n' "$(printf '%s' "${3:0:1}" | tr '[:lower:]' '[:upper:]')" "${3:1}" "$5" "$7"
        return
    fi
    if [ "${1:-}" = decomposition-floor ]; then return "${MSW_STUB_FLOOR:-0}"; fi
    if [ "${1:-}" = address ]; then
        msw_stub_log "address $2"
        if [ -n "${MSW_STUB_ADDRESS_EARLY:-}" ]; then
            echo "step commit: done"
            echo "step push: failed" >&2
            return 2
        fi
        printf 'step commit: done\nstep push: pushed\nstep address-artefact: address %s 1%s https://example.invalid/a\n' \
            "$MSW_STUB_SHA" "$2"
        [ -z "${MSW_STUB_ADDRESS_FAIL:-}" ] || { echo "step review-inputs: failed" >&2; return 2; }
        echo "step state: in review"
        return
    fi
    if [ "${1:-}" = new-packages ]; then return; fi
    if [ "${1:-}" = approval-record ]; then
        local arg previous=""
        msw_stub_log "approval-record ${*:2}"
        for arg in "$@"; do
            [ "$previous" != --package ] || msw_stub_log "package $(head -1 "$arg")"
            previous="$arg"
        done
        msw_stub_log "token ${MSW_TOKEN:+set}"
        if [ -n "${MSW_STUB_BINDING:-}" ]; then
            echo "plan artefact 2 does not have the listed sha256" >&2
            return 1
        fi
        cat "$STUB_RECORD"
        return
    fi
    if [ "${1:-}" = frontmatter ] && [ "${2:-}" = render ]; then
        if [ -n "${MSW_STUB_REAL:-}" ]; then
            "$MSW_STUB_REAL" tool "$@"
            return
        fi
        printf '%s\n' "$STUB_RELATED"
        return
    fi
    if [ "${1:-}" = save-output ]; then
        shift
        msw_stub_save "$@"
        return
    fi
    if [ "${1:-}" = job-inputs ]; then
        msw_stub_log "job-inputs $(basename "$2")"
        return "${MSW_STUB_JOB_INPUTS:-0}"
    fi
    if [ "${1:-}" = keep-round ]; then
        msw_stub_log "keep-round $2 $3"
        return
    fi
    if [ "${1:-}" = frontmatter ] && [ "${2:-}" = show ]; then
        local shown
        shown="$MSW_STUB/frontmatter/$(basename "$3" .md).json"
        if [ -f "$shown" ]; then cat "$shown"; else return 2; fi
        return
    fi
    [ "${1:-}" = fact ] || msw_fail "unstubbed msw_tool $*"
    shift
    local worktree=""
    if [ "${1:-}" = --worktree ]; then
        worktree="$2"
        shift 2
    fi
    MSW_STUB_WORKTREE="$worktree" python3 -I -c 'import json, os, sys; print(json.dumps({"argv": sys.argv[1:], "worktree": os.environ["MSW_STUB_WORKTREE"], "token": os.environ.get("MSW_TOKEN", "")}))' \
        "$@" >>"$MSW_STUB/facts.jsonl"
    n="$(wc -l <"$MSW_STUB/facts.jsonl")"
    [ "${MSW_STUB_FACT_FAIL:-0}" != "$((n))" ] || return 2
    if [ -n "${MSW_STUB_REAL:-}" ]; then
        case "$1" in request | decision) "$MSW_STUB_REAL" tool fact "$@" ;; esac
    fi
}
msw_gh() {
    case "$*" in
    *pulls/*/reviews*)
        # as gh: --slurp with --jq is a usage error; --slurp alone prints the pages as one array
        case " $* " in
        *" --slurp "*" --jq "* | *" --jq "*" --slurp "*)
            echo "the \`--slurp\` option is not supported with \`--jq\` or \`--template\`" >&2
            return 1
            ;;
        *" --slurp "*) cat "$MSW_STUB/reviews.json" ;;
        *" --jq "*) cat "$MSW_STUB/posted-reviews" 2>/dev/null || true ;;
        *) msw_fail "unstubbed msw_gh $*" ;;
        esac
        ;;
    *headRefOid*) if [ -f "$MSW_STUB/head" ]; then cat "$MSW_STUB/head"; else printf '%040d\n' 5; fi ;;
    *headRefName*) echo mintswarm/1-x ;;
    *reviewDecision*) echo "APPROVED CLEAN draft=false" ;;
    *"--json reviews"*) echo 2026-12-03T12:00:00Z ;;
    "pr list"*) echo 5 ;;
    "pr ready"*) msw_stub_log "ready $3" ;;
    "pr checks"*) echo '[{"bucket": "pass", "name": "gates"}]' ;;
    *"/artifacts?"*) cat "$MSW_STUB/artifacts" 2>/dev/null || true ;;
    *"/artifacts/"*)
        # `${*##...}` would strip each argument on its own; strip the joined line instead.
        local number="$*"
        number="${number##*/artifacts/}"
        cat "$MSW_STUB/artifact-${number%% *}.md" 2>/dev/null || true
        ;;
    *resolveReviewThread*)
        local arg
        for arg in "$@"; do
            case "$arg" in t=*) msw_stub_log "resolve ${arg#t=}" ;; esac
        done
        echo true
        ;;
    *reviewThreads*) cat "$MSW_STUB/threads" 2>/dev/null || true ;;
    *artifacts* | *graphql*) ;;
    *--slurp*) cat "$MSW_STUB/comments.json" ;;
    *collaborators*) echo admin ;;
    *"/comments?per_page=100 --jq "*) cat "$MSW_STUB/shadow-id" 2>/dev/null || true ;;
    *"-X PATCH "*issues/comments/*)
        local arg
        for arg in "$@"; do
            case "$arg" in body=@*) msw_stub_log "patch"; cat "${arg#body=@}" >>"$MSW_STUB/log" ;; esac
        done
        echo https://example.invalid/shadow
        ;;
    *"issues/comments/"*" --jq .body"*) echo "Shadow record. [Plan approval decision](https://example.invalid/d1)" ;;
    *issues/comments/*) cat "$MSW_STUB/comment.json" ;;
    *) msw_fail "unstubbed msw_gh $*" ;;
    esac
}
"""
# What the stubbed `msw_tool frontmatter render --key related` prints without a real binary.
STUB_RELATED = "## Related\n\n| Item | Relation | Evidence |\n| --- | --- | --- |\n| #3 | overlaps | Stub evidence. |"
STUBS += f"STUB_RELATED='{STUB_RELATED}'\n"
# The digest the stubbed publish helpers print in every binding line.
STUB_SHA = "ab" * 32
STUBS += f"MSW_STUB_SHA={STUB_SHA}\n"
# The record tool approval-record prints, as the plane's and the tool's tests pin it.
RECORD = ROOT / "crates" / "rules" / "tests" / "fixtures" / "approval-record" / "record.md"
STUBS += f"STUB_RECORD='{RECORD}'\n"
FAKE_GITHUB = {
    "assign-approvers.py": "import sys\n\n\ndef bee_login():\n    return 'bee'\n\n\n"
    "if __name__ == '__main__':\n    print('owner' if sys.argv[1] == 'assign' else 'released')\n",
    "watch-plan-approvals.py": "import sys\n\n\ndef keeper_login():\n    return 'keeper'\n\n\n"
    "if __name__ == '__main__':\n"
    "    import os\n\n"
    "    if '--commands' in sys.argv:\n"
    "        print('## Commands')\n"
    "        sys.exit(0)\n"
    "    if os.environ.get('MSW_STUB_WATCH'):\n"
    "        print(os.environ['MSW_STUB_WATCH_LINE'])\n"
    "        sys.exit(int(os.environ['MSW_STUB_WATCH']))\n"
    "    sys.exit('WATCHER-RAN')\n",
    "land.py": "import os\nimport sys\n\nprint('land.py', *sys.argv[1:])\nsys.exit(int(os.environ.get('MSW_STUB_LAND', '0')))\n",
    "request-review.py": "import sys\n\nprint('review requested', *sys.argv[1:])\n",
    "ancestor-decisions.py": "BEE_CUTOVER = '2026-01-01T00:00:00Z'\n",
    # `msw-state.py short-title read ANALYSIS` in its documented form: `short title: NAME` from the
    # frontmatter's `short_title: NAME` line and exit 0, or exit 1 when the frontmatter has none.
    "msw-state.py": "import sys\n\n"
    "if sys.argv[1] == 'verdict':\n    print('verdict', *sys.argv[2:])\n    sys.exit(0)\n"
    "text = open(sys.argv[3]).read()\n"
    "block = text.split('---\\n')[1] if text.startswith('---\\n') else ''\n"
    "names = [line[len('short_title: '):] for line in block.splitlines() if line.startswith('short_title: ')]\n"
    "if not names:\n    sys.exit('msw-state.py: no short title')\n"
    "print('short title: ' + names[0])\n",
}


def stubbed(tmp: Path) -> tuple:
    """A copy of the skills with stubbed outside effects, a job for #1 x, and the stub directory."""
    repo = repository(tmp / "stubbed")
    with (repo / ".claude" / "skills" / "msw-new-job" / "common.sh").open("a") as f:
        f.write(STUBS)
    github = repo / ".mintswarm" / "dogfood" / "github"
    github.mkdir(parents=True)
    for name, text in FAKE_GITHUB.items():
        (github / name).write_text(text)
    job = repo / ".mintswarm" / "worktrees" / "mintswarm-1-x" / ".mintswarm" / "job"
    (job / "inputs").mkdir(parents=True)
    (job / "outputs").mkdir()
    write(job / "inputs", "vcs.json", {"base": BASE})
    git(repo, "update-ref", "refs/remotes/origin/feat/1-x", "HEAD")
    stub = tmp / "stub"
    stub.mkdir()
    review = {"state": "APPROVED", "html_url": "https://example.invalid/review"}
    review |= {"submitted_at": "2026-12-03T12:00:00Z", "user": {"login": "owner"}}
    write(stub, "reviews.json", [[review]])
    return repo, job, stub


def stub_run(script: str, stub: Path, tmp: Path, **env: str) -> tuple:
    log = stub / "log"
    log.write_text("")
    (stub / "facts.jsonl").write_text("")
    (stub / "comments.md").write_text("")
    done = subprocess.run(["bash", "-c", script], cwd=tmp, capture_output=True, text=True,
                          env={**HERMETIC, "MSW_STUB": str(stub), **REAL, **env})  # fmt: skip
    return done, log.read_text()


def facts(stub: Path) -> list:
    """The argv of each `tool fact` call of the last stub_run, after `fact` and its `--worktree`. A
    call whose `--worktree` breaks the rule, required by root and append, refused by the others, has
    its subcommand marked `!worktree`, so no expected argv matches it."""
    calls = []
    for line in (stub / "facts.jsonl").read_text().splitlines():
        call = json.loads(line)
        argv = call["argv"]
        if bool(call["worktree"]) != (bool(argv) and argv[0] in ("root", "append")):
            argv = ["!worktree", *argv]
        calls.append(argv)
    return calls


def flag(argv: list, name: str) -> str:
    return argv[argv.index(name) + 1] if name in argv else None


def analysis(short: str) -> str:
    """An analysis whose frontmatter holds the short title `short`, or none, with no data section in the prose."""
    data = 'split: {proposed: false, reason: none, components: [], finding: ""}\nsize: {value: S, reasons: [One.]}\n'
    data += f"short_title: {short}\n" if short else ""
    data += "glossary: {terms: [], remove: []}\n"
    return '---\nstatus: complete\nartefact: analysis\nquestions: []\nreason: ""\n' + data + "---\n# Analysis: x\n"


def test_save_output(tmp: Path):
    repo, job, stub = stubbed(tmp)
    script = repo / ".claude" / "skills" / "msw-save-output" / "save-output.sh"
    tail = "publish 1 analysis.result.json\n{}pipeline-state 1 Planning\nstate 1 planning\n"
    for name, short, wanted in (
        ("sets the bare short title", "Skill fixes", "short-title 1 [Skill fixes]\n"),
        ("writes no short title without one", "", ""),
    ):
        text = analysis(short)
        document = write(tmp, "analysis.md", text)
        done, log = stub_run(f'bash "{script}" analysis 1 x "{document}"', stub, tmp)
        expected = "job-inputs analysis.result.json\n" + tail.format(wanted)
        saved = (job / "outputs" / "analysis.md").read_text() == text
        check(f"save-output analysis {name}", done.returncode == 0 and log == expected and saved,
              f"exit {done.returncode}, log {log!r}, saved {saved}, {done.stderr.strip()[:200]}")  # fmt: skip
    transcript = write(tmp, "transcript.jsonl", '{"type": "assistant"}\n')
    done, log = stub_run(f'bash "{script}" analysis 1 x "{transcript}"', stub, tmp)
    expected = "job-inputs analysis.result.json\n" + tail.format("")
    check("save-output analysis lays out a transcript's document with its record",
          done.returncode == 0 and log == expected, f"exit {done.returncode}, log {log!r}, {done.stderr.strip()[:200]}")  # fmt: skip
    crlf = analysis("").replace("\n", "\r\n")
    document = tmp / "crlf.md"
    document.write_bytes(crlf.encode())
    done, log = stub_run(f'bash "{script}" analysis 1 x "{document}"', stub, tmp)
    check("save-output saves a document with CRLF line endings through --text",
          done.returncode == 0 and log == "job-inputs analysis.result.json\n" + tail.format(""),
          f"exit {done.returncode}, log {log!r}, {done.stderr.strip()[:200]}")  # fmt: skip
    document = write(tmp, "analysis.md", analysis(""))
    done, log = stub_run(f'bash "{script}" analysis 1 x "{document}"', stub, tmp, MSW_STUB_SAVE_FAIL="2")
    check("save-output fails with exit 2, not document-invalid, when the tool fails otherwise",
          done.returncode == 2 and refused(done) is None and log == "",
          f"exit {done.returncode}, log {log!r}, {done.stderr.strip()[:200]}")  # fmt: skip
    for status in ("1", "2"):
        done, log = stub_run(f'bash "{script}" analysis 1 x "{document}"', stub, tmp, MSW_STUB_JOB_INPUTS=status)
        check(f"save-output fails with exit 2 naming job-inputs on its exit {status}",
              done.returncode == 2 and refused(done) is None and "job-inputs" in done.stderr
              and log == "job-inputs analysis.result.json\n",
              f"exit {done.returncode}, log {log!r}, {done.stderr.strip()[:200]}")  # fmt: skip
    document = write(tmp, "bare.md", "# Analysis: x\n\n## Short title\n\nshort title: Skill fixes\n")
    done, log = stub_run(f'bash "{script}" analysis 1 x "{document}"', stub, tmp)
    check("save-output refuses a document without its frontmatter",
          done.returncode == 1 and refused(done) == "document-invalid" and "job-inputs" not in log,
          f"exit {done.returncode}, log {log!r}, {done.stderr.strip()[:200]}")  # fmt: skip


FAKE_FRONTMATTER = r"""#!/usr/bin/env bash
# fmt-review.py's runner: tool frontmatter show|render PATH ...: logs the call, then prints
# $MSW_STUB/shown.json or $MSW_STUB/rendered.md.
printf 'frontmatter %s\n' "$3" >>"${MSW_STUB:?}/log"
case "$3" in
show) cat "$MSW_STUB/shown.json" ;;
render) cat "$MSW_STUB/rendered.md" ;;
*) exit 2 ;;
esac
"""
FAKE_POST_GH = r"""#!/usr/bin/env bash
# fmt-review.py post's bot-gh.sh: logs the endpoint and prints a head commit for the pull read.
for arg in "$@"; do
    case "$arg" in repos/*) printf 'bot-gh %s\n' "$arg" >>"${MSW_STUB:?}/log" ;; esac
done
case "$*" in *"--jq .head.sha"*) printf '%040d\n' 5 ;; esac
cat >/dev/null
"""


def test_post_review(tmp: Path):
    """post-review.sh's round check and result-record refusal, a full run in order (job-inputs,
    publish, the findings read through tool frontmatter, the review posted, the round kept), and
    fmt-review.py's payload from the frontmatter's findings."""
    repo, job, stub = stubbed(tmp)
    script = repo / ".claude" / "skills" / "msw-post-review" / "post-review.sh"
    fronted = '---\nstatus: complete\nartefact: review\nquestions: []\nreason: ""\nfindings: []\n---\n'
    review = "# Review round 2: x\n\nPass, no findings.\n\n## Verdict\n\npass\n"
    record = job / "outputs" / "review.result.json"
    record.write_text('{"outputs": [{"path": "review.md"}]}\n')
    for name, text, round_, mismatch in (
        ("a review of another round refuses", fronted + review, "1", True),
        ("a review of the round passes the check", fronted + review, "2", False),
        ("an unclosed frontmatter refuses", "---\n" + review, "2", True),
    ):
        (job / "outputs" / "review.md").write_text(text)
        done, _ = stub_run(f'bash "{script}" 1 x {round_}', stub, tmp)
        refused = "refused: round-mismatch" in done.stderr
        check(f"post-review {name}", refused == mismatch, f"exit {done.returncode}, {done.stderr.strip()[:200]}")
    finding = {"id": "F1", "severity": "major", "location": "crates/a.rs:12", "claim": "It breaks."}
    finding |= {"evidence": "A test fails.", "suggested_fix": "Fix it."}
    rendered = "## Findings\n\n- **F1** · `major` · `crates/a.rs:12`: It breaks.\n"
    (job / "outputs" / "review.md").write_text(fronted + review)
    write(stub, "shown.json", {"artefact": "review", "findings": [finding]})
    (stub / "rendered.md").write_text(rendered)
    runner = write(stub, "runner", FAKE_FRONTMATTER)
    os.chmod(runner, 0o755)
    os.chmod(write(repo / ".mintswarm" / "dogfood" / "github", "bot-gh.sh", FAKE_POST_GH), 0o755)
    state = {"XDG_STATE_HOME": str(tmp / "state"), "MSW_RUST_BIN": runner}
    done, log = stub_run(f'bash "{script}" 1 x 2', stub, tmp, **state)
    want = [
        "job-inputs review.result.json",
        "publish 1 review.result.json",
        "frontmatter show",
        "frontmatter render",
        "bot-gh repos/{owner}/{repo}/pulls/5/reviews",
        "bot-gh repos/{owner}/{repo}/pulls/5",
        "bot-gh repos/{owner}/{repo}/pulls/5/comments",
        "keep-round review 1",
    ]
    check("post-review lays the review out with tool job-inputs before publishing, then posts and keeps it",
          done.returncode == 0 and log.splitlines() == want,
          f"exit {done.returncode}, log {log!r}, {done.stderr.strip()[:300]}")  # fmt: skip
    (stub / "posted-reviews").write_text("77\n")
    done, log = stub_run(f'bash "{script}" 1 x 2', stub, tmp, **state)
    check("post-review posts a round a review already names only once",
          done.returncode == 0 and "frontmatter show" not in log and "already has review round 2" in done.stdout,
          f"exit {done.returncode}, log {log!r}, {done.stderr.strip()[:300]}")  # fmt: skip
    record.unlink()
    done, log = stub_run(f'bash "{script}" 1 x 2', stub, tmp)
    check("post-review of a review without its result record refuses no-result-record",
          done.returncode == 1 and "refused: no-result-record" in done.stderr and "publish" not in log,
          f"exit {done.returncode}, {done.stderr.strip()[:200]}")  # fmt: skip
    fmt = load("msw_fmt_review", SKILLS / "msw-post-review" / "fmt-review.py")
    none = "## Findings\n\nNone.\n"
    body = fmt.payload(fronted + review, none, [], "1", "2", "https://example.invalid/review")["body"]
    check("fmt-review summary of a review", "Pass, no findings." in body and none.strip() in body, body[:300])
    fenced = (
        fronted
        + "# Review round 2: x\n\nOne finding.\n\n## Findings\n\n"
        + "```yaml\nfindings:\n  - id: F9\n    severity: blocker\n    location: crates/b.rs:3\n```\n\n"
        + "### F1\n\nA longer note.\n\n## Verdict\n\nchanges_required\n"
    )
    posted = fmt.payload(fenced, rendered, [finding], "1", "2", "https://example.invalid/review")
    bodies = [comment["body"] for comment in posted["comments"]]
    check("fmt-review posts the rendered findings and folds the id notes",
          rendered.strip() in posted["body"] and "A longer note." in posted["body"], posted["body"][:400])  # fmt: skip
    check("fmt-review posts no fenced findings list from the prose",
          "F9" not in posted["body"] and len(bodies) == 1 and "F9" not in bodies[0], posted["body"][:400])  # fmt: skip
    check("fmt-review's inline comment keeps the form resolve-threads.sh matches",
          bodies[0].startswith("🟠 **F1 · major** (round 2): It breaks.")
          and posted["comments"][0]["path"] == "crates/a.rs" and posted["comments"][0]["line"] == 12,
          str(posted["comments"])[:300])  # fmt: skip


def test_resolve_threads(tmp: Path):
    """resolve-threads.sh fixed reads each address artefact by the number address.sh recorded and reads its
    responses."""
    repo, job, stub = stubbed(tmp)
    script = repo / ".claude" / "skills" / "msw-land" / "resolve-threads.sh"
    for number in (11, 12):
        (stub / f"artifact-{number}.md").write_text(f"# Address round {number - 10}: x\n")
    (stub / "frontmatter").mkdir()
    responses = [
        {"finding": "F1", "response": "fixed", "commit": "abc1234", "detail": "Fixed."},
        {"finding": "F2", "response": "disputed", "detail": "It holds."},
    ]
    write(stub / "frontmatter", "address-1.json", {"artefact": "address", "responses": responses})
    threads = ["T1\tF1\t1", "T2\tF2\t1", "T3\tF3\t1"]
    (stub / "threads").write_text("\n".join(threads) + "\n")
    bindings = job / "address-bindings"
    done, log = stub_run(f'bash "{script}" fixed 1 x 5 abcdef0', stub, tmp)
    check("resolve-threads without recorded address rounds prints one line and leaves every thread open",
          done.returncode == 0 and "resolve " not in log and len(done.stdout.strip().splitlines()) == 1
          and "address-bindings" in done.stdout,
          f"exit {done.returncode}, log {log!r}, {done.stdout.strip()[:300]}, {done.stderr.strip()[:300]}")  # fmt: skip
    bindings.write_text("")
    done, log = stub_run(f'bash "{script}" fixed 1 x 5 abcdef0', stub, tmp)
    check("resolve-threads with an empty address-bindings prints the same line and leaves every thread open",
          done.returncode == 0 and "resolve " not in log and len(done.stdout.strip().splitlines()) == 1
          and "address-bindings" in done.stdout,
          f"exit {done.returncode}, log {log!r}, {done.stdout.strip()[:300]}, {done.stderr.strip()[:300]}")  # fmt: skip
    sha = "a" * 64
    lines = [f"address {sha} 11 https://example.invalid/a11", f"address {sha} 11 https://example.invalid/a11"]
    bindings.write_text("\n".join(lines) + "\n")
    done, log = stub_run(f'bash "{script}" fixed 1 x 5 abcdef0', stub, tmp)
    resolved = [line for line in log.splitlines() if line.startswith("resolve ")]
    check("resolve-threads resolves only the fixed finding's thread, reading a recorded round once",
          done.returncode == 0 and resolved == ["resolve T1"]
          and "F2 (round 1) left open (disputed)" in done.stdout and "F3 (round 1) left open (no response)" in done.stdout,
          f"exit {done.returncode}, log {log!r}, {done.stdout.strip()[:300]}, {done.stderr.strip()[:300]}")  # fmt: skip
    check("resolve-threads lists no artefacts and renders no artefact name",
          "artefact-name" not in log, f"log {log!r}")  # fmt: skip
    # Round 1's frontmatter does not read; round 2's marks F4 fixed.
    (stub / "frontmatter" / "address-1.json").unlink()
    write(stub / "frontmatter", "address-2.json",
          {"artefact": "address", "responses": [{"finding": "F4", "response": "fixed", "detail": "Fixed."}]})  # fmt: skip
    (stub / "threads").write_text("\n".join(threads + ["T4\tF4\t2"]) + "\n")
    bindings.write_text("\n".join(lines + [f"address {sha} 12 https://example.invalid/a12"]) + "\n")
    done, log = stub_run(f'bash "{script}" fixed 1 x 5 abcdef0', stub, tmp)
    resolved = [line for line in log.splitlines() if line.startswith("resolve ")]
    left = [f"F{n} (round 1) left open (no response)" for n in (1, 2, 3)]
    check("resolve-threads leaves an unreadable round's threads open and resolves the other rounds",
          done.returncode == 0 and resolved == ["resolve T4"] and all(line in done.stdout for line in left),
          f"exit {done.returncode}, log {log!r}, {done.stdout.strip()[:300]}, {done.stderr.strip()[:300]}")  # fmt: skip
    # Round 1's document has no address title: it is skipped, and round 2 is still resolved.
    (stub / "artifact-11.md").write_text("# Something else\n")
    done, log = stub_run(f'bash "{script}" fixed 1 x 5 abcdef0', stub, tmp)
    resolved = [line for line in log.splitlines() if line.startswith("resolve ")]
    check("resolve-threads skips an address artefact without its title and resolves the other rounds",
          done.returncode == 0 and resolved == ["resolve T4"] and "has no '# Address round N:' title" in done.stderr,
          f"exit {done.returncode}, log {log!r}, {done.stdout.strip()[:300]}, {done.stderr.strip()[:300]}")  # fmt: skip
    # A recorded number no artefact answers to is skipped, and round 2 is still read and resolved.
    (stub / "artifact-11.md").unlink()
    done, log = stub_run(f'bash "{script}" fixed 1 x 5 abcdef0', stub, tmp)
    resolved = [line for line in log.splitlines() if line.startswith("resolve ")]
    check("resolve-threads skips a recorded number with no artefact and resolves the rounds after it",
          done.returncode == 0 and resolved == ["resolve T4"] and "address artefact 11 cannot be read" in done.stderr,
          f"exit {done.returncode}, log {log!r}, {done.stdout.strip()[:300]}, {done.stderr.strip()[:300]}")  # fmt: skip


def test_address_records_the_binding(tmp: Path):
    """address.sh appends the address-artefact step's binding line to the job's address-bindings, also when a
    later step fails."""
    repo, job, stub = stubbed(tmp)
    script = repo / ".claude" / "skills" / "msw-address" / "address.sh"
    address = write(tmp, "address.md", "# Address round 1: x\n")
    sha = STUB_SHA
    done, log = stub_run(f'bash "{script}" 1 x 1 "x" "{address}"', stub, tmp)
    bindings = job / "address-bindings"
    recorded = bindings.read_text() if bindings.exists() else ""
    check("address.sh records the address artefact's binding line and still prints tool address's lines",
          done.returncode == 0 and recorded == f"address {sha} 11 https://example.invalid/a\n"
          and "step address-artefact: address" in done.stdout,
          f"exit {done.returncode}, recorded {recorded!r}, {done.stdout.strip()[:300]}, {done.stderr.strip()[:300]}")  # fmt: skip
    done, log = stub_run(f'bash "{script}" 1 x 2 "x" "{address}"', stub, tmp, MSW_STUB_ADDRESS_FAIL="1")
    recorded = bindings.read_text() if bindings.exists() else ""
    check("address.sh records the binding line when a later step fails, and fails",
          done.returncode != 0 and recorded.splitlines() == [f"address {sha} 1{k} https://example.invalid/a" for k in (1, 2)],
          f"exit {done.returncode}, recorded {recorded!r}, {done.stderr.strip()[:300]}")  # fmt: skip
    done, log = stub_run(f'bash "{script}" 1 x 3 "x" "{address}"', stub, tmp, MSW_STUB_ADDRESS_EARLY="1")
    after = bindings.read_text() if bindings.exists() else ""
    check("address.sh appends nothing when tool address printed no binding line",
          done.returncode != 0 and after == recorded, f"exit {done.returncode}, recorded {after!r}")  # fmt: skip


def test_parent_artefacts(tmp: Path):
    """msw_parent_artefacts reads the parent's artefacts by the numbers its keeper approval records bind, in the
    record format the plane writes (the rules crate's approval-record fixture)."""
    repo, _, stub = stubbed(tmp)
    common = repo / ".claude" / "skills" / "msw-new-job" / "common.sh"
    record = (ROOT / "crates" / "rules" / "tests" / "fixtures" / "approval-record" / "record.md").read_text()
    for number, body in ((1, "# Analysis\n"), (2, "# Plan\n"), (3, '{"tool": "x"}\n'), (4, "# Stray\n")):
        (stub / f"artifact-{number}.md").write_text(body)
    stray = record.replace("plan 21c9", "plan 0000").replace(" 2\n", " 4\n", 1)
    package = "<!-- mintswarm: plan approval package -->\n" + record[record.index("<!-- mintswarm: bindings") :]
    comments = [
        {"user": {"login": "keeper"}, "body": record},
        {"user": {"login": "someone"}, "body": stray},
        {"user": {"login": "keeper"}, "body": package.replace(" 2\n", " 4\n", 1)},
        {"user": {"login": "Keeper"}, "body": record},
    ]
    write(stub, "comments.json", [comments])
    out = tmp / "parent"
    out.mkdir()
    done, _ = stub_run(f'source "{common}" && msw_parent_artefacts 50 "{out}"', stub, tmp)
    files = sorted(path.name for path in out.iterdir())
    check("msw_parent_artefacts writes each artefact the keeper's approval records bind, by number, once",
          done.returncode == 0 and files == ["analysis-1.md", "decision-3.json", "plan-2.md"]
          and (out / "plan-2.md").read_text() == "# Plan\n" and (out / "decision-3.json").read_text() == '{"tool": "x"}\n',
          f"exit {done.returncode}, files {files}, {done.stdout.strip()[:200]}, {done.stderr.strip()[:300]}")  # fmt: skip
    write(stub, "comments.json", [[{"user": {"login": "someone"}, "body": record}]])
    empty = tmp / "empty"
    empty.mkdir()
    done, _ = stub_run(f'source "{common}" && msw_parent_artefacts 50 "{empty}"', stub, tmp)
    check("msw_parent_artefacts ignores a record not by the keeper and prints one line for a parent with none",
          done.returncode == 0 and not any(empty.iterdir()) and len(done.stdout.strip().splitlines()) == 1,
          f"exit {done.returncode}, {done.stdout.strip()[:200]}, {done.stderr.strip()[:300]}")  # fmt: skip
    write(stub, "comments.json", [[]])
    done, _ = stub_run(f'source "{common}" && msw_parent_artefacts 50 "{empty}"', stub, tmp)
    check("msw_parent_artefacts hands nothing down from a parent with no comments",
          done.returncode == 0 and not any(empty.iterdir()) and "no keeper approval record" in done.stdout,
          f"exit {done.returncode}, {done.stdout.strip()[:200]}, {done.stderr.strip()[:300]}")  # fmt: skip


def test_record_approval(tmp: Path):
    repo, job, stub = stubbed(tmp)
    script = repo / ".claude" / "skills" / "msw-record-approval" / "record-approval.sh"
    plan = job / "outputs" / "plan.md"
    plan.write_text("# Plan: x\n")
    sha = hashlib.sha256(plan.read_bytes()).hexdigest()
    url = "https://example.invalid/issues/1#issuecomment-42"
    package = {"user": {"login": "bee"}, "created_at": "2026-12-01T10:00:00Z", "html_url": "https://example.invalid/p"}
    package["body"] = f"<!-- mintswarm: plan approval package -->\nPlan sha256: {sha}\n\n## Approval package: plan\n"
    write(stub, "comments.json", [[{"user": {"login": "owner"}, "body": "approve"}, package]])
    for name, body, refusal in (
        ("records a bare Approve", "Approve", None),
        ("records /approve-plan", "/approve-plan", None),
        ("refuses another first line", "changes", "not-approve"),
    ):
        data = {"user": {"login": "owner", "type": "User"}, "body": body, "created_at": "2026-12-02T10:00:00Z"}
        data["updated_at"] = data["created_at"]
        write(stub, "comment.json", data)
        done, log = stub_run(f'bash "{script}" 1 x "{url}" likely-safe plan', stub, tmp)
        clean = "WATCHER-RAN" not in done.stdout + done.stderr
        if refusal is None:
            given = "approval-record --repo example/repo --issue 1 --package "
            ok = done.returncode == 0 and clean and given in log and "--package-url https://example.invalid/p" in log
            ok = ok and "--ruling approved --approver owner --time 2026-12-02T10:00:00Z --answer 42" in log
            ok = ok and "package <!-- mintswarm: plan approval package -->\n" in log and "token set\n" in log
            given = "--answer 42\n" if body == "/approve-plan" else "--answer 42 --command "
            ok = ok and given in log and ("--note" not in log if body == "/approve-plan" else True)
            ok = ok and "record\n" + RECORD.read_text() in log
            ok = ok and log.endswith("state 1 plan approved\nstate 1 implementing\n")
            calls = facts(stub)
            if body == "/approve-plan":
                ok = ok and calls == []
            else:
                want = [
                    "decision",
                    "--repo",
                    "example/repo",
                    "--issue",
                    "1",
                    "--kind",
                    "plan_approval",
                    "--stage",
                    "plan",
                ]
                want += ["--url", url, "--request-url", "https://example.invalid/p", "--time", "2026-12-02T10:00:00Z"]
                want += ["--actor-kind", "human", "--actor", "owner", "--verdict", "approved"]
                ok = ok and calls == [want]
        else:
            ok = done.returncode == 1 and refused(done) == refusal and clean and "record" not in log
        check(f"record-approval plan comment {name}", ok,
              f"exit {done.returncode}, refused {refused(done)}, log {log[-200:]!r}, {done.stderr.strip()[:200]}")  # fmt: skip
    data = {"user": {"login": "owner", "type": "User"}, "body": "approve", "created_at": "2026-12-02T10:00:00Z"}
    data["updated_at"] = data["created_at"]
    write(stub, "comment.json", data)
    done, log = stub_run(f'bash "{script}" 1 x "{url}" likely-safe plan', stub, tmp, MSW_STUB_BINDING="1")
    ok = done.returncode == 1 and refused(done) == "binding-mismatch" and "approval-record " in log
    ok = ok and "\nrecord\n" not in log and "state " not in log and facts(stub) == []
    check("record-approval refuses binding-mismatch when the tool finds a listed artefact changed, posting nothing", ok,
          f"exit {done.returncode}, refused {refused(done)}, log {log[-300:]!r}, {done.stderr.strip()[:200]}")  # fmt: skip
    done, log = stub_run(f'bash "{script}" 1 x "{url}" likely-safe plan', stub, tmp, MSW_STUB_MINT_FAIL="1")
    ok = done.returncode == 2 and refused(done) is None and "approval-record " not in log
    ok = ok and "\nrecord\n" not in log and "state " not in log and facts(stub) == []
    check("record-approval fails with exit 2 and no refusal code when the token mint fails with 1", ok,
          f"exit {done.returncode}, refused {refused(done)}, log {log[-300:]!r}, {done.stderr.strip()[:200]}")  # fmt: skip


def test_record_approval_shadow(tmp: Path):
    """A plan approval publishes the decision record again and links that round from the shadow record."""
    repo, job, stub = stubbed(tmp)
    script = repo / ".claude" / "skills" / "msw-record-approval" / "record-approval.sh"
    plan = job / "outputs" / "plan.md"
    plan.write_text("# Plan: x\n")
    write(job / "outputs", "decision.json", {"tool": "t", "judged_decision": "human", "decision": "human"})
    sha = hashlib.sha256(plan.read_bytes()).hexdigest()
    url = "https://example.invalid/issues/1#issuecomment-42"
    package = {"user": {"login": "bee"}, "created_at": "2026-12-01T10:00:00Z", "html_url": "https://example.invalid/p"}
    package["body"] = f"<!-- mintswarm: plan approval package -->\nPlan sha256: {sha}\n\n## Approval package: plan\n"
    write(stub, "comments.json", [[package]])
    data = {"user": {"login": "owner", "type": "User"}, "body": "Approve", "created_at": "2026-12-02T10:00:00Z"}
    data["updated_at"] = data["created_at"]
    write(stub, "comment.json", data)
    (stub / "shadow-id").write_text("77\n")
    done, log = stub_run(f'bash "{script}" 1 x "{url}" likely-safe plan', stub, tmp)
    ok = done.returncode == 0 and "publish-kind 1 decision decision.json" in log
    ok = ok and "patch\n" in log and "Decision with the maintainer's ruling: https://example.invalid/artefact/1" in log
    check("record-approval links the decision round with the maintainer's ruling from the shadow record", ok,
          f"exit {done.returncode}, log {log[-400:]!r}, {done.stderr.strip()[-300:]}")  # fmt: skip


def test_landing_pre_reads_the_record(tmp: Path):
    """landing-pre.sh's own filter, run on the fixture record as the keeper posts it, captures its
    approver and time; the same record by another login, or a comment that is no record, is not read."""
    script = (SKILLS / "msw-landing-pre" / "landing-pre.sh").read_text().splitlines()
    start = next(i for i, line in enumerate(script) if line.startswith('approval="$(msw_gh api'))
    statement = "\n".join(script[start : start + 2])
    record = RECORD.read_text()
    comments = [
        {"user": {"login": "keeper"}, "created_at": "2026-12-08T10:00:01Z", "body": record},
        {"user": {"login": "bee"}, "created_at": "2026-12-08T10:00:02Z", "body": record},
        {"user": {"login": "keeper"}, "created_at": "2026-12-08T10:00:03Z", "body": "Approved, said someone."},
    ]
    write(tmp, "landing-comments.json", comments)
    run = (
        'msw_gh() { local expr=""; while [ "$#" -gt 0 ]; do [ "$1" != --jq ] || expr="$2"; shift; done;'
        ' jq -r "$expr" "$COMMENTS"; }\n'
        f"keeper=keeper issue=1\n{statement}\nprintf '%s\\n' \"$approval\""
    )
    done = subprocess.run(["bash", "-c", run], capture_output=True, text=True,
                          env={**HERMETIC, "COMMENTS": str(tmp / "landing-comments.json")})  # fmt: skip
    check("landing-pre.sh reads the approver and time of the record tool approval-record prints",
          done.returncode == 0 and done.stdout == "2026-12-08T10:00:01Z\tmaintainer\n",
          f"exit {done.returncode}, {done.stdout!r}, {done.stderr.strip()[:300]}")  # fmt: skip


def test_record_approval_facts(tmp: Path):
    repo, job, stub = stubbed(tmp)
    script = repo / ".claude" / "skills" / "msw-record-approval" / "record-approval.sh"
    plan = job / "outputs" / "plan.md"
    plan.write_text("# Plan: x\n")
    sha = hashlib.sha256(plan.read_bytes()).hexdigest()
    line = f"hand-set #1 by owner package https://example.invalid/issues/1#issuecomment-40 sha256 {sha}"
    for watch, refusal, posted in (("3", "fact-not-recorded", True), ("1", "watcher-failed", False)):
        done, log = stub_run(f'bash "{script}" 1 x --hand-set likely-safe plan', stub, tmp,
                             MSW_STUB_WATCH=watch, MSW_STUB_WATCH_LINE=line)  # fmt: skip
        if posted:
            ok = "record" in log and log.endswith("state 1 plan approved\nstate 1 implementing\n")
            ok = ok and "--note Set by hand to plan approved on the tracker (assessed likely-safe)." in log
            ok = ok and "--answer" not in log and "--command" not in log
        else:
            ok = log == ""
        ok = ok and done.returncode == 1 and refused(done) == refusal and facts(stub) == []
        check(f"record-approval --hand-set with the watcher's exit {watch} refuses {refusal}", ok,
              f"exit {done.returncode}, refused {refused(done)}, log {log[-200:]!r}, {done.stderr.strip()[:300]}")  # fmt: skip
    decomposition = job / "outputs" / "decomposition.md"
    decomposition.write_text("# Decomposition: x\n")
    sha = hashlib.sha256(decomposition.read_bytes()).hexdigest()
    package = {"user": {"login": "bee"}, "created_at": "2026-12-01T10:00:00Z", "html_url": "https://example.invalid/d"}
    package["body"] = f"<!-- mintswarm: decomposition approval package -->\nDecomposition sha256: {sha}\n"
    write(stub, "comments.json", [[package]])
    data = {"user": {"login": "owner", "type": "User"}, "body": "approve", "created_at": "2026-12-02T10:00:00Z"}
    data["updated_at"] = data["created_at"]
    write(stub, "comment.json", data)
    url = "https://example.invalid/issues/1#issuecomment-43"
    for fail, name in (("0", "records the decision and the decomposed root"), ("1", "a failing first call")):
        done, log = stub_run(
            f'bash "{script}" 1 x "{url}" likely-safe decomposition', stub, tmp, MSW_STUB_FACT_FAIL=fail
        )
        calls = facts(stub)
        ok = [c[0] for c in calls] == ["decision", "root"] and flag(calls[0], "--stage") == "decompose"
        ok = (
            ok
            and flag(calls[0], "--kind") == "decomposition_approval"
            and flag(calls[0], "--time") == data["created_at"]
        )
        ok = ok and calls[1][1:] == ["--repo", "example/repo", "--base", git(repo, "rev-parse", "HEAD").strip(),
                                     "--issue", "1", "--outcome", "decomposed", "--end", data["created_at"]]  # fmt: skip
        ok = ok and "record" in log and json.loads((stub / "facts.jsonl").read_text().splitlines()[1])["token"]
        if fail == "0":
            ok = ok and done.returncode == 0
        else:
            ok = (
                ok
                and done.returncode == 1
                and refused(done) == "fact-not-recorded"
                and "fact not recorded" in done.stderr
            )
        check(f"record-approval decomposition {name}", ok,
              f"exit {done.returncode}, calls {calls}, {done.stderr.strip()[:300]}")  # fmt: skip


def test_package_request(tmp: Path):
    repo, _, stub = stubbed(tmp)
    script = repo / ".claude" / "skills" / "msw-package-request" / "package-request.sh"
    url = "https://example.invalid/issues/1#issuecomment-44"
    for kind, stage, login, refusal in (
        ("design", "design", "bee", None),
        ("decomposition", "decompose", "bee", None),
        ("design", "design", "owner", "not-a-package"),
    ):
        comment = {"user": {"login": login}, "created_at": "2026-12-03T09:00:00Z"}
        comment["body"] = f"<!-- mintswarm: {kind} approval package -->\n## Approval package\n"
        write(stub, "comment.json", comment)
        done, log = stub_run(f'bash "{script}" 1 {kind} "{url}"', stub, tmp)
        calls = facts(stub)
        if refusal is None:
            want = ["request", "--repo", "example/repo", "--issue", "1", "--kind", f"{kind}_approval", "--stage", stage]
            ok = (
                done.returncode == 0
                and calls == [want + ["--url", url, "--time", "2026-12-03T09:00:00Z"]]
                and log == ""
            )
            name = f"records the {kind} request at the comment's time"
        else:
            ok = done.returncode == 1 and refused(done) == refusal and calls == []
            name = f"refuses {refusal} for a comment not by the bee"
        check(f"package-request {name}", ok, f"exit {done.returncode}, calls {calls}, {done.stderr.strip()[-600:]}")


def test_pr_ready(tmp: Path):
    repo, _, stub = stubbed(tmp)
    script = repo / ".claude" / "skills" / "msw-pr-ready" / "pr-ready.sh"
    package = write(tmp, "package.md", "## Approval package\n")
    done, log = stub_run(f'bash "{script}" 1 x "{package}"', stub, tmp)
    want = ["request", "--repo", "example/repo", "--issue", "1", "--kind", "landing_approval", "--stage", "landing"]
    want += ["--stage", "review", "--stage", "address", "--url", "https://example.invalid/comment"]
    want += ["--time", "2026-12-03T10:00:00Z"]
    ok = done.returncode == 0 and facts(stub) == [want] and log.startswith("comment 5\nready 5\n")
    ok = ok and log.endswith("state 1 awaiting merge\n")
    check("pr-ready posts the package, then records the request at its created_at after its last write", ok,
          f"exit {done.returncode}, calls {facts(stub)}, log {log!r}, {done.stderr.strip()[:300]}")  # fmt: skip


def test_land_facts(tmp: Path):
    for land, name in (("0", "merged"), ("3", "merged, a fact not recorded"), ("1", "not merged")):
        sub = tmp / f"land-{land}"
        sub.mkdir()
        repo, job, stub = stubbed(sub)
        script = repo / ".claude" / "skills" / "msw-land" / "land.sh"
        done, log = stub_run(f'bash "{script}" 5', stub, sub, MSW_STUB_LAND=land)
        calls = facts(stub)
        if land == "1":
            ok = done.returncode == 2 and calls == [] and "state 1 done" not in log and job.exists()
        else:
            want = ["decision", "--repo", "example/repo", "--issue", "1", "--kind", "landing_approval"]
            want += ["--stage", "landing", "--stage", "review", "--stage", "address"]
            want += ["--url", "https://example.invalid/review", "--time", "2026-12-03T12:00:00Z"]
            want += ["--actor-kind", "human", "--actor", "owner", "--verdict", "approved"]
            ok = calls == [want] and log.endswith("state 1 done\n") and not job.exists()
            ok = ok and "--issue 1" in done.stdout
            if land == "3":
                ok = ok and done.returncode == 1 and refused(done) == "fact-not-recorded"
            else:
                ok = ok and done.returncode == 0
        check(f"land.sh with land.py {name}", ok,
              f"exit {done.returncode}, calls {calls}, log {log[-200:]!r}, {done.stderr.strip()[-300:]}")  # fmt: skip


def review(state: str, number: int, at: str, login: str = "owner") -> dict:
    return {"state": state, "html_url": f"https://example.invalid/review-{number}", "submitted_at": at,
            "user": {"login": login}}  # fmt: skip


def test_land_review_pages(tmp: Path):
    """land.sh reads every page of the reviews and takes the latest APPROVED one, or records nothing."""
    pages = [
        [review("APPROVED", 1, "2026-12-02T09:00:00Z", "someone"), review("COMMENTED", 2, "2026-12-02T10:00:00Z")],
        [review("CHANGES_REQUESTED", 4, "2026-12-03T09:00:00Z")],
        [review("COMMENTED", 5, "2026-12-03T10:00:00Z"), review("APPROVED", 3, "2026-12-04T09:00:00Z")],
    ]
    none = [[review("COMMENTED", 1, "2026-12-02T09:00:00Z"), review("CHANGES_REQUESTED", 2, "2026-12-03T09:00:00Z")]]
    for name, answer in (("multi-page", pages), ("no approval", none)):
        sub = tmp / name.replace(" ", "-")
        sub.mkdir()
        repo, _, stub = stubbed(sub)
        write(stub, "reviews.json", answer)
        script = repo / ".claude" / "skills" / "msw-land" / "land.sh"
        done, log = stub_run(f'bash "{script}" 5', stub, sub)
        calls = facts(stub)
        if answer is pages:
            want = ["decision", "--repo", "example/repo", "--issue", "1", "--kind", "landing_approval"]
            want += ["--stage", "landing", "--stage", "review", "--stage", "address"]
            want += ["--url", "https://example.invalid/review-3", "--time", "2026-12-04T09:00:00Z"]
            want += ["--actor-kind", "human", "--actor", "owner", "--verdict", "approved"]
            ok = done.returncode == 0 and calls == [want]
        else:
            line = "fact not recorded: decision landing_approval: no APPROVED review of PR #5 read"
            ok = done.returncode == 1 and refused(done) == "fact-not-recorded" and calls == []
            ok = ok and line in done.stderr
        ok = ok and log.endswith("state 1 done\n")
        check(f"land.sh reviews {name}", ok,
              f"exit {done.returncode}, calls {calls}, log {log[-200:]!r}, {done.stderr.strip()[-300:]}")  # fmt: skip


FAKE_BOT_GH = r"""#!/usr/bin/env bash
# a fake bot-gh.sh for file-children.py: issues created as 11, 12, ...; ids are the number times 10
state="$(dirname "$0")/bot-gh.count"
case "$*" in
*"repos/{owner}/{repo}/issues -f"*)
    n=$(( $(cat "$state" 2>/dev/null || echo 10) + 1 )); echo "$n" > "$state"
    printf '%s\n' "$*" >> "$(dirname "$0")/bot-gh.created"
    [ "${MSW_STUB_CREATE_FAIL:-}" != "$n" ] || { echo "create fails" >&2; exit 1; }
    printf '{"number": %s, "id": %s0, "created_at": "2026-12-03T10:0%s:00Z"}
' "$n" "$n" "$(( n - 10 ))" ;;
*"--paginate repos/{owner}/{repo}/issues/1/sub_issues"*) printf '%s\n' ${MSW_STUB_LINKED:-} ;;
*"-X POST repos/{owner}/{repo}/issues/1/sub_issues"*)
    printf '%s\n' "$*" >> "$(dirname "$0")/bot-gh.linked"
    refused="$(dirname "$0")/bot-gh.refused"
    args="$*"
    if [ -n "${MSW_STUB_LINK_REFUSE:-}" ] && [ "${args##*=}" = "${MSW_STUB_LINK_REFUSE}" ] && [ ! -e "$refused" ]; then
        touch "$refused"; echo "not found" >&2; exit 1
    fi ;;
*"--jq {id, created_at}"*) n="${2##*/}"; printf '{"id": %s0, "created_at": "2026-12-03T10:0%s:00Z"}\n' "$n" "$(( n - 10 ))" ;;
*dependencies*) [ -z "${MSW_STUB_ALREADY:-}" ] || { echo "already added" >&2; exit 1; } ;;
*"--jq .id"*) n="${3##*/}"; echo "${n}0" ;;
*) echo "fake bot-gh.sh: unstubbed $*" >&2; exit 1 ;;
esac
"""
FAKE_RUNNER = r"""#!/usr/bin/env bash
# as the binary: a path-only tool given --worktree exits 2
if [ "${2:-}" = frontmatter ] && [ "${3:-}" = --worktree ]; then
    echo "fake runner: tool frontmatter refuses --worktree" >&2
    exit 2
fi
# tool frontmatter show: the real binary's answer with $MSW_STUB_REAL, else $MSW_STUB/frontmatter.json
if [ "${2:-}" = frontmatter ]; then
    if [ -n "${MSW_STUB_REAL:-}" ]; then exec "$MSW_STUB_REAL" "$@"; fi
    cat "${MSW_STUB:?}/frontmatter.json"
    exit 0
fi
log="${MSW_STUB:?}/facts.jsonl"
python3 -I -c 'import json, os, sys; a = sys.argv[3:]; w = a[1] if a[:1] == ["--worktree"] else ""; a = a[2:] if w else a; print(json.dumps({"argv": a, "worktree": w, "token": os.environ.get("MSW_TOKEN", "")}))' "$@" >>"$log"
[ "${MSW_STUB_FACT_FAIL:-0}" != "$(( $(wc -l <"$log") ))" ] || exit 2
"""


def test_file_children(tmp: Path):
    repo, _, stub = stubbed(tmp)
    github = repo / ".mintswarm" / "dogfood" / "github"
    (github / "bot-gh.sh").write_text(FAKE_BOT_GH)
    (github / "bot-gh.sh").chmod(0o755)
    (github / "reclassify.py").write_text("")
    runner = tmp / "fake-runner"
    runner.write_text(FAKE_RUNNER)
    runner.chmod(0o755)
    config = "tracker:\n  kinds:\n    source: issue_types\n    implementation: {issue_type: Task}\n"
    config += "  ingest: {trusted: {labels: [acme-trusted]}}\n"
    (repo / ".mintswarm" / "config.yaml").write_text(config)
    git(repo, "add", ".mintswarm/config.yaml")
    git(repo, "-c", "user.name=selftest", "-c", "user.email=selftest", "commit", "-q", "-m", "config")
    base = git(repo, "rev-parse", "HEAD").strip()
    children = [
        {"key": "a", "kind": "implementation", "title": "A", "components": ["agents"], "external_waits": [7]},
        {"key": "b", "kind": "implementation", "title": "B", "components": ["agents"], "depends_on": ["a"]},
    ]
    frontmatter = {"status": "complete", "artefact": "decomposition", "reason": "", "children": children}
    (stub / "frontmatter.json").write_text(json.dumps(frontmatter) + "\n")
    section = (
        "#### Problem\n\nIt is needed.\n\n#### Suggested approach\n\n- Do it.\n\n##### Detail\n\n"
        "```text\n#### fenced\n```\n\n#### Non-goals\n\n- None.\n\n#### Acceptance criteria\n\n1. It is done.\n\n"
    )
    head = "".join(f"  - {json.dumps(child)}\n" for child in children)
    text = (
        '---\nstatus: complete\nartefact: decomposition\nreason: ""\nchildren:\n'
        + head
        + "---\n# Decomposition\n\n## Children\n\n### a\n\n"
        + section
        + "### b\n\n"
        + section
        + "## Coverage\n"
    )
    decomposition = write(tmp, "decomposition.md", text)
    real = {"MSW_STUB_REAL": REAL["MSW_STUB_REAL"]} if REAL else {}
    script = repo / ".claude" / "skills" / "msw-judged-decomposition" / "file-children.py"
    for fail, already, name in (
        ("0", "", "records a sub_issue per child and a blocked_by per dependency"),
        ("1", "", "a failing first call: every call runs, and it exits 3"),
        ("0", "1", "an already added dependency records no blocked_by"),
    ):
        (github / "bot-gh.count").unlink(missing_ok=True)
        mapfile = tmp / "map.json"
        mapfile.unlink(missing_ok=True)
        (stub / "facts.jsonl").write_text("")
        env = dict(HERMETIC, MSW_STUB=str(stub), MSW_RUST_BIN=str(runner), MSW_REPO="Example/Repo",
                   MSW_TOKEN="stub-token", MSW_STUB_FACT_FAIL=fail, MSW_STUB_ALREADY=already, **real)  # fmt: skip
        (github / "bot-gh.created").unlink(missing_ok=True)
        done = subprocess.run([sys.executable, "-I", str(script), "1", decomposition, str(mapfile), "L", "A", base],
                              capture_output=True, text=True, env=env)  # fmt: skip
        calls = [json.loads(line) for line in (stub / "facts.jsonl").read_text().splitlines()]
        got = [(c["argv"][4], json.loads(c["argv"][8])["attributes"]["mintswarm.link.kind"],
                json.loads(c["argv"][8])["attributes"]["mintswarm.link.target"]) for c in calls]  # fmt: skip
        want = [("1", "sub_issue", "github.com/example/repo#11"), ("1", "sub_issue", "github.com/example/repo#12")]
        if not already:
            want.append(("11", "blocked_by", "github.com/example/repo#7"))
            want.append(("12", "blocked_by", "github.com/example/repo#11"))
        here = os.path.realpath(repo)
        ok = got == want and all(c["token"] == "stub-token" and c["argv"][6] == base for c in calls)
        ok = ok and all(os.path.realpath(c["worktree"]) == here for c in calls)
        ok = ok and done.returncode == (3 if fail == "1" else 0)
        check(f"file-children {name}", ok, f"exit {done.returncode}, calls {got}, {done.stderr.strip()[-600:]}")
    created = (github / "bot-gh.created").read_text()
    check(
        "file-children bodies: the Child of line, then the keyed section with its headings shifted up two levels",
        "body=Child of #1, key `a`, after: none." in created
        and "body=Child of #1, key `b`, after: `a`." in created
        and "\n\n## Problem\n\nIt is needed." in created
        and "\n### Detail\n" in created
        and "\n#### fenced\n" in created
        and "\n## Acceptance criteria\n\n1. It is done." in created
        and "### a" not in created,
        created[-600:],
    )
    check(
        "file-children labels each child with the config's trusted labels, never a built-in one",
        created.count("repos/{owner}/{repo}/issues -f") == 2
        and created.count(" -f labels[]=acme-trusted -f labels[]=component:agents --jq") == 2
        and "labels[]=mintswarm" not in created,
        created[-600:],
    )
    # A call failing partway: the sub-issue already filed is still recorded, and it exits 1.
    (github / "bot-gh.count").unlink(missing_ok=True)
    (tmp / "map.json").unlink(missing_ok=True)
    (stub / "facts.jsonl").write_text("")
    env = dict(HERMETIC, MSW_STUB=str(stub), MSW_RUST_BIN=str(runner), MSW_REPO="Example/Repo",
               MSW_TOKEN="stub-token", MSW_STUB_CREATE_FAIL="12", **real)  # fmt: skip
    done = subprocess.run([sys.executable, "-I", str(script), "1", decomposition, str(tmp / "map.json"), "L", "A", base],
                          capture_output=True, text=True, env=env)  # fmt: skip
    calls = [json.loads(line) for line in (stub / "facts.jsonl").read_text().splitlines()]
    got = [json.loads(c["argv"][8])["attributes"]["mintswarm.link.target"] for c in calls]
    check("file-children a call failing partway still records the links made, then exits 1",
          done.returncode == 1 and got == ["github.com/example/repo#11"],
          f"exit {done.returncode}, calls {got}, {done.stderr.strip()[-300:]}")  # fmt: skip
    # An existing child: not filed and no sub-issue, its number mapped, its links made on it.
    children = [
        {"key": "a", "kind": "implementation", "title": "A", "components": ["agents"]},
        {
            "key": "x",
            "kind": "implementation",
            "title": "X",
            "components": ["agents"],
            "existing": 40,
            "depends_on": ["a"],
            "external_waits": [7],
        },
        {"key": "b", "kind": "implementation", "title": "B", "components": ["agents"], "depends_on": ["x"]},
    ]
    frontmatter = {"status": "complete", "artefact": "decomposition", "reason": "", "children": children}
    (stub / "frontmatter.json").write_text(json.dumps(frontmatter) + "\n")
    head = "".join(f"  - {json.dumps(child)}\n" for child in children)
    text = '---\nstatus: complete\nartefact: decomposition\nreason: ""\nchildren:\n' + head + "---\n# Decomposition\n\n"
    text += "## Children\n\n" + "".join(f"### {child['key']}\n\n{section}" for child in children) + "## Coverage\n"
    decomposition = write(tmp, "existing.md", text)
    for name in ("bot-gh.count", "bot-gh.created"):
        (github / name).unlink(missing_ok=True)
    mapfile = tmp / "existing-map.json"
    mapfile.unlink(missing_ok=True)
    (stub / "facts.jsonl").write_text("")
    env = dict(HERMETIC, MSW_STUB=str(stub), MSW_RUST_BIN=str(runner), MSW_REPO="Example/Repo",
               MSW_TOKEN="stub-token", **real)  # fmt: skip
    done = subprocess.run([sys.executable, "-I", str(script), "1", decomposition, str(mapfile), "L", "A", base],
                          capture_output=True, text=True, env=env)  # fmt: skip
    calls = [json.loads(line) for line in (stub / "facts.jsonl").read_text().splitlines()]
    got = [(c["argv"][4], json.loads(c["argv"][8])["attributes"]["mintswarm.link.kind"],
            json.loads(c["argv"][8])["attributes"]["mintswarm.link.target"]) for c in calls]  # fmt: skip
    want = [
        ("1", "sub_issue", "github.com/example/repo#11"),
        ("1", "sub_issue", "github.com/example/repo#12"),
        ("40", "blocked_by", "github.com/example/repo#11"),
        ("40", "blocked_by", "github.com/example/repo#7"),
        ("12", "blocked_by", "github.com/example/repo#40"),
    ]
    created = (github / "bot-gh.created").read_text()
    numbers = json.loads(mapfile.read_text()) if mapfile.exists() else None
    ok = done.returncode == 0 and got == want and numbers == {"a": "11", "x": "40", "b": "12"}
    ok = ok and created.count("repos/{owner}/{repo}/issues -f") == 2 and "key `x`" not in created
    check("file-children an existing child is not filed and takes its blocked-by links on its issue", ok,
          f"exit {done.returncode}, map {numbers}, calls {got}, {done.stderr.strip()[-300:]}")  # fmt: skip

    # A link GitHub refuses right after the child is created is tried again, and the child is mapped first.
    children = [
        {"key": "a", "kind": "implementation", "title": "A", "components": ["agents"]},
        {"key": "b", "kind": "implementation", "title": "B", "components": ["agents"], "depends_on": ["a"]},
    ]
    frontmatter = {"status": "complete", "artefact": "decomposition", "reason": "", "children": children}
    (stub / "frontmatter.json").write_text(json.dumps(frontmatter) + "\n")
    head = "".join(f"  - {json.dumps(child)}\n" for child in children)
    text = '---\nstatus: complete\nartefact: decomposition\nreason: ""\nchildren:\n' + head + "---\n# Decomposition\n\n"
    text += "## Children\n\n" + "".join(f"### {child['key']}\n\n{section}" for child in children) + "## Coverage\n"
    decomposition = write(tmp, "linking.md", text)
    for name in ("bot-gh.count", "bot-gh.created", "bot-gh.linked", "bot-gh.refused"):
        (github / name).unlink(missing_ok=True)
    mapfile = tmp / "linking-map.json"
    mapfile.unlink(missing_ok=True)
    (stub / "facts.jsonl").write_text("")
    env = dict(HERMETIC, MSW_STUB=str(stub), MSW_RUST_BIN=str(runner), MSW_REPO="Example/Repo",
               MSW_TOKEN="stub-token", MSW_STUB_LINK_REFUSE="110", **real)  # fmt: skip
    done = subprocess.run([sys.executable, "-I", str(script), "1", decomposition, str(mapfile), "L", "A", base],
                          capture_output=True, text=True, env=env)  # fmt: skip
    linked = (github / "bot-gh.linked").read_text().splitlines() if (github / "bot-gh.linked").exists() else []
    numbers = json.loads(mapfile.read_text()) if mapfile.exists() else None
    ok = done.returncode == 0 and numbers == {"a": "11", "b": "12"}
    ok = ok and [line.rsplit("=", 1)[1] for line in linked] == ["110", "110", "120"]
    check("file-children a sub-issue link GitHub refuses at first is tried again", ok,
          f"exit {done.returncode}, map {numbers}, links {linked}, {done.stderr.strip()[-300:]}")  # fmt: skip
    # A rerun after a link failed: the mapped child is linked, never filed again, and the rest are filed.
    for name in ("bot-gh.created", "bot-gh.linked", "bot-gh.refused"):
        (github / name).unlink(missing_ok=True)
    (github / "bot-gh.count").write_text("11\n")
    mapfile.write_text(json.dumps({"a": "11"}))
    (stub / "facts.jsonl").write_text("")
    env = dict(HERMETIC, MSW_STUB=str(stub), MSW_RUST_BIN=str(runner), MSW_REPO="Example/Repo",
               MSW_TOKEN="stub-token", MSW_STUB_LINKED="", **real)  # fmt: skip
    done = subprocess.run([sys.executable, "-I", str(script), "1", decomposition, str(mapfile), "L", "A", base],
                          capture_output=True, text=True, env=env)  # fmt: skip
    created = (github / "bot-gh.created").read_text() if (github / "bot-gh.created").exists() else ""
    linked = (github / "bot-gh.linked").read_text().splitlines() if (github / "bot-gh.linked").exists() else []
    calls = [json.loads(line) for line in (stub / "facts.jsonl").read_text().splitlines()]
    got = [json.loads(c["argv"][8])["attributes"]["mintswarm.link.target"] for c in calls]
    numbers = json.loads(mapfile.read_text())
    ok = done.returncode == 0 and numbers == {"a": "11", "b": "12"} and created.count("issues -f") == 1
    ok = ok and "key `a`" not in created and [line.rsplit("=", 1)[1] for line in linked] == ["110", "120"]
    ok = ok and got[:2] == ["github.com/example/repo#11", "github.com/example/repo#12"]
    check("file-children a rerun links a filed child it did not link, and never files it again", ok,
          f"exit {done.returncode}, map {numbers}, links {linked}, facts {got}, {done.stderr.strip()[-300:]}")  # fmt: skip
    # A rerun finds the child already linked: no second link.
    (github / "bot-gh.linked").unlink(missing_ok=True)
    mapfile.write_text(json.dumps({"a": "11", "b": "12"}))
    env["MSW_STUB_LINKED"] = "11 12"
    done = subprocess.run([sys.executable, "-I", str(script), "1", decomposition, str(mapfile), "L", "A", base],
                          capture_output=True, text=True, env=env)  # fmt: skip
    check("file-children a rerun leaves the children already linked alone",
          done.returncode == 0 and not (github / "bot-gh.linked").exists(),
          f"exit {done.returncode}, {done.stderr.strip()[-300:]}")  # fmt: skip


def real_append(journal: Path, fact: dict):
    subprocess.run([REAL["MSW_STUB_REAL"], "tool", "fact", "append", "--json", json.dumps(fact)],
                   env={**HERMETIC, "MINTSWARM_JOURNAL": str(journal)}, check=True, capture_output=True)  # fmt: skip


def seed(journal: Path, stage: str = None, judge: str = "plan"):
    """Real lines for #1 of example/repo: a started run at STAGE (none when None), and a judge's confidence."""
    journal.mkdir(parents=True, exist_ok=True)
    item = {"mintswarm.item.tracker": "github.com", "mintswarm.item.repository": "example/repo",
            "mintswarm.item.number": 1, "mintswarm.item.kind": "implementation", "mintswarm.item.components": []}  # fmt: skip
    live = {"mintswarm.provenance": "live", "mintswarm.provenance.source": "session"}
    if stage:
        attributes = {**live, "mintswarm.stage": stage, "mintswarm.harness": "claude", "mintswarm.round": 1,
                      "mintswarm.run.id": f"agent-{stage}", "mintswarm.trigger": "pipeline"}  # fmt: skip
        real_append(journal, {"kind": "stage_run_started", "item": item, "time": 1796000000000000000,
                              "concerns": {"span": "stage_run", "local": [f"agent-{stage}"]}, "attributes": attributes})  # fmt: skip
    attributes = {**live, "mintswarm.judge": judge, "mintswarm.confidence.value": 0.85,
                  "mintswarm.confidence.band": "likely-safe", "mintswarm.confidence.threshold": 0.8}  # fmt: skip
    real_append(journal, {"kind": "confidence_scored", "item": item, "time": 1796000100000000000,
                          "concerns": {"span": "stage_run", "local": ["agent-judge"]}, "attributes": attributes})  # fmt: skip


def journal_lines(journal: Path) -> list:
    """Each journal line as [eventName or span name, attribute keys...]."""
    found = []
    for path in sorted(journal.glob("*.jsonl")):
        for line in path.read_text().splitlines():
            data = json.loads(line)
            for resource in data.get("resourceLogs", []):
                for scope in resource["scopeLogs"]:
                    found += [[r["eventName"]] + [a["key"] for a in r["attributes"]] for r in scope["logRecords"]]
            for resource in data.get("resourceSpans", []):
                for scope in resource["scopeSpans"]:
                    found += [[s["name"]] + [a["key"] for a in s["attributes"]] for s in scope["spans"]]
    return found


def test_real_facts(tmp: Path):
    """The real binary writes the request of pr-ready.sh and the decision of land.sh, then a placeholder."""
    journal = tmp / "journal"
    seed(journal, "landing", "landing")
    repo, _, stub = stubbed(tmp / "landing")
    package = write(tmp, "package.md", "## Approval package\n")
    ready, _ = stub_run(f'bash "{repo}/.claude/skills/msw-pr-ready/pr-ready.sh" 1 x "{package}"', stub, tmp,
                        MINTSWARM_JOURNAL=str(journal))  # fmt: skip
    landed, _ = stub_run(f'bash "{repo}/.claude/skills/msw-land/land.sh" 5', stub, tmp, MINTSWARM_JOURNAL=str(journal))
    names = [line[0] for line in journal_lines(journal)]
    want = ["mintswarm.stage_run.started", "mintswarm.confidence.scored", "mintswarm.decision.requested",
            "mintswarm.wait.started", "mintswarm.decision.taken", "mintswarm.wait human"]  # fmt: skip
    check("rust: pr-ready.sh and land.sh write the request, its wait, the decision and the wait span",
          ready.returncode == 0 and landed.returncode == 0 and names == want,
          f"{ready.returncode} {landed.returncode} {names} {ready.stderr[-300:]} {landed.stderr[-300:]}")  # fmt: skip
    taken = [line for line in journal_lines(journal) if line[0] == "mintswarm.decision.taken"]
    keys = set(taken[0]) if taken else set()
    wanted = {"mintswarm.decision.url", "mintswarm.actor.kind", "mintswarm.actor.id", "mintswarm.decision.verdict"}
    check("rust: the decision carries its URL, actor and verdict", wanted <= keys, str(sorted(keys)))
    journal = tmp / "placeholder"
    seed(journal, None, "decomposition")
    repo, job, stub = stubbed(tmp / "placeholder-repo")
    decomposition = job / "outputs" / "decomposition.md"
    decomposition.write_text("# Decomposition: x\n")
    sha = hashlib.sha256(decomposition.read_bytes()).hexdigest()
    package = {"user": {"login": "bee"}, "created_at": "2026-12-01T10:00:00Z", "html_url": "https://example.invalid/d"}
    package["body"] = f"<!-- mintswarm: decomposition approval package -->\nDecomposition sha256: {sha}\n"
    write(stub, "comments.json", [[package]])
    data = {"user": {"login": "owner", "type": "User"}, "body": "approve", "created_at": "2026-12-02T10:00:00Z"}
    data["updated_at"] = data["created_at"]
    write(stub, "comment.json", data)
    url = "https://example.invalid/issues/1#issuecomment-43"
    done, _ = stub_run(f'bash "{repo}/.claude/skills/msw-record-approval/record-approval.sh" 1 x "{url}" likely-safe decomposition',
                       stub, tmp, MINTSWARM_JOURNAL=str(journal))  # fmt: skip
    gaps = []
    for path in journal.glob("*.jsonl"):
        for line in path.read_text().splitlines():
            for resource in json.loads(line).get("resourceLogs", []):
                for record in resource["scopeLogs"][0]["logRecords"]:
                    if record["eventName"] == "mintswarm.decision.taken":
                        gaps += [v["stringValue"] for a in record["attributes"] if a["key"] == "mintswarm.provenance.gaps"
                                 for v in a["value"]["arrayValue"]["values"]]  # fmt: skip
    check("rust: without a started run or a request the decision carries both gaps",
          done.returncode == 0 and sorted(gaps) == ["request_unrecorded", "run_unrecorded"],
          f"exit {done.returncode}, gaps {gaps}, {done.stderr[-300:]}")  # fmt: skip


# A stand-in for plan-record.sh: the decision record, the binding lines and the URLs plan_decide
# and plan_publish would set, so the package and judged-plan scripts run their own steps and fact
# calls only.
PLAN_RECORD = r"""
plan_decide() {
    cp "$MSW_STUB/decision.json" "$(msw_job_dir "$1" "$2")/outputs/decision.json"
    PLAN_BINDING="plan $MSW_STUB_SHA 9 https://example.invalid/plan"
    ANALYSIS_BINDING="analysis $MSW_STUB_SHA 9 https://example.invalid/analysis"
    export PLAN_BINDING ANALYSIS_BINDING
}
plan_publish() {
    PLAN_URL=https://example.invalid/plan ASSESSMENT_URL=https://example.invalid/assessment
    DECISION_URL=https://example.invalid/decision SHADOW_URL=https://example.invalid/shadow
    TLDR_URL=https://example.invalid/tldr
    DECISION_BINDING="decision $MSW_STUB_SHA 9 https://example.invalid/decision"
    export PLAN_URL ASSESSMENT_URL DECISION_URL SHADOW_URL TLDR_URL DECISION_BINDING
    msw_stub_log "plan-publish $1"
}
"""
ASSESSMENT = (
    '---\n{"status": "complete", "artefact": "assessment", "questions": [], "reason": "", "envelope": '
    '{"confidence": 92, "band": "likely-safe", "reason": "r", "hard_triggers": []}}\n---\n# Assessment\n\nr\n'
)


def plan_job(tmp: Path) -> tuple:
    """A stubbed copy with the plan-record stand-in, a plan, an analysis and an assessment for #1 x."""
    repo, job, stub = stubbed(tmp)
    (repo / ".claude" / "skills" / "msw-plan-package" / "plan-record.sh").write_text(PLAN_RECORD)
    (job / "inputs" / "artefacts").mkdir()
    text = plan_text()
    (job / "inputs" / "artefacts" / "plan.md").write_text(text)
    (job / "inputs" / "artefacts" / "analysis.md").write_text("# Analysis\n")
    write(job / "inputs" / "artefacts", "analysis.result.json", {"status": "complete"})
    (job / "outputs" / "assessment.md").write_text(ASSESSMENT)
    rec = {
        "tool": P.PLAN_TOOL,
        "version": 5,
        "mode": "judged",
        "decision": "human",
        "subject": {"plan": {"sha256": hashlib.sha256(text.encode()).hexdigest()}, "base": {"commit": BASE}},
        "layers": {"floor": floor("require-human-paths"), "judgement": plan_judgement(92)},
    }
    write(stub, "decision.json", rec)
    write(job / "outputs", "floor-run1.json", floor())
    write(stub, "comments.json", [[]])
    assessment = write(tmp, "assessment.md", ASSESSMENT)
    return repo, job, stub, assessment


def test_plan_package_facts(tmp: Path):
    repo, _, stub, assessment = plan_job(tmp)
    note = write(tmp, "note.md", "- **Size:** S.\n")
    script = repo / ".claude" / "skills" / "msw-plan-package" / "plan-package.sh"
    done, log = stub_run(f'bash "{script}" 1 x "{assessment}" "{note}"', stub, tmp)
    want = ["request", "--repo", "example/repo", "--issue", "1", "--kind", "plan_approval", "--stage", "plan"]
    want += ["--url", "https://example.invalid/comment", "--time", "2026-12-03T10:00:00Z"]
    ok = done.returncode == 0 and facts(stub) == [want] and log.endswith("state 1 awaiting approval\n")
    check("plan-package records the plan request at the package's created_at, after its last write", ok,
          f"exit {done.returncode}, calls {facts(stub)}, log {log[-200:]!r}, {done.stderr.strip()[-300:]}")  # fmt: skip
    package = (stub / "comments.md").read_text()
    check("plan-package's package lists the related rows after its list items", f").\n\n{STUB_RELATED}\n" in package,
          package[-400:])  # fmt: skip
    head = package_head("plan", ("plan", "analysis", "decision"))
    check("plan-package's package binds the plan, the analysis and the decision from its third line",
          package.startswith(head), package[:400])  # fmt: skip
    record = (ROOT / ".claude" / "skills" / "msw-plan-package" / "plan-record.sh").read_text()
    decide = record[record.index("plan_decide() {") : record.index("plan_publish() {")]
    publish = 'ANALYSIS_BINDING="$(msw_publish "$issue" "$job/inputs/artefacts/analysis.result.json")"'
    check("plan_decide republishes the analysis before plan_publish posts any comment", publish in decide,
          decide[-400:])  # fmt: skip


def package_head(kind: str, kinds: tuple) -> str:
    """The first lines of a package of `kind` whose binding list holds `kinds`, each from a stub binding line."""
    entries = "".join(f"{k} {STUB_SHA} 9\n" for k in kinds)
    label = kind.capitalize()
    return f"<!-- mintswarm: {kind} approval package -->\n{label} sha256: {STUB_SHA}\n<!-- mintswarm: bindings\n{entries}-->\n\n## "


def test_plan_package_needs_the_analysis_record(tmp: Path):
    """plan-package.sh fails on a job without the analysis record, before it publishes or posts anything."""
    repo, job, stub, assessment = plan_job(tmp)
    (job / "inputs" / "artefacts" / "analysis.result.json").unlink()
    note = write(tmp, "note.md", "- **Size:** S.\n")
    script = repo / ".claude" / "skills" / "msw-plan-package" / "plan-package.sh"
    done, log = stub_run(f'bash "{script}" 1 x "{assessment}" "{note}"', stub, tmp)
    ok = done.returncode == 2 and facts(stub) == [] and (stub / "comments.md").read_text() == ""
    ok = ok and not any(line.startswith(("publish", "comment", "record", "plan-publish")) for line in log.splitlines())
    check("plan-package without the analysis record fails before any publish or comment", ok,
          f"exit {done.returncode}, calls {facts(stub)}, log {log[-200:]!r}, {done.stderr.strip()[-300:]}")  # fmt: skip


def test_judged_plan_facts(tmp: Path):
    repo, _, stub, assessment = plan_job(tmp)
    script = repo / ".claude" / "skills" / "msw-judged-plan" / "judged-plan.sh"
    for fail, name in (("0", "records the delegated decision at the record's created_at"), ("1", "a failed call")):
        done, log = stub_run(
            f'bash "{script}" 1 x "{assessment}"', stub, tmp, MSW_STUB_FACT_FAIL=fail, MSW_RUST_BIN=show_binary(tmp)
        )
        want = ["decision", "--repo", "example/repo", "--issue", "1", "--kind", "plan_approval", "--stage", "plan"]
        want += ["--url", "https://example.invalid/record", "--time", "2026-12-03T11:00:00Z"]
        want += ["--actor-kind", "delegated", "--actor", "keeper", "--verdict", "approved"]
        ok = facts(stub) == [want] and log.endswith("state 1 plan approved\nstate 1 implementing\n")
        if fail == "0":
            ok = ok and done.returncode == 0
        else:
            ok = ok and done.returncode == 1 and refused(done) == "fact-not-recorded"
        check(f"judged-plan {name}", ok,
              f"exit {done.returncode}, calls {facts(stub)}, log {log[-200:]!r}, {done.stderr.strip()[-300:]}")  # fmt: skip


def test_judged_decomposition_facts(tmp: Path):
    for filed, name in (("0", "filed"), ("3", "filed, a link not recorded")):
        sub = tmp / f"filed-{filed}"
        sub.mkdir()
        repo, job, stub = stubbed(sub)
        (job / "inputs" / "artefacts").mkdir()
        (job / "inputs" / "artefacts" / "decomposition.md").write_text(decomposition_text(related=[]))
        write(job / "inputs" / "artefacts", "analysis.result.json", {"status": "complete"})
        (job / "inputs" / "issue.md").write_text("# x\n")
        children = repo / ".claude" / "skills" / "msw-judged-decomposition" / "file-children.py"
        children.write_text("import os\nimport sys\n\nprint('filed', os.environ.get('MSW_TOKEN'))\n"
                            "sys.exit(int(os.environ.get('MSW_STUB_FILE', '0')))\n")  # fmt: skip
        assessment = write(sub, "assessment.md", ASSESSMENT)
        script = repo / ".claude" / "skills" / "msw-judged-decomposition" / "judged-decomposition.sh"
        done, log = stub_run(
            f'bash "{script}" 1 x "{assessment}"', stub, sub, MSW_STUB_FILE=filed, MSW_RUST_BIN=show_binary(sub)
        )
        calls = facts(stub)
        item = ["--repo", "example/repo", "--issue", "1", "--kind", "decomposition_approval", "--stage", "decompose"]
        want = [
            ["request"] + item + ["--url", "https://example.invalid/comment", "--time", "2026-12-03T10:00:00Z"],
            ["decision"] + item + ["--url", "https://example.invalid/record", "--request-url",
                                   "https://example.invalid/comment", "--time", "2026-12-03T11:00:00Z",
                                   "--actor-kind", "delegated", "--actor", "keeper", "--verdict", "approved"],
            ["root", "--repo", "example/repo", "--base", git(repo, "rev-parse", "HEAD").strip(), "--issue", "1",
             "--outcome", "decomposed", "--end", "2026-12-03T11:00:00Z"],
        ]  # fmt: skip
        ok = calls == want and "filed stub-token" in done.stdout and log.endswith("state 1 implementing\n")
        posted = (stub / "comments.md").read_text()
        ok = ok and f"confidence of at least 80.\n\n{STUB_RELATED}\n\n## Commands" in posted
        ok = ok and posted.startswith(package_head("decomposition", ("decomposition", "analysis")))
        ok = ok and f"- Decomposition sha256: {STUB_SHA}\n" in log
        if filed == "0":
            ok = ok and done.returncode == 0
        else:
            ok = ok and done.returncode == 1 and refused(done) == "fact-not-recorded"
        check(f"judged-decomposition {name}: request, delegated decision and decomposed root", ok,
              f"exit {done.returncode}, calls {calls}, log {log[-200:]!r}, {done.stderr.strip()[-300:]}")  # fmt: skip


def test_judged_decomposition_related_stop(tmp: Path):
    """A decomposition with a duplicate row refuses related-stop before anything is published."""
    repo, job, stub = stubbed(tmp)
    (job / "inputs" / "artefacts").mkdir()
    text = decomposition_text(related=related_rows(("#12", "duplicate")))
    (job / "inputs" / "artefacts" / "decomposition.md").write_text(text)
    write(job / "inputs" / "artefacts", "analysis.result.json", {"status": "complete"})
    (job / "inputs" / "issue.md").write_text("# x\n")
    assessment = write(tmp, "assessment.md", ASSESSMENT)
    script = repo / ".claude" / "skills" / "msw-judged-decomposition" / "judged-decomposition.sh"
    done, log = stub_run(f'bash "{script}" 1 x "{assessment}"', stub, tmp, MSW_RUST_BIN=show_binary(tmp))
    ok = done.returncode == 1 and refused(done) == "related-stop" and facts(stub) == []
    ok = ok and not any(line.startswith(("comment", "publish", "record", "state")) for line in log.splitlines())
    check("judged-decomposition on a duplicate row refuses related-stop, posting nothing", ok,
          f"exit {done.returncode}, calls {facts(stub)}, log {log[-200:]!r}, {done.stderr.strip()[-300:]}")  # fmt: skip


def test_judged_decomposition_needs_the_analysis_record(tmp: Path):
    """judged-decomposition.sh fails on a job without the analysis record, before the floor or any publish."""
    repo, job, stub = stubbed(tmp)
    (job / "inputs" / "artefacts").mkdir()
    (job / "inputs" / "artefacts" / "decomposition.md").write_text(decomposition_text(related=[]))
    (job / "inputs" / "issue.md").write_text("# x\n")
    assessment = write(tmp, "assessment.md", ASSESSMENT)
    script = repo / ".claude" / "skills" / "msw-judged-decomposition" / "judged-decomposition.sh"
    done, log = stub_run(f'bash "{script}" 1 x "{assessment}"', stub, tmp, MSW_RUST_BIN=show_binary(tmp))
    ok = done.returncode == 2 and facts(stub) == [] and (stub / "comments.md").read_text() == ""
    ok = ok and not any(line.startswith(("comment", "publish", "record", "state")) for line in log.splitlines())
    check("judged-decomposition without the analysis record fails before any publish or comment", ok,
          f"exit {done.returncode}, calls {facts(stub)}, log {log[-200:]!r}, {done.stderr.strip()[-300:]}")  # fmt: skip


def test_judged_land_facts(tmp: Path):
    for land, name in (("0", "merged"), ("3", "merged, a fact not recorded"), ("1", "not merged")):
        sub = tmp / f"land-{land}"
        sub.mkdir()
        repo, job, stub = stubbed(sub)
        git(repo, "remote", "add", "origin", str(repo))
        git(repo, "checkout", "-q", "-b", "mintswarm/1-x")
        (repo / "crates").mkdir()
        (repo / "crates" / "x.rs").write_text("x\n")
        git(repo, "add", "crates/x.rs")
        git(repo, "-c", "user.name=selftest", "-c", "user.email=selftest", "commit", "-q", "-m", "change")
        head = git(repo, "rev-parse", "HEAD").strip()
        git(repo, "checkout", "-q", "feat/1-x")
        (stub / "head").write_text(head + "\n")
        write(job / "outputs", "landing.json", landing_record(hits=("require-human-paths",), head=head))
        record_url = "https://example.invalid/issues/1/artifacts/7"
        (job / "outputs" / "landing-record.binding").write_text(f"decision {'0' * 64} 7 {record_url}\n")
        script = repo / ".claude" / "skills" / "msw-judged-land" / "judged-land.sh"
        done, log = stub_run(f'bash "{script}" 1 x', stub, sub, MSW_STUB_LAND=land)
        calls = facts(stub)
        if land == "1":
            ok = done.returncode == 2 and calls == [] and "state 1 done" not in log and job.exists()
        else:
            want = ["decision", "--repo", "example/repo", "--issue", "1", "--kind", "landing_approval"]
            want += ["--stage", "landing", "--stage", "review", "--stage", "address"]
            want += ["--url", "https://example.invalid/keeper-review", "--time", "2026-12-03T13:00:00Z"]
            want += ["--actor-kind", "delegated", "--actor", "keeper[bot]", "--verdict", "approved"]
            ok = calls == [want] and log.endswith("state 1 done\n") and not job.exists()
            ok = ok and "--issue 1" in done.stdout
            if land == "3":
                ok = ok and done.returncode == 1 and refused(done) == "fact-not-recorded"
            else:
                ok = ok and done.returncode == 0
            review_line = next(
                (line for line in log.splitlines() if line.startswith("keeper ") and "APPROVE" in line), ""
            )
            ok = ok and record_url in review_line and f"(landing record: {record_url})." in log
        check(f"judged-land.sh with land.py {name}", ok,
              f"exit {done.returncode}, calls {calls}, log {log[-200:]!r}, {done.stderr.strip()[-400:]}")  # fmt: skip


def test_judged_land_needs_the_landing_record_binding(tmp: Path):
    """Without outputs/landing-record.binding, or with one holding no URL, judged-land refuses
    no-landing-record before any fetch or tracker call."""
    for content, name in ((None, "missing"), ("decision 0123 7\n", "without a URL")):
        sub = tmp / name.replace(" ", "-")
        sub.mkdir()
        repo, job, stub = stubbed(sub)
        write(job / "outputs", "landing.json", landing_record(hits=("require-human-paths",)))
        if content is not None:
            (job / "outputs" / "landing-record.binding").write_text(content)
        script = repo / ".claude" / "skills" / "msw-judged-land" / "judged-land.sh"
        done, log = stub_run(f'bash "{script}" 1 x', stub, sub)
        ok = done.returncode == 1 and refused(done) == "no-landing-record" and log == "" and facts(stub) == []
        check(f"judged-land refuses no-landing-record with the binding {name}, touching nothing", ok,
              f"exit {done.returncode}, refused {refused(done)}, log {log!r}, {done.stderr.strip()[-300:]}")  # fmt: skip


def test_coverage():
    for procedure, skill in PROCEDURES.items():
        check(f"procedure {procedure} has its skill", (SKILLS / skill / "SKILL.md").is_file(), skill)
    for script, target in REPLACED.items():
        check(f"{script} is replaced by {target}", (SKILLS / target).is_file())


def test_settings():
    settings = json.loads((ROOT / ".claude" / "settings.json").read_text())
    allow = settings.get("permissions", {}).get("allow", [])
    check(
        "settings.json holds only permissions.allow and extraKnownMarketplaces",
        sorted(settings) == ["extraKnownMarketplaces", "permissions"] and list(settings["permissions"]) == ["allow"],
    )
    check("settings.json enables no plugin", "enabledPlugins" not in settings)
    rules = {f"Skill({s})" for s in MERGING + NON_MERGING} | {f"Skill({s} *)" for s in MERGING + NON_MERGING}
    check("settings.json allows every skill", rules <= set(allow), str(sorted(rules - set(allow))))
    bash_ok = {f"Bash(bash .claude/skills/{s}/{e} *)" for s in NON_MERGING for e in entry_scripts(s)}
    other = [r for r in allow if r not in rules and r not in bash_ok]
    check("settings.json allows nothing else", not other, str(other))
    merging = [r for r in allow if r.startswith("Bash(") and any(m in r for m in MERGING)]
    check("settings.json has no Bash rule for a merge or approval script", not merging, str(merging))


def patterns() -> list:
    """The personal-data patterns, built from fragments so that this file never matches them."""
    words = ["/Us" + "ers/", "/ho" + "me/", "/priv" + "ate/tmp/", "scratch" + "pad", "mintswarm-" + "data"]
    words += ["gh auth tok" + "en -u", "build/session" + "-tools"]
    found = [re.compile(re.escape(w)) for w in words]
    found.append(re.compile(r"\d{" + "7" + r",}"))
    found.append(re.compile(r"\b(IT|IS|IC|PRR|PR|PVTSSF|PVTSSO|PVTF|MDQ|I|U|O|R)_(kw|kg|lA|lO)[A-Za-z0-9_-]{8,}"))
    owners = ROOT / ".github" / "CODEOWNERS"
    logins = set()
    for line in owners.read_text().splitlines() if owners.exists() else []:
        if line.lstrip().startswith("#"):
            continue
        logins |= {t[1:] for t in line.split()[1:] if t.startswith("@") and "/" not in t}
    found += [re.compile(rf"\b{re.escape(login)}\b", re.I) for login in sorted(logins)]
    return found


def test_scan():
    found = patterns()
    for name in ("MSW_JOB_BACKUP", "XDG_STATE_HOME", "MSW_APP_CONFIG"):
        check(f"scan does not flag {name}", not any(p.search(name) for p in found))
    tracked = subprocess.run(
        ["git", "-C", str(ROOT), "ls-files", "-z", "--", ".claude"], capture_output=True, check=True
    ).stdout.decode()
    check("scan finds tracked files under .claude/", bool(tracked))
    for path in sorted(ROOT / name for name in tracked.split("\0") if name):
        if not path.is_file() or path.resolve() == SELF:
            continue
        text = path.read_text(errors="replace")
        hits = sorted({m.group(0) for p in found for m in p.finditer(text)})
        check(f"scan {path.relative_to(ROOT)}", not hits, str(hits[:5]))


def main() -> int:
    impl = os.environ.get("MSW_IMPL", "")
    if impl == "rust":
        binary = os.environ.get("MSW_RUST_BIN", "")
        if not os.access(binary, os.X_OK):
            sys.stderr.write("selftest.py: MSW_IMPL=rust needs MSW_RUST_BIN, a mintswarm-runner binary\n")
            return 2
        REAL["MSW_STUB_REAL"] = str(Path(binary).resolve())
    elif impl:
        sys.stderr.write("selftest.py: MSW_IMPL must be unset, empty or rust\n")
        return 2
    with tempfile.TemporaryDirectory() as tmp:
        tmp = Path(tmp)
        if REAL:
            for test in (test_real_facts, test_file_children, test_band, test_decomposition):
                sub = tmp / test.__name__
                sub.mkdir()
                test(sub)
            print(f"{'FAIL' if failures else 'ok'}: {len(failures)} failed")
            return 1 if failures else 0
        for test in (test_landing, test_plan, test_approval, test_decomposition, test_band, test_maintainer):
            sub = tmp / test.__name__
            sub.mkdir()
            test(sub)
        test_factory_branch(tmp)
        test_setup_repository(tmp)
        test_rename(tmp)
        test_own_helpers(tmp)
        for test in (
            test_split_read,
            test_save_output,
            test_post_review,
            test_resolve_threads,
            test_address_records_the_binding,
            test_parent_artefacts,
            test_record_approval,
            test_record_approval_shadow,
            test_record_approval_facts,
            test_landing_pre_reads_the_record,
            test_package_request,
            test_pr_ready,
            test_land_facts,
            test_land_review_pages,
            test_file_children,
            test_plan_package_facts,
            test_plan_package_needs_the_analysis_record,
            test_judged_plan_facts,
            test_judged_decomposition_facts,
            test_judged_decomposition_related_stop,
            test_judged_decomposition_needs_the_analysis_record,
            test_judged_land_facts,
            test_judged_land_needs_the_landing_record_binding,
        ):
            sub = tmp / test.__name__
            sub.mkdir()
            test(sub)
    test_structure()
    test_coverage()
    test_settings()
    test_scan()
    print(f"{'FAIL' if failures else 'ok'}: {len(failures)} failed")
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
