{#- The blocks the plan, design and decomposition packages share, as macros; it is no message of its
    own. A package imports it with {%- import 'pipelines/templates/packages/parts.md' as parts -%}
    and calls each macro on a line of its own with no blank line below it: a macro ends with its line
    end, so the call's own line end gives the blank line. A block needs one after its summary. -#}

{#- The confidence, its reason and the hard triggers of an assessment. -#}
{% macro confidence(judged) %}
{% if judged.status == "usable" %}
**Confidence: {{ judged.band }}, {{ judged.confidence }} of 100.** {{ judged.reason if judged.reason else "The assessment gives no reason." }}
{% if judged.hard_triggers %}

**Hard triggers:** {{ judged.hard_triggers | join(", ") }}
{% endif %}
{% elif judged.status == "not-run" %}
**Confidence:** no assessment ran.
{% else %}
**Confidence:** none, as the assessment is not usable.
{% endif %}
{% endmacro %}

{#- One question in full; `word` says what its recommendation is, such as `recommended` or `taken`. -#}
{% macro question(q, word) %}
**{{ q.id }}: {{ q.question }}**

- Why it matters: {{ q.why }}
{% for option in q.options %}
- **{{ option.label }}**{{ " (" ~ word ~ ")" if option.taken else "" }}: {{ option.consequence }}{{ " Trade-off: " ~ option.trade_off if option.trade_off else "" }}
{% endfor %}
{% if q.taken and not q.options %}
- Answer {{ word }}: {{ q.taken }}
{% endif %}
{% if q.reason %}
- Reason: {{ q.reason }}
{% endif %}
{% if q.references %}
- See: {{ q.references | join("; ") }}
{% endif %}
{% endmacro %}

{#- The review line: the rounds of the artefact review, its last verdict, the finding counts by
    severity with the fixed, disputed and left counts, and the accepted findings by the round whose
    review artefact holds them. -#}
{% macro review(r) %}
{% set f = r.findings %}
{% set a = r.answers %}
**Review:** {{ r.rounds }} round{{ "" if r.rounds == 1 else "s" }}, last verdict `{{ r.verdict }}`{{ ", accepted at the cap" if r.verdict == "changes_required" else "" }}. Findings: {{ f.blocker }} blocker, {{ f.major }} major, {{ f.minor }} minor, {{ f.nit }} nit; {{ a.fixed }} fixed, {{ a.disputed }} disputed, {{ a.left }} left. {% for group in r.accepted %}{{ "Accepted: " if loop.first else "" }}{% for finding in group.findings %}{{ finding.id }} ({{ finding.severity }}){{ "" if loop.last else ", " }}{% endfor %} in [round {{ group.round }}]({{ group.url }}){{ "." if loop.last else "; " }}{% else %}No finding was accepted.{% endfor %}{{ "" }}
{% endmacro %}

{#- The folded block of an assessment's doubts. -#}
{% macro doubts(doubts) %}
<details><summary>Doubts in full: consequence and resolution</summary>

{% for doubt in doubts %}
- **Doubt {{ loop.index }}:** {{ doubt.statement }}
  - If it holds: {{ doubt.consequence }}
  - What would settle it: {{ doubt.resolution }}
{% else %}
There is no doubt to list.
{% endfor %}

</details>
{% endmacro %}

{#- The folded block of the glossary changes of a document of `kind`, `plan` or `design`. -#}
{% macro glossary(changes, kind) %}
<details><summary>Glossary changes</summary>

{% if changes.status == "none" %}
The {{ kind }} changes no glossary term.
{% elif changes.status == "unusable-plan" %}
The {{ kind }}'s glossary changes do not read, so none is listed here.
{% elif changes.status == "unusable-glossary" %}
The glossary at the base commit is not usable, so the {{ kind }}'s changes are not listed here.
{% else %}
An approval commits these changes to the glossary at the base commit:

{% for entry in changes.adds %}
- **Adds** {{ entry.term }} ({{ entry.kind }}): {{ entry.definition }}
{% endfor %}
{% for entry in changes.changes %}
- **Changes** {{ entry.term }} ({{ entry.kind }}): {{ entry.definition }}
  - Was: {{ entry.old_definition }}
{% if entry.old_kind %}
  - Kind was: {{ entry.old_kind }}
{% endif %}
{% for part in entry.gains %}
  - Gains {{ part.list }}: {{ part["items"] | join(", ") }}
{% endfor %}
{% for part in entry.loses %}
  - Loses {{ part.list }}: {{ part["items"] | join(", ") }}
{% endfor %}
{% endfor %}
{% for entry in changes.removes %}
- **Removes** {{ entry.term }}: {{ entry.definition if entry.definition else "not in the glossary at the base commit" }}
{% endfor %}
{% endif %}

</details>
{% endmacro %}

{#- The folded block of the related items. -#}
{% macro related(rows) %}
<details><summary>Related items</summary>

{% for row in rows %}
- {{ row.item }} ({{ row.relation }}): {{ row.evidence }}
{% else %}
None.
{% endfor %}

</details>
{% endmacro %}
