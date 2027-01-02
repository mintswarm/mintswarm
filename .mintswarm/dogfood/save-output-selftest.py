#!/usr/bin/env python3
"""Offline self-test of save-output.py and `mintswarm-runner tool save-output`.

    MSW_RUST_BIN=<mintswarm-runner> save-output-selftest.py [unittest options]
    MSW_IMPL=rust MSW_RUST_BIN=<mintswarm-runner> save-output-selftest.py [unittest options]

Builds hand-made Claude Code transcripts (JSONL) and plain-text replies in a
fresh temporary directory and runs the saver on them as a subprocess, from
inside that directory, so exit codes, stdout and stderr are seen as the
dispatching session sees them. A reply is one fenced markdown document that
opens with its frontmatter. Needs no network and writes nothing outside the
temporary directory.

Checks:

- transcripts: a reply whose message spans several records that share a
  message.id; the document in an earlier message than the final hand-back;
  a missing document block; an api-request-blob copy holding a valid reply,
  which is ignored; a broken final reply after a good earlier one, whose
  fault is reported; a final message that is an unfenced document after a
  good earlier draft, which is rejected rather than replaced by the draft;
  a CRLF reply and a document with trailing blank lines, both saved in the
  canonical form; a closed stdout, fd 1 closed and fd 2 closed. Successes
  name the assistant message used (K of M) and save exactly the document,
  frontmatter included; failures exit 1, name the message checked, and
  write no file;
- --text mode, which saves the same document and names no message;
- every save, which writes <name>.result.json with the record built from
  the frontmatter: `status`, `artefact`, `questions`, `reason`, `commit`
  and `pr_title`, the stage round given with --round, and the one output
  as the frontmatter's kind, OUTPUT and the sha256 of exactly the saved
  bytes; every rejection, which leaves no file;
- every refusal by its rule: no document block (rule 1), an unclosed
  document (rule 2), a long backtick run (rule 3), a document without
  frontmatter or with an unclosed one (rule 4), a frontmatter failing its
  schema, not YAML or naming no kind (rule 5), an `msw-result` block and two
  document blocks (rule 6), a wrapper fence (rule 7), an unclosed code
  fence in the document (rule 8), a fence tagged `msw-result` or with a
  kind's name (rule 9), and `needs_input` without a blocking question
  (Questions); every rule text it prints appears verbatim in
  .mintswarm/stages.md; a five-backtick document, nested fences and text
  around the document are saved;
- decompose replies: one without `children`, one whose child carries a body
  field (`problem`) and one with a non-integer external wait, each refused
  by rule 5 with nothing written; a `needs_input` reply with a blocking
  question and `children: []`, saved;
- assess and landing replies: a complete one without `envelope`, one with an
  unknown envelope key and one with a doubt missing `resolution`, each
  refused by rule 5 with nothing written; a failed landing reply without an
  envelope, saved;
- analyse replies, built from the analyse worked example: one without
  `split`, one without `size`, one without `short_title`, one with an
  unknown split key, a proposed split with reason `none`, size `xl`, an
  empty and a four-item reasons list, a one-word short title and a
  `needs_input` reply without `size`, each refused by rule 5 with nothing
  written; a failed analysis without the three keys, saved;
- plan replies, built from the plan worked example: one without
  `footprint`, one without `size`, a `needs_input` reply without
  `footprint`, one with an empty `files`, one with a path under
  `.mintswarm/job/`, one with `production_lines` above `estimated_lines`,
  size `xl`, four reasons and a failed reply whose footprint has a bad
  path, each refused by rule 5 with nothing written; a failed plan without
  either key, saved;
- analysis, design and plan replies, built from their worked examples,
  each holding `glossary: {terms: [], remove: []}`: one without
  `glossary` and one whose entry has an unknown key, each refused by
  rule 5 with nothing written;
- review replies, built from the review worked example: severity
  `critical`, a finding without `id`, two findings with one id, no
  `findings` key and a findings list given only as a fence in the prose,
  each refused by rule 5 with nothing written; handoff replies, built from
  the implement worked example: no `verification`, a row without `evidence`
  and a row with an unknown key, each refused by rule 5; address replies
  without `responses`, with response `maybe` and `disputed` with a blank
  `detail`, each refused by rule 5; address replies with `responses: []`
  and a `fixed` response with and without a commit, saved; an external
  triage reply with `verdict: clean` and `points: []`, saved, and one with
  `verdict: maybe`, refused by rule 5 with nothing written;
- every stage definition in .mintswarm/pipelines/agents/ (README.md and a .md
  without frontmatter excepted) lists
  the `outputs` fragment in its includes and ends with a worked example,
  its last `markdown` fence; the saver accepts every top-level `markdown`
  fence of a stage, implement.md's address example included; no stage definition
  and no rendered agent in .claude/agents/ has a fence around a `markdown`
  opener;
- the plan, design and decompose stages each include the `address-artefact`
  fragment and hold exactly one worked example, not their last, whose last
  `## ` section is `## Address round <n>`; it is saved with its kind
  (`plan`, `design`, `decomposition`), and the fragment says that the round
  adds no question and that `left` is allowed only below `pipeline.clear`;
- a missing or bad --round, refused with the usage and exit 2;
- exit 2 with its exact line, empty stdout and nothing written, when INPUT
  is missing, a directory, under a regular file, not UTF-8 (in both modes)
  or unreadable, and when OUTPUT's parent is a regular file, its record is
  blocked by a non-empty directory, its directory is read-only, or OUTPUT
  names no file (`/`, `.`, `..`); the two permission cases are skipped
  where mode bits do not bind (root);
- save-output.py (Python only): a MSW_RUST_BIN that is not an executable
  file exits 2; it and this self-test import only the standard library;
- errors.py (Python only): its phrases, decode_position (which never reads
  the decoder's message) and crash_line, and no source line of it or of
  save-output.py that embeds an exception's text.

MSW_IMPL picks the implementation under test. Unset or empty, the checks run
save-output.py, which runs the MSW_RUST_BIN binary; `rust`, they run
`$MSW_RUST_BIN tool save-output` directly. MSW_RUST_BIN is required either
way and resolved against the starting directory. Any other MSW_IMPL, or a
missing or non-executable MSW_RUST_BIN, exits 2 before any check runs.

Prints one line per check and exits 0 only if every check passed.
Standard library only.
"""

import ast
import errno
import hashlib
import importlib.util
import json
import os
import re
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

HERE = Path(__file__).resolve().parent
ROOT = HERE.parents[1]
SCRIPT = HERE / "save-output.py"
ERRORS = HERE / "errors.py"
STAGES_MD = ROOT / ".mintswarm" / "stages.md"
STAGE_DIR = ROOT / ".mintswarm" / "pipelines" / "agents"
FRAGMENT_DIR = ROOT / ".mintswarm" / "pipelines" / "fragments"
AGENT_DIR = ROOT / ".claude" / "agents"
BREAKS = re.compile(r"^breaks (rule [1-9]|Questions) of \.mintswarm/stages\.md: ", re.MULTILINE)
OPENER = re.compile(r"(`{4,})markdown[ \t]*")

