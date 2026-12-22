"""Read the landing stage's auto-approval confidence, and apply the landing threshold.

Dogfooding stand-in for the judgement layer of the landing decision. It is a
library, not a script: the landing decision loads it by its file path, as
landing/collect-facts.py loads plan-approval/decision.py, and calls the
functions below. It writes only a temporary copy of the document outside the
repository, and runs only `mintswarm-runner tool frontmatter show` through
decision.py. Standard library only;
it loads ../plan-approval/decision.py, found next to this file through its
own path, with that module's floor.py set, and floor.py next to this file
(for MIN_CONFIDENCE), and sets sys.dont_write_bytecode first, so no
__pycache__ is left behind.

The landing document (.mintswarm/pipelines/agents/landing.md, "## Output") carries the
same envelope as the assess stage's assessment, under `envelope` in its
`landing` frontmatter, read by decision.py's own envelope_problems through
`tool frontmatter show`, with the kind `landing`, the landing hard and
authority triggers and the problems naming the `landing document`:

- `confidence`, an integer from 0 to 100;
- `band`, one of BANDS: `blocked` (0), `uncertain` (1-49), `needs-review`
  (50-79), `likely-safe` (80-94, at least one doubt) or `safe` (95-100, no
  doubt);
- `hard_triggers`, unique HARD_TRIGGERS identifiers; the band is `blocked`
  exactly when it lists one outside AUTHORITY_TRIGGERS (an unusable
  trigger), and an authority trigger may be listed in any band;
- `reason`, the decisive reason;
- `doubts`, at most 10 {`statement`, `consequence`, `resolution`};
- `hard_triggers` and `doubts` read as empty when absent or null.

The contract the landing decision consumes:

- HARD_TRIGGERS: the landing trigger identifiers, stable, as recorded.
- AUTHORITY_TRIGGERS: those of them that route the change to a person,
  unless the judged approval paths waive them on a safe verdict, without
  changing the confidence or the band.
- judgement(data): the judgement layer's fields for the document's bytes,
  with the keys and order of decision.py's judgement layer that come from
  the document: `status` (`usable` or `unusable`), `problems` (fixed
  strings that never quote the document), `confidence`, `band`,
  `hard_triggers`, `doubts` and `reasons` (the envelope's reason as its only
  entry). For an unusable document every field but `status` and `problems`
  is null, or [] for a list. A frontmatter the tool refuses, a missing
  envelope or one that breaks the rules, a line starting with `Risk:` and
  bytes that are not UTF-8 are all unusable.
- judged_decision(floor_verdict, layer, min_confidence): `auto` only when
  the landing floor's verdict is `clean`, the layer is usable with no hard
  trigger of either kind and its confidence is at least min_confidence
  (pipeline.landing.min_confidence, validated by landing/floor.py's
  validate_landing); otherwise `human`. It does not rely on that
  validation: a min_confidence that is not an integer from floor.py's
  MIN_CONFIDENCE to 100 (None, a boolean, 89, 101) also gives `human`.

The landing decision, its record and its shadow comment are not here.
"""

import importlib.util
import sys
from pathlib import Path
from types import ModuleType

DECISION = Path(__file__).resolve().parent.parent / "plan-approval" / "decision.py"
LANDING_FLOOR = Path(__file__).resolve().parent / "floor.py"
NOUN = "landing document"
HARD_TRIGGERS = (
    "criterion-not-met",
    "outside-footprint",
    "footprint-unusable",
    "weakens-safeguard",
    "credentials",
    "not-revertible",
    "process-not-passed",
    "inconsistent-inputs",
)
AUTHORITY_TRIGGERS = ("weakens-safeguard", "credentials", "not-revertible")
LAYER_KEYS = ["status", "problems", "confidence", "band", "hard_triggers", "doubts", "reasons"]


def load_decision() -> ModuleType:
    """plan-approval/decision.py, loaded by path, with its floor set."""
    sys.dont_write_bytecode = True  # leave no __pycache__ next to decision.py
    spec = importlib.util.spec_from_file_location("msw_approval_decision_for_landing", DECISION)
    if spec is None or spec.loader is None:
        raise ImportError(f"cannot load {DECISION}")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    module.floor = module.load_floor()
    return module


def load_landing_floor() -> ModuleType:
    """landing/floor.py, loaded by path, for its MIN_CONFIDENCE."""
    sys.dont_write_bytecode = True  # leave no __pycache__ next to floor.py
    spec = importlib.util.spec_from_file_location("msw_landing_floor_for_judgement", LANDING_FLOOR)
    if spec is None or spec.loader is None:
        raise ImportError(f"cannot load {LANDING_FLOOR}")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


decision = load_decision()
MIN_CONFIDENCE = load_landing_floor().MIN_CONFIDENCE
BANDS = decision.BANDS


def envelope_problems(text: str) -> tuple:
    """(problems, envelope) for a landing document's text; envelope is None when unusable."""
    return decision.envelope_problems(
        text, triggers=HARD_TRIGGERS, noun=NOUN, authority=AUTHORITY_TRIGGERS, kind="landing"
    )


def judgement(data: bytes) -> dict:
    """The judgement layer's fields for a landing document's bytes."""
    layer = {
        "status": "unusable",
        "problems": [],
        "confidence": None,
        "band": None,
        "hard_triggers": [],
        "doubts": [],
        "reasons": [],
    }
    try:
        text = data.decode("utf-8")
    except UnicodeDecodeError:
        layer["problems"] = [f"the {NOUN} is not UTF-8"]
        return layer
    problems, envelope = envelope_problems(text)
    if problems:
        layer["problems"] = problems
        return layer
    layer.update(
        status="usable",
        confidence=envelope["confidence"],
        band=envelope["band"],
        hard_triggers=envelope["hard_triggers"],
        doubts=envelope["doubts"],
        reasons=[envelope["reason"]],
    )
    return layer


def judged_decision(floor_verdict, layer: dict, min_confidence: int) -> str:
    """`auto` for a clean floor and a usable judgement with no hard trigger of either kind at or above
    min_confidence; else `human`.

    A min_confidence that is not an integer from MIN_CONFIDENCE to 100 gives `human`.
    """
    if type(min_confidence) is not int or not MIN_CONFIDENCE <= min_confidence <= 100:
        return "human"
    if floor_verdict != "clean" or layer.get("status") != "usable" or layer.get("hard_triggers"):
        return "human"
    confidence = layer.get("confidence")
    if type(confidence) is not int or confidence < min_confidence:
        return "human"
    return "auto"
