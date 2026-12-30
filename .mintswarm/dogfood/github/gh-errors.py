"""The domain errors of the github tools, and the command runner that raises them.

msw-state.py and assign-approvers.py load this module by path from their own
directory with importlib.util, under the module name `msw_github_errors`; it
is not on any import path. It loads ../errors.py the same way, as
`msw_dogfood_errors`, without writing bytecode, and re-exports its DomainError,
read_phrase, write_phrase, decode_position, NOT_UTF8 and crash_line.

Every class's message is mintswarm's own text: gh's stderr, the JSON decoder's
message and the operating system's text are never part of it.

- CommandFailed: a command exited non-zero, named by its program's base name
  and its first argument (`bot-gh.sh api failed: exit 1`). It keeps the exit
  status and http_status, the number of the last `HTTP NNN` in the command's
  stderr or None, read only so that a caller can tell a 404 or 422 apart; the
  stderr itself is not kept.
- BadJson: a reply that is not valid JSON, with the line and column where
  decoding stopped.
- OsFailure: a program that cannot be run, or a file that cannot be read or
  written, with a fixed phrase chosen by errno.
- run(argv, data=None): runs a command and gives its stdout, raising the above.
- reply(text, what): the JSON in TEXT, or BadJson naming WHAT.

It prints nothing itself. Standard library only.
"""

import importlib.util
import json
import os
import re
import subprocess
import sys
from pathlib import Path


def load_errors():
    """../errors.py, loaded by path without writing bytecode; ImportError when it cannot be."""
    written = sys.dont_write_bytecode
    sys.dont_write_bytecode = True  # leave no __pycache__ next to errors.py
    try:
        path = Path(__file__).resolve().parent.parent / "errors.py"
        spec = importlib.util.spec_from_file_location("msw_dogfood_errors", path)
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
    except Exception as exc:
        raise ImportError("cannot load errors.py") from exc
    finally:
        sys.dont_write_bytecode = written
    return module


E = load_errors()
DomainError = E.DomainError
read_phrase = E.read_phrase
write_phrase = E.write_phrase
decode_position = E.decode_position
NOT_UTF8 = E.NOT_UTF8
crash_line = E.crash_line

HTTP_STATUS = re.compile(rb"\bHTTP ([0-9]{3})\b")


class CommandFailed(DomainError):
    """A command that exited non-zero: its name and exit status, never its output."""

    def __init__(self, name: str, status: int, stderr: bytes = b""):
        super().__init__(f"{name} failed: exit {status}")
        self.status = status
        if isinstance(stderr, str):
            stderr = stderr.encode("utf-8", "replace")
        found = HTTP_STATUS.findall(stderr or b"")
        self.http_status = int(found[-1]) if found else None


class BadJson(DomainError):
    """A reply that is not valid JSON, with where decoding stopped."""

    def __init__(self, what: str, exc: json.JSONDecodeError):
        line, column = decode_position(exc)
        super().__init__(f"{what} is not valid JSON (line {line}, column {column})")


class OsFailure(DomainError):
    """A program that cannot be run, or a file that cannot be read or written, in a fixed phrase."""

    @classmethod
    def cannot_run(cls, program: str, exc: BaseException) -> "OsFailure":
        return cls(f"cannot run {program}: {read_phrase(exc)}")

    @classmethod
    def cannot_read(cls, what: str, exc: BaseException) -> "OsFailure":
        return cls(f"cannot read {what}: {read_phrase(exc)}")

    @classmethod
    def cannot_write(cls, what: str, exc: BaseException) -> "OsFailure":
        return cls(f"cannot write {what}: {write_phrase(exc)}")


def command_name(argv: list) -> str:
    """The program's base name and its first argument, as the messages name a command."""
    return " ".join([os.path.basename(str(argv[0]))] + [str(a) for a in argv[1:2]])


def run(argv: list, data: str = None) -> str:
    """The stdout of ARGV run with DATA on stdin, as text; CommandFailed, OsFailure or DomainError otherwise."""
    program = os.path.basename(str(argv[0]))
    try:
        proc = subprocess.run(
            [str(a) for a in argv],
            input=data.encode("utf-8") if data is not None else None,
            capture_output=True,
        )
    except OSError as exc:
        raise OsFailure.cannot_run(program, exc) from exc
    if proc.returncode != 0:
        raise CommandFailed(command_name(argv), proc.returncode, proc.stderr)
    try:
        return proc.stdout.decode("utf-8")
    except UnicodeDecodeError:
        raise DomainError(f"{command_name(argv)} printed text that is not UTF-8") from None


def reply(text: str, what: str):
    """The JSON value in TEXT (null when empty); BadJson naming WHAT when it is not valid JSON."""
    try:
        return json.loads(text or "null")
    except json.JSONDecodeError as exc:
        raise BadJson(what, exc) from None