FRONTMATTER = '---\nstatus: complete\nartefact: review\nquestions: []\nreason: ""\nfindings: []\n---\n'
DOCUMENT = FRONTMATTER + "# Review round 1: An issue\n\nPass, no findings.\n\n## Checks\n\n```text\nls crates\n```\n"
REPLY = "Review done.\n\n````markdown\n" + DOCUMENT + "````\n"
SUMMARY = "The review is complete: no findings, verdict pass."
MSW_RESULT_FENCE = "```yaml\nmsw-result:\n  status: complete\n  artefact: review\n```\n"
# The kinds a stage may return, the artefact kinds that are not data-only, as the refusal of a
# data-only kind lists them.
STAGE_KINDS = (
    "analysis | design | plan | decomposition | assessment | handoff | address | gates | review"
    " | landing | decision | merge_triage | external_triage | memory_assessment"
)


def load(path, name):
    """The module at path, loaded under name without writing bytecode."""
    spec = importlib.util.spec_from_file_location(name, path)
    module = importlib.util.module_from_spec(spec)
    dont_write, sys.dont_write_bytecode = sys.dont_write_bytecode, True
    try:
        spec.loader.exec_module(module)
    finally:
        sys.dont_write_bytecode = dont_write
    return module


def usage_error(message):
    print(f"save-output-selftest: {message}", file=sys.stderr)
    sys.exit(2)


def resolve_binary():
    """The mintswarm-runner binary MSW_RUST_BIN names, resolved; exits 2 without one."""
    impl = os.environ.get("MSW_IMPL", "")
    if impl not in ("", "rust"):
        usage_error(f"MSW_IMPL must be unset, empty or rust, not {impl!r}")
    binary = os.environ.get("MSW_RUST_BIN", "")
    if binary == "":
        usage_error("MSW_RUST_BIN must be the path of the mintswarm-runner binary")
    path = Path(binary).resolve()
    if not path.is_file() or not os.access(path, os.X_OK):
        usage_error(f"MSW_RUST_BIN is not an executable file: {path}")
    return path


RUST = os.environ.get("MSW_IMPL", "") == "rust"
BINARY = resolve_binary()
COMMAND = [str(BINARY), "tool", "save-output"] if RUST else [sys.executable, "-I", str(SCRIPT)]
ENV = dict(os.environ, MSW_RUST_BIN=str(BINARY))


def tool_command():
    """The argv prefix that runs the saver under test."""
    return list(COMMAND)


def with_round(args, stage_round="1"):
    """args with `--round stage_round` after an optional leading --text; unchanged for None."""
    args = list(args)
    if stage_round is None:
        return args
    at = 1 if args[:1] == ["--text"] else 0
    return args[:at] + ["--round", stage_round] + args[at:]


def record_of(document, path, stage_round=1, **header):
    """The record of a saved review document at path."""
    record = {"status": "complete", "artefact": "review", "round": stage_round}
    record["outputs"] = [
        {
            "kind": header.get("artefact", "review"),
            "path": str(path),
            "sha256": hashlib.sha256(document.encode()).hexdigest(),
        }
    ]
    record.update({"questions": [], "reason": "", "commit": None, "pr_title": None})
    record.update(header)
    return record


def record(mid, *content, kind="assistant"):
    message = {"role": "assistant", "content": list(content)}
    if mid is not None:
        message = {"id": mid, "type": "message", **message}
    return {"type": kind, "uuid": f"u-{mid}-{len(content)}", "message": message}


def user(text):
    return {"type": "user", "message": {"role": "user", "content": [{"type": "tool_result", "content": text}]}}


def thinking(text="Considering the inputs."):
    return {"type": "thinking", "thinking": text, "signature": "sig"}


def text(value):
    return {"type": "text", "text": value}


def tool(name, **inputs):
    return {"type": "tool_use", "id": f"toolu_{name}", "name": name, "input": inputs}


def handback(message):
    return tool("SubagentHandback", message=message)


def broken(reply, old, new):
    assert old in reply
    return reply.replace(old, new, 1)


class Harness(unittest.TestCase):
    """Runs the saver in a fresh temporary directory and checks what it saved or rejected."""

    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix="msw-save-output.")
        self.dir = Path(self.tmp.name)
        self.out = self.dir / "outputs" / "review.md"
        self.stages_md = STAGES_MD.read_text(encoding="utf-8")

    def tearDown(self):
        self.tmp.cleanup()

    def run_script(self, *args, stage_round="1", env=None):
        return subprocess.run(
            [*tool_command(), *with_round(args, stage_round)],
            cwd=self.dir,
            capture_output=True,
            text=True,
            encoding="utf-8",
            check=False,
            env=ENV if env is None else env,
        )

    def transcript(self, *records):
        path = self.dir / "agent.jsonl"
        with path.open("w", encoding="utf-8", newline="") as f:
            for rec in records:
                f.write(json.dumps(rec) + "\n")
        return path

    def reply_file(self, reply, name="reply.txt"):
        path = self.dir / name
        with path.open("w", encoding="utf-8", newline="") as f:
            f.write(reply)
        return path

    def saved(self):
        with self.out.open(encoding="utf-8", newline="") as f:
            return f.read()

    def assert_saved(self, proc, document=DOCUMENT, message=None, record=None):
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(self.saved(), document)
        expected = record_of(document, self.out) if record is None else record
        self.assertEqual(
            self.out.with_name("review.result.json").read_text(encoding="utf-8"),
            json.dumps(expected, indent=2, ensure_ascii=False) + "\n",
        )
        self.assertIn(f"saved {len(document)} characters to {self.out}", proc.stdout)
        self.assertNotIn("msw-result", proc.stdout)
        if message is None:
            self.assertNotIn("document from", proc.stdout)
        else:
            self.assertIn(f"document from {message}\n", proc.stdout)

    def assert_rejected(self, proc, rule, *fragments, message=None):
        self.assertEqual(proc.returncode, 1, proc.stdout + proc.stderr)
        self.assertFalse(self.out.exists(), "a file was written for a rejected reply")
        self.assertEqual(list(self.dir.rglob("*.result.json")), [], "a record was written for a rejected reply")
        self.assertEqual(proc.stdout, "")
        found = BREAKS.search(proc.stderr)
        if found is None:
            self.fail(f"no 'breaks <rule>' line in stderr: {proc.stderr}")
        self.assertEqual(found.group(1), rule, proc.stderr)
        quoted = proc.stderr[found.end() :].rstrip("\n")
        self.assertIn(quoted, self.stages_md, "the quoted rule is not verbatim in .mintswarm/stages.md")
        self.assertTrue(quoted.strip())
        for fragment in fragments:
            self.assertIn(fragment, proc.stderr)
        if message is not None:
            self.assertIn(f"save-output: {message}: ", proc.stderr)


