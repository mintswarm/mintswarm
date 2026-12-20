{#- A review round on the pull request, over the data `fmt-review.py review` builds (review;
    review.example.json shows every key) and the artefact's URL (links). Code writes the round's marker
    above the text. Print through `raw` every text of `review` but `notes`, each in a paragraph or list
    item of its own: code has made all but its code spans plain. Print `notes` only with
    `code("markdown")`, and `location`, never `path`. A block needs a blank line after its summary. -#}
{%- set icons = {"pass": "✅", "changes_required": "🔁", "changes": "🔁"} -%}
{%- set marks = {"yes": "✅", "partly": "🟡", "no": "❌"} -%}
{%- set severities = {"blocker": "🛑", "major": "🟠", "minor": "🟡", "nit": "⚪"} -%}
### {{ icons[review.verdict] if review.verdict in icons else "⚠️" }} Review round {{ review.round }}: {{ review.verdict | raw if review.verdict else "?" }}

{% if review.summary %}
{{ review.summary | raw }}

{% endif %}
**Findings**

{% for f in review.findings %}
- {{ severities[f.severity] if f.severity in severities else "•" }} **{{ f.id | raw }} · {{ f.severity | raw }}**{% if f.location %} at {{ f.location | raw }}{% endif %}: {{ f.claim | raw }}
{% else %}
None.
{% endfor %}

{% if review.criteria %}
**Acceptance criteria**

{% for c in review.criteria %}
- {{ marks[c.met] }} {{ c.verdict | raw }}: {{ c.criterion | raw }}
{% endfor %}

{% endif %}
{% if review.findings or review.criteria or review.notes %}
<details><summary>Evidence and notes</summary>

{% for f in review.findings %}
{% if f.evidence or f.suggested_fix or f.route %}
- **{{ f.id | raw }}**
{% endif %}
{% if f.evidence %}
  - Evidence: {{ f.evidence | raw }}
{% endif %}
{% if f.suggested_fix %}
  - Fix: {{ f.suggested_fix | raw }}
{% endif %}
{% if f.route %}
  - Route: {{ f.route | raw }}
{% endif %}
{% endfor %}
{% for c in review.criteria %}
- {{ c.criterion | raw }}
  - Verdict: {{ c.verdict_full | raw }}
  - Evidence: {{ c.evidence | raw }}
{% endfor %}
{% if review.notes %}

**The reviewer's notes**
{{ review.notes | code("markdown") }}
{% endif %}

</details>

{% endif %}
<sub>Review stage, round {{ review.round }} of #{{ review.issue }} · [full review]({{ links.review }})</sub>