class SaveOutput(Harness):
    def test_well_formed_reply(self):
        path = self.transcript(
            record("msg_a", thinking()),
            record("msg_a", text("Reading the inputs.")),
            record("msg_a", tool("Read", file_path="issue.md")),
            user("the issue"),
            record("msg_b", thinking()),
            record("msg_b", handback(REPLY)),
        )
        self.assert_saved(self.run_script(str(path), str(self.out)), message="assistant message 2 of 2 (msg_b)")

    def test_block_in_earlier_message(self):
        path = self.transcript(
            record("msg_1", thinking()),
            record("msg_1", text(REPLY)),
            record("msg_1", tool("Bash", command="git status")),
            user("clean"),
            record("msg_2", handback(SUMMARY)),
        )
        self.assert_saved(self.run_script(str(path), str(self.out)), message="assistant message 1 of 2 (msg_1)")

    def test_missing_block(self):
        plain = "Pass, no findings.\n"
        path = self.transcript(record("msg_1", thinking()), record("msg_1", handback(plain)))
        proc = self.run_script(str(path), str(self.out))
        self.assert_rejected(proc, "rule 1", "no document block", message="assistant message 1 of 1 (msg_1)")

    def test_api_request_blob_ignored(self):
        path = self.transcript(
            record("msg_1", handback(SUMMARY)),
            record(None, text(REPLY), kind="api-request-blob"),
            record("msg_blob", text(REPLY), kind="api-request-blob"),
        )
        proc = self.run_script(str(path), str(self.out))
        self.assert_rejected(proc, "rule 1", "no document block", message="assistant message 1 of 1 (msg_1)")

    def test_broken_final_reply_reported(self):
        path = self.transcript(
            record("msg_1", text(REPLY)),
            user("please fix"),
            record("msg_2", handback(REPLY + "\n" + MSW_RESULT_FENCE)),
        )
        proc = self.run_script(str(path), str(self.out))
        self.assert_rejected(proc, "rule 6", "`msw-result` block", message="assistant message 2 of 2 (msg_2)")

    def test_unfenced_final_document_not_replaced(self):
        draft = REPLY.replace("Pass, no findings.", "DRAFT")
        for final in (DOCUMENT, "# Review round 1: An issue\n\nFINAL revised, changes_required\n"):
            with self.subTest(final=final[:12]):
                path = self.transcript(
                    record("msg_1", text(draft)),
                    user("please revise"),
                    record("msg_2", handback(final)),
                )
                proc = self.run_script(str(path), str(self.out))
                self.assert_rejected(
                    proc,
                    "rule 1",
                    "no document block",
                    "no earlier block is used",
                    message="assistant message 2 of 2 (msg_2)",
                )

    def test_rejected_reply_with_output_naming_no_file(self):
        # the reply is checked before OUTPUT, so the rejection wins
        path = self.reply_file(SUMMARY + "\n")
        self.assert_rejected(self.run_script("--text", str(path), "/"), "rule 1", "no document block")

    def test_closed_stdout_is_ignored(self):
        path = self.reply_file(REPLY)
        read, write = os.pipe()
        os.close(read)
        try:
            proc = subprocess.Popen(
                [*tool_command(), *with_round(["--text", str(path), str(self.out)])],
                cwd=self.dir,
                stdout=write,
                stderr=subprocess.PIPE,
                env=ENV,
            )
        finally:
            os.close(write)
        _, stderr = proc.communicate()
        self.assertEqual((proc.returncode, stderr), (0, b""), "a closed stdout changed the result")
        self.assertEqual(self.saved(), DOCUMENT)
        self.assertTrue(self.out.with_name("review.result.json").is_file())

    def test_record_without_id_is_own_message(self):
        path = self.transcript(record(None, text(REPLY)), record(None, text(SUMMARY)))
        self.assert_saved(self.run_script(str(path), str(self.out)), message="assistant message 1 of 2 (no id)")

    def test_text_mode(self):
        path = self.reply_file(REPLY)
        self.assert_saved(self.run_script("--text", str(path), str(self.out)))

    def test_crlf_reply_saved_canonical(self):
        reply = REPLY.replace("\n", "\r\n")
        path = self.transcript(record("msg_1", handback(reply)))
        self.assert_saved(self.run_script(str(path), str(self.out)), DOCUMENT, "assistant message 1 of 1 (msg_1)")

    def test_trailing_blank_lines_saved_canonical(self):
        path = self.reply_file(broken(REPLY, "```\n````\n", "```\n\n\n````\n"))
        self.assert_saved(self.run_script("--text", str(path), str(self.out)), DOCUMENT)

    def test_round_two_recorded(self):
        path = self.reply_file(REPLY)
        proc = self.run_script("--text", str(path), str(self.out), stage_round="2")
        self.assert_saved(proc, record=record_of(DOCUMENT, self.out, 2))

    def test_the_record_takes_the_header(self):
        frontmatter = (
            "---\nstatus: needs_input\nartefact: review\nquestions:\n"
            "  - {id: q1, kind: recommended, question: Which parser?, why: It decides the component., shape: one,\n"
            "     options: [{id: a, label: domain, consequence: Types and parser together., recommended: 80, selected: true},\n"
            "               {id: b, label: runner, consequence: Only the runner parses., recommended: 20}],\n"
            "     recommendation: {reason: The types live in domain.}}\n"
            'reason: ""\ncommit: "feat(domain): add the parser"\npr_title: "feat(domain): a parser"\nfindings: []\n---\n'
        )
        document = frontmatter + "# Review round 1: An issue\n\nOne question.\n"
        path = self.reply_file("````markdown\n" + document + "````\n")
        question = {
            "id": "q1",
            "kind": "recommended",
            "question": "Which parser?",
            "why": "It decides the component.",
            "shape": "one",
            "options": [
                {
                    "id": "a",
                    "label": "domain",
                    "consequence": "Types and parser together.",
                    "trade_off": None,
                    "recommended": 80,
                    "selected": True,
                },
                {
                    "id": "b",
                    "label": "runner",
                    "consequence": "Only the runner parses.",
                    "trade_off": None,
                    "recommended": 20,
                    "selected": None,
                },
            ],
            "recommendation": {
                "answer": None,
                "reason": "The types live in domain.",
                "confidence": None,
            },
            "references": [],
        }
        proc = self.run_script("--text", str(path), str(self.out))
        self.assertEqual(proc.returncode, 0, proc.stderr)
        record = json.loads(self.out.with_name("review.result.json").read_text(encoding="utf-8"))
        expected = record_of(
            document,
            self.out,
            status="needs_input",
            commit="feat(domain): add the parser",
            pr_title="feat(domain): a parser",
        )
        self.assertEqual(
            {k: v for k, v in record.items() if k != "questions"},
            {k: v for k, v in expected.items() if k != "questions"},
        )
        self.assertEqual(len(record["questions"]), 1)
        for key, value in question.items():
            self.assertEqual(record["questions"][0].get(key), value, key)

    def assert_usage(self, proc):
        self.assertEqual((proc.returncode, proc.stdout), (2, ""), proc.stderr)
        self.assertTrue(proc.stderr.startswith("usage: "), proc.stderr)
        self.assertIn("--round N", proc.stderr)
        self.assertEqual(proc.stderr.count("\n"), 1, proc.stderr)
        self.assertEqual(sorted(p.name for p in self.dir.rglob("*")), ["reply.txt"], "a refused run wrote a file")

    def test_missing_round_refused(self):
        path = self.reply_file(REPLY)
        for args in (["--text", str(path), str(self.out)], [str(path), str(self.out)]):
            with self.subTest(args=args):
                self.assert_usage(self.run_script(*args, stage_round=None))

    def test_bad_round_refused(self):
        path = self.reply_file(REPLY)
        operands = [str(path), str(self.out)]
        values = ["0", "00", "01", "+1", "-1", "x", "", "1.0", " 1", "1 ", "\u0661", "4294967296", "9" * 30]
        cases = [["--text", "--round", value, *operands] for value in values] + [
            ["--round", "1", "--text", *operands],
            ["--text", *operands, "--round", "1"],
            ["--text", "--round", "1", "--round", "1", *operands],
            ["--text", "--round=1", *operands],
            ["--text", "--round", *operands],
        ]
        for args in cases:
            with self.subTest(args=args):
                self.assert_usage(self.run_script(*args, stage_round=None))

    def test_every_refusal_names_its_rule(self):
        body = DOCUMENT[len(FRONTMATTER) :]
        cases = [
            ("rule 1", SUMMARY + "\n", "no document block"),
            ("rule 2", "````markdown\n" + DOCUMENT, "never closed"),
            ("rule 3", broken(REPLY, "```text\nls", "````text\nls"), "a run of 4 backticks"),
            ("rule 4", "````markdown\n" + body + "````\n", "line 2"),
            ("rule 4", "````markdown\n---\nstatus: complete\n" + body + "````\n", "line 2"),
            ("rule 5", broken(REPLY, 'reason: ""\n', 'reason: ""\nextra: 1\n'), "line 4"),
            ("rule 5", broken(REPLY, "questions: []", "questions: [}"), "line 4"),
            ("rule 5", broken(REPLY, "artefact: review", "artefact: summary"), "line 4"),
            ("rule 5", broken(REPLY, "artefact: review", "artefact: result"), STAGE_KINDS),
            ("rule 6", REPLY + "\n" + MSW_RESULT_FENCE, "`msw-result` block"),
            ("rule 6", REPLY + "\nAnd again:\n\n" + REPLY, "2 document blocks"),
            ("rule 7", "```text\n" + REPLY + "```\n", "inside the code fence opened on line 1"),
            ("rule 8", broken(REPLY, "```\n````\n", "```\n\n```json\n{}\n````\n"), "never closed in the document"),
            ("rule 9", broken(REPLY, "```text\nls", "```msw-result\nls"), "msw-result"),
            ("rule 9", broken(REPLY, "```text\nls", "```plan\nls"), "plan"),
            ("Questions", broken(REPLY, "status: complete", "status: needs_input"), "needs_input"),
        ]
        for rule, reply, fragment in cases:
            with self.subTest(rule=rule, fragment=fragment):
                path = self.reply_file(reply)
                self.assert_rejected(self.run_script("--text", str(path), str(self.out)), rule, fragment)

    def test_fences_that_follow_the_rules_are_saved(self):
        quoted = DOCUMENT + "\n````text\n```json\n{}\n```\n````\n"
        cases = [
            ("a five-backtick document", "`````markdown\n" + quoted + "`````\n", quoted),
            ("text around the document", "Here.\n\n```bash\nls\n```\n\n" + REPLY + "\nDone.\n```\n", DOCUMENT),
        ]
        for name, reply, document in cases:
            with self.subTest(case=name):
                self.unsaved()
                self.assert_saved(self.run_script("--text", str(self.reply_file(reply)), str(self.out)), document)

    def unsaved(self):
        for path in (self.out, self.out.with_name("review.result.json")):
            if path.exists():
                path.unlink()

    def run_closed(self, args, fd, **streams):
        """Run the saver with file descriptor fd closed in the child; returns (exit, stdout, stderr)."""
        proc = subprocess.Popen(
            [*tool_command(), *with_round(args)], cwd=self.dir, preexec_fn=lambda: os.close(fd), env=ENV, **streams
        )
        out, err = proc.communicate()
        return proc.returncode, out, err

    def test_closed_standard_streams(self):
        path = self.reply_file(REPLY)
        saved = ["--text", str(path), str(self.out)]
        rejected = ["--text", str(self.reply_file(SUMMARY + "\n", "rejected.txt")), str(self.out)]
        missing = ["--text", "missing", str(self.out)]
        with self.subTest(case="fd 1 closed, saved"):
            self.unsaved()
            self.assertEqual(self.run_closed(saved, 1, stderr=subprocess.PIPE), (0, None, b""))
            self.assertEqual(self.saved(), DOCUMENT)
        with self.subTest(case="fd 2 closed, saved"):
            self.unsaved()
            code, out, _ = self.run_closed(saved, 2, stdout=subprocess.PIPE)
            self.assertEqual(code, 0)
            self.assertIn(f"saved {len(DOCUMENT)} characters to {self.out}".encode(), out)
        for name, args, exit in (("rejected", rejected, 1), ("unreadable", missing, 2)):
            with self.subTest(case=f"fd 2 closed, {name}"):
                self.unsaved()
                self.assertEqual(self.run_closed(args, 2, stdout=subprocess.PIPE), (exit, b"", None))
                self.assertFalse(self.out.exists(), "a file was written for a refused run")


def stage_files():
    """The stage definitions, as `check sync` takes them: *.md directly in .mintswarm/pipelines/agents/ but README.md
    and a file that does not open with a `---` line, such as a pack agent fragment."""
    return sorted(
        p
        for p in STAGE_DIR.glob("*.md")
        if p.name != "README.md" and p.read_bytes().split(b"\n", 1)[0].removesuffix(b"\r") == b"---"
    )


def includes(text):
    """The `includes` list of a stage definition's frontmatter."""
    head = text.split("\n---\n", 1)[0]
    found = re.search(r"^includes: \[(.*)\]$", head, re.MULTILINE)
    return [name.strip() for name in found.group(1).split(",") if name.strip()] if found else []


def worked_examples(lines):
    """Every `markdown` fence of lines outside another one, fences included, as reply text, in order."""
    found, k = [], 0
    while k < len(lines):
        opener = OPENER.fullmatch(lines[k])
        if not opener:
            k += 1
            continue
        close = re.escape(opener.group(1)) + r"[ \t]*"
        end = next((e for e in range(k + 1, len(lines)) if re.fullmatch(close, lines[e])), None)
        if end is None:
            break
        found.append("\n".join(lines[k : end + 1]) + "\n")
        k = end + 1
    return found


def worked_example(lines):
    """The last `markdown` fence of lines, fences included, as reply text; None when there is none."""
    examples = worked_examples(lines)
    return examples[-1] if examples else None


def last_section(example):
    """The last `## ` heading of a worked example, "" when it has none."""
    headings = [line for line in example.split("\n") if line.startswith("## ")]
    return headings[-1] if headings else ""


def wrapped_openers(lines):
    """The line numbers of `markdown` openers inside another fence."""
    found, open_ = [], None
    for k, line in enumerate(lines):
        if open_ is None:
            m = re.fullmatch(r" *(`{3,})([^`]*)", line)
            if m:
                open_ = len(m.group(1))
        elif re.fullmatch(r" *`{%d,}[ \t]*" % open_, line):
            open_ = None
        elif OPENER.fullmatch(line.lstrip(" ")):
            found.append(k + 1)
    return found


class WorkedExamples(Harness):
    def test_there_are_stages(self):
        self.assertGreaterEqual(len(stage_files()), 10)

    def test_each_stage_includes_the_outputs_fragment(self):
        self.assertTrue((FRAGMENT_DIR / "outputs.md").is_file())
        for path in stage_files():
            with self.subTest(stage=path.stem):
                self.assertIn("outputs", includes(path.read_text(encoding="utf-8")))

    def test_each_worked_example_is_saved(self):
        """Every worked example a stage holds is saved, implement.md's address example included."""
        for path in stage_files():
            examples = worked_examples(path.read_text(encoding="utf-8").split("\n"))
            self.assertNotEqual(examples, [], f"{path.name} has no worked example")
            for n, example in enumerate(examples):
                with self.subTest(stage=path.stem, example=n):
                    out = self.dir / f"{path.stem}-{n}" / "document.md"
                    reply = self.reply_file(example, f"{path.stem}-{n}.txt")
                    proc = self.run_script("--text", str(reply), str(out))
                    self.assertEqual(proc.returncode, 0, f"{path.name} example {n}: {proc.stderr}")

    def test_the_address_example_is_saved(self):
        examples = worked_examples((STAGE_DIR / "implement.md").read_text(encoding="utf-8").split("\n"))
        address = [e for e in examples if "\nartefact: address\n" in e]
        self.assertEqual(len(address), 1)
        out = self.dir / "address" / "address.md"
        proc = self.run_script("--text", str(self.reply_file(address[0], "address.txt")), str(out))
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertIn("responses:", out.read_text(encoding="utf-8"))

    def test_the_artefact_address_examples_are_saved(self):
        fragment = (FRAGMENT_DIR / "address-artefact.md").read_text(encoding="utf-8")
        self.assertIn("an address round adds no question", fragment)
        self.assertIn("`left` is allowed only for findings below `pipeline.clear`", fragment)
        for stage, kind in (("plan", "plan"), ("design", "design"), ("decompose", "decomposition")):
            with self.subTest(stage=stage):
                text = (STAGE_DIR / f"{stage}.md").read_text(encoding="utf-8")
                self.assertIn("address-artefact", includes(text))
                examples = worked_examples(text.split("\n"))
                address = [e for e in examples if last_section(e).startswith("## Address round ")]
                self.assertEqual(len(address), 1, f"{stage}.md: address examples")
                self.assertRegex(last_section(address[0]), r"^## Address round [0-9]+$")
                self.assertIsNot(address[0], examples[-1], f"{stage}.md: the address example is the last fence")
                out = self.dir / f"address-{stage}" / f"{kind}.md"
                proc = self.run_script("--text", str(self.reply_file(address[0], f"address-{stage}.txt")), str(out))
                self.assertEqual(proc.returncode, 0, proc.stderr)
                self.assertIn(f"\nartefact: {kind}\n", out.read_text(encoding="utf-8"))

    def test_no_wrapper_fence(self):
        files = stage_files() + sorted(AGENT_DIR.glob("msw-*.md"))
        self.assertGreaterEqual(len(files), 20)
        for path in files:
            with self.subTest(file=path.name):
                self.assertEqual(wrapped_openers(path.read_text(encoding="utf-8").split("\n")), [])


def decompose_example():
    """The worked example of the decompose stage, as reply text."""
    path = STAGE_DIR / "decompose.md"
    return worked_example(path.read_text(encoding="utf-8").split("\n"))


class Decompositions(Harness):
    def test_bad_children_are_refused(self):
        example = decompose_example()
        first = "  - key: contract\n    kind: implementation\n"
        cases = [
            ("no children", re.sub(r"children:\n(?:  .*\n)+", "", example, count=1)),
            ("a body field", broken(example, first, first + '    problem: "A body"\n')),
            ("a non-integer wait", broken(example, "external_waits: [42]", "external_waits: [x]")),
        ]
        for name, reply in cases:
            with self.subTest(case=name):
                self.assertNotEqual(reply, example)
                path = self.reply_file(reply, "decompose.txt")
                self.assert_rejected(self.run_script("--text", str(path), str(self.out)), "rule 5")

    def test_a_needs_input_reply_with_no_children_is_saved(self):
        question = (
            "questions:\n"
            "  - id: q1\n"
            "    kind: must_decide\n"
            '    question: "Which component owns the export?"\n'
            '    why: "The split depends on it."\n'
            "    shape: open\n"
        )
        document = (
            "---\nstatus: needs_input\nartefact: decomposition\n"
            + question
            + 'reason: ""\nchildren: []\n---\n# Decomposition: Export reports\n\n'
            "No sound split until q1 is answered.\n"
        )
        path = self.reply_file("````markdown\n" + document + "````\n", "decompose.txt")
        proc = self.run_script("--text", str(path), str(self.out))
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(self.saved(), document)


def stage_example(stage):
    """The worked example of the stage `stage`, as reply text."""
    path = STAGE_DIR / f"{stage}.md"
    return worked_example(path.read_text(encoding="utf-8").split("\n"))


class Envelopes(Harness):
    def test_bad_envelopes_are_refused(self):
        for stage in ("assess", "landing"):
            example = stage_example(stage)
            cases = [
                ("no envelope", re.sub(r"envelope:\n(?:  .*\n)+", "", example, count=1)),
                ("an unknown envelope key", broken(example, "  band: ", "  extra: 1\n  band: ")),
                ("a doubt without resolution", re.sub(r"\n      resolution: .*", "", example, count=1)),
            ]
            for name, reply in cases:
                with self.subTest(stage=stage, case=name):
                    self.assertNotEqual(reply, example)
                    path = self.reply_file(reply, f"{stage}.txt")
                    self.assert_rejected(self.run_script("--text", str(path), str(self.out)), "rule 5")

    def test_a_failed_landing_reply_without_an_envelope_is_saved(self):
        document = (
            "---\nstatus: failed\nartefact: landing\nquestions: []\n"
            'reason: "diff.patch is missing"\n---\n# Landing: Export reports\n\n'
            "No landing judgement: an input is missing.\n"
        )
        path = self.reply_file("````markdown\n" + document + "````\n", "landing.txt")
        proc = self.run_script("--text", str(path), str(self.out))
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(self.saved(), document)


ANALYSIS_SPLIT = 'split: {proposed: false, reason: none, components: [cli], finding: ""}\n'
ANALYSIS_SIZE = "size:\n  value: M\n  reasons: [Every caller of the command line keeps its form.]\n"
ANALYSIS_SHORT_TITLE = "short_title: Command line\n"


class Analyses(Harness):
    def test_bad_analyses_are_refused(self):
        example = stage_example("analyse")
        reasons = "reasons: [Every caller of the command line keeps its form.]"
        cases = [
            ("no split", broken(example, ANALYSIS_SPLIT, "")),
            ("no size", broken(example, ANALYSIS_SIZE, "")),
            ("no short_title", broken(example, ANALYSIS_SHORT_TITLE, "")),
            ("an unknown split key", broken(example, 'finding: ""}', 'finding: "", extra: 1}')),
            (
                "a proposed split with reason none",
                broken(
                    example,
                    'proposed: false, reason: none, components: [cli], finding: ""',
                    'proposed: true, reason: none, components: [cli], finding: "Two changes."',
                ),
            ),
            ("size xl", broken(example, "  value: M\n", "  value: xl\n")),
            ("no reasons", broken(example, reasons, "reasons: []")),
            ("four reasons", broken(example, reasons, "reasons: [a, b, c, d]")),
            ("a one-word short title", broken(example, ANALYSIS_SHORT_TITLE, "short_title: Command\n")),
            (
                "needs_input without size",
                broken(
                    broken(broken(example, ANALYSIS_SIZE, ""), "status: complete\n", "status: needs_input\n"),
                    "kind: assumption\n",
                    "kind: recommended\n",
                ),
            ),
        ]
        for name, reply in cases:
            with self.subTest(case=name):
                self.assertNotEqual(reply, example)
                path = self.reply_file(reply, "analyse.txt")
                self.assert_rejected(self.run_script("--text", str(path), str(self.out)), "rule 5")

    def test_a_failed_analysis_without_the_keys_is_saved(self):
        document = (
            "---\nstatus: failed\nartefact: analysis\nquestions: []\n"
            'reason: "issue.md is missing"\n---\n# Analysis: Export reports\n\n'
            "No analysis: an input is missing.\n"
        )
        path = self.reply_file("````markdown\n" + document + "````\n", "analyse.txt")
        proc = self.run_script("--text", str(path), str(self.out))
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(self.saved(), document)


PLAN_FOOTPRINT = (
    "footprint:\n  files: [crates/cli/src/main.rs]\n  new_files: []\n  estimated_lines: 40\n  production_lines: 30\n"
    "  new_dependencies: []\n  external_steps: []\n  gate_changes: []\n  overridden_assumptions: []\n"
)
PLAN_SIZE = "size:\n  value: S\n  reasons: [One command line flag and its tests.]\n"
PLAN_QUESTION = (
    "questions:\n  - id: q1\n    kind: recommended\n    question: Is one PR enough?\n    why: A generated case.\n"
    "    shape: yes_no\n    options:\n"
    '      - {id: "yes", label: "Yes", consequence: One PR., recommended: 80, selected: true}\n'
    '      - {id: "no", label: "No", consequence: Two PRs., recommended: 20}\n'
    "    recommendation: {reason: A generated case.}\n"
)


class Plans(Harness):
    def test_bad_plans_are_refused(self):
        example = stage_example("plan")
        files = "files: [crates/cli/src/main.rs]"
        reasons = "reasons: [One command line flag and its tests.]"
        needs_input = broken(
            broken(example, "status: complete\n", "status: needs_input\n"), "questions: []\n", PLAN_QUESTION
        )
        failed = broken(broken(example, "status: complete\n", "status: failed\n"), 'reason: ""', 'reason: "Gone."')
        cases = [
            ("no footprint", broken(example, PLAN_FOOTPRINT, "")),
            ("no size", broken(example, PLAN_SIZE, "")),
            ("needs_input without footprint", broken(needs_input, PLAN_FOOTPRINT, "")),
            ("empty files", broken(example, files, "files: []")),
            ("a path under .mintswarm/job/", broken(example, files, "files: [.mintswarm/job/notes.md]")),
            ("production_lines above estimated_lines", broken(example, "production_lines: 30", "production_lines: 41")),
            ("size xl", broken(example, "  value: S\n", "  value: xl\n")),
            ("four reasons", broken(example, reasons, "reasons: [a, b, c, d]")),
            ("a failed plan whose footprint has a bad path", broken(failed, files, "files: [/abs/main.rs]")),
        ]
        for name, reply in cases:
            with self.subTest(case=name):
                self.assertNotEqual(reply, example)
                path = self.reply_file(reply, "plan.txt")
                self.assert_rejected(self.run_script("--text", str(path), str(self.out)), "rule 5")

    def test_a_failed_plan_without_the_keys_is_saved(self):
        document = (
            "---\nstatus: failed\nartefact: plan\nquestions: []\n"
            'reason: "analysis.md is missing"\n---\n# Plan: Export reports\n\n'
            "No plan: an input is missing.\n"
        )
        path = self.reply_file("````markdown\n" + document + "````\n", "plan.txt")
        proc = self.run_script("--text", str(path), str(self.out))
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(self.saved(), document)


GLOSSARY = "glossary: {terms: [], remove: []}\n"
GLOSSARY_UNKNOWN_KEY = (
    "glossary:\n  terms:\n    - {term: report, definition: An export., kind: project, note: x}\n  remove: []\n"
)


class Glossaries(Harness):
    def test_bad_glossary_changes_are_refused(self):
        for stage in ("analyse", "design", "plan"):
            example = stage_example(stage)
            self.assertIn(GLOSSARY, example)
            cases = [
                ("no glossary", broken(example, GLOSSARY, "")),
                ("an entry with an unknown key", broken(example, GLOSSARY, GLOSSARY_UNKNOWN_KEY)),
            ]
            for name, reply in cases:
                with self.subTest(stage=stage, case=name):
                    path = self.reply_file(reply, f"{stage}.txt")
                    self.assert_rejected(self.run_script("--text", str(path), str(self.out)), "rule 5")


REVIEW_FINDING = (
    "findings:\n  - id: F1\n    severity: major\n    location: path/to/file.rs:42\n"
    '    claim: "…"\n    evidence: "…"\n    suggested_fix: "…"\n'
)
HANDOFF_ROW = 'verification:\n  - {criterion: "<criterion>", evidence: "<test or check>"}\n'
ADDRESS_FRONTMATTER = '---\nstatus: complete\nartefact: address\nquestions: []\nreason: ""\n'
ADDRESS_BODY = "---\n# Address round 1: Export reports\n\n1 fixed, 0 disputed, 0 left.\n"
EXTERNAL_TRIAGE_FRONTMATTER = '---\nstatus: complete\nartefact: external_triage\nquestions: []\nreason: ""\n'
EXTERNAL_TRIAGE_BODY = "---\n# External triage: Export reports\n\nNothing stands in the way.\n"


class ReviewLoop(Harness):
    def test_bad_reviews_are_refused(self):
        example = stage_example("review")
        self.assertIn(REVIEW_FINDING, example)
        fenced = broken(example, REVIEW_FINDING, "") + "\n"
        fenced = broken(
            fenced, "## Findings\n", "## Findings\n\n```yaml\nfindings:\n  - id: F1\n    severity: major\n```\n"
        )
        cases = [
            ("severity critical", broken(example, "severity: major", "severity: critical")),
            ("a finding without id", broken(example, "  - id: F1\n    severity", "  - severity")),
            (
                "two findings with one id",
                broken(example, REVIEW_FINDING, REVIEW_FINDING + REVIEW_FINDING[len("findings:\n") :]),
            ),
            ("no findings key", broken(example, REVIEW_FINDING, "")),
            ("a findings list only in a fence", fenced),
        ]
        for name, reply in cases:
            with self.subTest(case=name):
                self.assertNotEqual(reply, example)
                path = self.reply_file(reply, "review.txt")
                self.assert_rejected(self.run_script("--text", str(path), str(self.out)), "rule 5")

    def test_bad_handoffs_are_refused(self):
        example = stage_example("implement")
        self.assertIn(HANDOFF_ROW, example)
        cases = [
            ("no verification", broken(example, HANDOFF_ROW, "")),
            ("a row without evidence", broken(example, ', evidence: "<test or check>"}', "}")),
            ("a row with an unknown key", broken(example, '"<test or check>"}', '"<test or check>", extra: 1}')),
        ]
        for name, reply in cases:
            with self.subTest(case=name):
                self.assertNotEqual(reply, example)
                path = self.reply_file(reply, "implement.txt")
                self.assert_rejected(self.run_script("--text", str(path), str(self.out)), "rule 5")

    def address(self, responses):
        """An address reply whose frontmatter holds `responses`, a YAML line, or none when it is None."""
        listed = "" if responses is None else f"responses: {responses}\n"
        return "````markdown\n" + ADDRESS_FRONTMATTER + listed + ADDRESS_BODY + "````\n"

    def test_bad_address_documents_are_refused(self):
        cases = [
            ("no responses", None),
            ("response maybe", "[{finding: F1, response: maybe, detail: Done.}]"),
            ("disputed with a blank detail", '[{finding: F1, response: disputed, detail: ""}]'),
        ]
        for name, responses in cases:
            with self.subTest(case=name):
                path = self.reply_file(self.address(responses), "address.txt")
                self.assert_rejected(self.run_script("--text", str(path), str(self.out)), "rule 5")

    def test_address_documents_are_saved(self):
        cases = [
            ("no responses", "[]"),
            ("a fixed response with a commit", "[{finding: F1, response: fixed, commit: abc1234, detail: Fixed.}]"),
            ("a fixed response without a commit", "[{finding: F1, response: fixed, detail: Fixed.}]"),
        ]
        for name, responses in cases:
            with self.subTest(case=name):
                for path in (self.out, self.out.with_name("review.result.json")):
                    if path.exists():
                        path.unlink()
                reply = self.address(responses)
                path = self.reply_file(reply, "address.txt")
                proc = self.run_script("--text", str(path), str(self.out))
                self.assertEqual(proc.returncode, 0, proc.stderr)
                self.assertEqual(self.saved(), reply[len("````markdown\n") : -len("````\n")])

    def external_triage(self, verdict):
        """An external triage reply with `verdict` and no point."""
        data = f"verdict: {verdict}\npoints: []\n"
        return "````markdown\n" + EXTERNAL_TRIAGE_FRONTMATTER + data + EXTERNAL_TRIAGE_BODY + "````\n"

    def test_a_clean_external_triage_is_saved(self):
        reply = self.external_triage("clean")
        path = self.reply_file(reply, "external-triage.txt")
        proc = self.run_script("--text", str(path), str(self.out))
        self.assertEqual(proc.returncode, 0, proc.stderr)
        self.assertEqual(self.saved(), reply[len("````markdown\n") : -len("````\n")])

    def test_an_unknown_external_triage_verdict_is_refused(self):
        path = self.reply_file(self.external_triage("maybe"), "external-triage.txt")
        self.assert_rejected(self.run_script("--text", str(path), str(self.out)), "rule 5")


@unittest.skipIf(RUST, "runs save-output.py itself")
class Wrapper(Harness):
    def test_a_bad_msw_rust_bin_exits_2(self):
        path = self.reply_file(REPLY)
        for value in (str(self.dir / "missing"), str(self.dir)):
            with self.subTest(value=value):
                proc = self.run_script("--text", str(path), str(self.out), env=dict(ENV, MSW_RUST_BIN=value))
                self.assertEqual((proc.returncode, proc.stdout), (2, ""))
                self.assertEqual(proc.stderr, f"save-output: MSW_RUST_BIN is not an executable file: {value}\n")
                self.assertFalse(self.out.exists())


class Failures(Harness):
    """Exit 2: INPUT cannot be read or OUTPUT cannot be written, with a fixed phrase and nothing written."""

    def case(self, name):
        """A fresh directory for one case, holding the well-formed reply as `reply.txt`."""
        where = self.dir / name
        where.mkdir()
        (where / "reply.txt").write_text(REPLY, encoding="utf-8")
        return where

    def contents(self, where):
        return sorted(str(p.relative_to(where)) for p in where.rglob("*"))

    def assert_refused(self, where, args, line):
        before = self.contents(where)
        proc = subprocess.run(
            [*tool_command(), *with_round(args)],
            cwd=where,
            capture_output=True,
            text=True,
            encoding="utf-8",
            check=False,
            env=ENV,
        )
        self.assertEqual((proc.returncode, proc.stdout, proc.stderr), (2, "", f"save-output: {line}\n"))
        self.assertEqual(self.contents(where), before, "a refused run changed the directory")

    def test_read_failures(self):
        latin1 = "# R\xe9sum\xe9\n".encode("latin-1")
        cases = [
            ("missing", None, ["--text", "missing", "out/review.md"], "cannot read missing: no such file"),
            ("missing, OUTPUT /", None, ["--text", "missing", "/"], "cannot read missing: no such file"),
            ("directory", "dir", ["--text", "input", "out/review.md"], "cannot read input: read failed"),
            (
                "under a file",
                "file",
                ["--text", "input/reply", "out/review.md"],
                "cannot read input/reply: read failed",
            ),
            ("latin-1 text", "latin1", ["--text", "input", "out/review.md"], "cannot read input: not UTF-8 text"),
            ("latin-1 transcript", "latin1", ["input", "out/review.md"], "cannot read input: not UTF-8 text"),
            ("mode 000", "000", ["--text", "input", "out/review.md"], "cannot read input: permission denied"),
        ]
        for n, (name, kind, args, line) in enumerate(cases):
            with self.subTest(case=name):
                where = self.case(f"read-{n}")
                source = where / "input"
                if kind == "dir":
                    source.mkdir()
                elif kind == "file":
                    source.write_text(REPLY, encoding="utf-8")
                elif kind == "latin1":
                    source.write_bytes(latin1)
                elif kind == "000":
                    source.write_text(REPLY, encoding="utf-8")
                    source.chmod(0)
                    if os.access(source, os.R_OK):
                        self.skipTest("mode bits do not bind here, so a mode-000 file is readable")
                self.assert_refused(where, args, line)

    def test_write_failures(self):
        cases = [
            ("parent is a file", "blocker", "blocker/review.md", "a parent is not a directory"),
            ("deeper parent under a file", "blocker", "blocker/sub/review.md", "a parent is not a directory"),
            ("record blocked by a directory", "record", "out/review.md", "a directory is in the way"),
            ("read-only directory", "read-only", "out/review.md", "permission denied"),
            ("OUTPUT /", None, "/", "it names no file"),
            ("OUTPUT .", None, ".", "it names no file"),
            ("OUTPUT ..", None, "..", "it names no file"),
        ]
        for n, (name, kind, output, phrase) in enumerate(cases):
            with self.subTest(case=name):
                where = self.case(f"write-{n}")
                out = where / "out"
                if kind == "blocker":
                    (where / "blocker").write_text("", encoding="utf-8")
                elif kind == "record":
                    (out / "review.result.json").mkdir(parents=True)
                    (out / "review.result.json" / "keep").write_text("", encoding="utf-8")
                elif kind == "read-only":
                    out.mkdir()
                    out.chmod(0o555)
                try:
                    if kind == "read-only" and os.access(out, os.W_OK):
                        self.skipTest("mode bits do not bind here, so a read-only directory is writable")
                    self.assert_refused(where, ["--text", "reply.txt", output], f"cannot write {output}: {phrase}")
                finally:
                    if kind == "read-only":
                        out.chmod(0o755)  # so the temporary directory can be removed


@unittest.skipIf(RUST, "reads or imports save-output.py and errors.py, which the Rust tool does not use")
class ErrorModule(unittest.TestCase):
    """errors.py, which the plan floor uses, checked in-process and in its source, and save-output.py's imports."""

    def setUp(self):
        self.errors = load(ERRORS, "msw_dogfood_errors_selftest")

    def test_standard_library_only(self):
        if sys.version_info < (3, 10):
            self.skipTest("sys.stdlib_module_names needs Python 3.10")
        for path in (SCRIPT, ERRORS, Path(__file__).resolve()):
            with self.subTest(file=path.name):
                names = set()
                for node in ast.walk(ast.parse(path.read_text(encoding="utf-8"))):
                    if isinstance(node, ast.Import):
                        names.update(alias.name.split(".")[0] for alias in node.names)
                    elif isinstance(node, ast.ImportFrom):
                        names.add("." if node.level else node.module.split(".")[0])
                outside = sorted(n for n in names if n not in sys.stdlib_module_names)
                self.assertEqual(outside, [], f"{path.name} imports outside the standard library")

    def test_read_phrase(self):
        cases = [
            (UnicodeDecodeError("utf-8", b"\xff", 0, 1, "ours"), "not UTF-8 text"),
            (OSError(errno.ENOENT, "ours"), "no such file"),
            (OSError(errno.EACCES, "ours"), "permission denied"),
            (OSError(errno.EPERM, "ours"), "permission denied"),
            (OSError(errno.EISDIR, "ours"), "read failed"),
            (OSError(errno.ENOTDIR, "ours"), "read failed"),
            (OSError(errno.EIO, "ours"), "read failed"),
        ]
        for exc, phrase in cases:
            with self.subTest(exc=type(exc).__name__, errno=getattr(exc, "errno", None)):
                self.assertEqual(self.errors.read_phrase(exc), phrase)

    def test_write_phrase(self):
        cases = [
            (OSError(errno.EACCES, "ours"), "permission denied"),
            (OSError(errno.EPERM, "ours"), "permission denied"),
            (OSError(errno.ENOTDIR, "ours"), "a parent is not a directory"),
            (OSError(errno.EEXIST, "ours"), "a parent is not a directory"),
            (OSError(errno.EISDIR, "ours"), "a directory is in the way"),
            (OSError(errno.ENOTEMPTY, "ours"), "a directory is in the way"),
            (OSError(errno.ENOENT, "ours"), "no such directory"),
            (OSError(errno.ENOSPC, "ours"), "write failed"),
            (UnicodeEncodeError("utf-8", "\ud800", 0, 1, "ours"), "write failed"),
        ]
        for exc, phrase in cases:
            with self.subTest(exc=type(exc).__name__, errno=getattr(exc, "errno", None)):
                self.assertEqual(self.errors.write_phrase(exc), phrase)

    def test_decode_position(self):
        doc = "[1,\n 2,\n x]"
        for pos, expected in ((0, (1, 1)), (3, (1, 4)), (4, (2, 1)), (9, (3, 2)), (10, (3, 3))):
            with self.subTest(pos=pos):
                self.assertEqual(self.errors.decode_position(json.JSONDecodeError("first", doc, pos)), expected)
                # the message plays no part
                self.assertEqual(self.errors.decode_position(json.JSONDecodeError("other", doc, pos)), expected)

    def test_domain_error_and_crash_line(self):
        self.assertEqual(str(self.errors.DomainError("our words")), "our words")
        self.assertEqual(
            self.errors.crash_line("save-output", RuntimeError("leaked text")),
            "save-output: internal error: unexpected RuntimeError",
        )

    def test_no_exception_text_in_source(self):
        embeds = [r"\{exc\}", r"\{exc!", r"exc\.msg", r"error\.msg", r"str\(exc\)"]
        for path in (SCRIPT, ERRORS):
            source = path.read_text(encoding="utf-8")
            for pattern in embeds:
                with self.subTest(file=path.name, pattern=pattern):
                    self.assertIsNone(re.search(pattern, source), f"{path.name} embeds exception text")


if __name__ == "__main__":
    unittest.main(verbosity=2)
