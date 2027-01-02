{#- The plan approval package, over the data `package.py plan` builds (package; plan.example.json shows
    every key). Under the approval mode `human`, `assessment`, `floor_hits` and `mode_line` are null,
    and so are the links to the records that did not run. `review` is the review file's data, which
    parts.review prints as the review line above the plan's link. The shared blocks are in parts.md. The
    script writes the marker, the digest line and the binding list above the text. Keep `mode_line` on a
    line of its own, with a blank line on both sides: the plane reads it. Print through `raw` only
    `decision`, `tldr`, `remark`, `mode_line` and `commands`, which code checks, each in a paragraph or
    list item of its own. A block needs a blank line after its summary. -#}
{%- import 'pipelines/templates/packages/parts.md' as parts -%}
{%- set judged = package.assessment -%}
## Approval package: plan

{% if package.decision %}
**Please approve, change or reject this plan.** What it asks of you: {{ package.decision | raw }}
{% else %}
**Please approve, change or reject this plan.**
{% endif %}

{% for q in package.questions %}
- **Open question {{ q.id }}:** {{ q.question }} {{ "Recommended: " ~ q.taken if q.taken else "It has no recommendation." }}
{% endfor %}
{% for q in package.assumptions %}
- **Assumption {{ q.id }}:** {{ q.question }} Taken: {{ q.taken }}
{% endfor %}

{% if judged %}
{{ parts.confidence(judged) }}
{% for doubt in judged.doubts %}
- **Doubt {{ loop.index }}:** {{ doubt.statement }}
{% endfor %}

{% endif %}
{% if package.tldr is none %}
The plan has no usable TL;DR.
{% else %}
**The plan in short**

{% for bullet in package.tldr %}
- {{ bullet | raw }}
{% endfor %}
{% endif %}

{{ parts.review(package.review) }}
[Read the plan]({{ package.urls.plan }})

{% if package.questions or package.assumptions %}
<details><summary>Questions and assumptions in full</summary>

{% for q in package.questions %}
{{ parts.question(q, "recommended") }}
{% endfor %}
{% for q in package.assumptions %}
{{ parts.question(q, "taken") }}
{% endfor %}
</details>

{% endif %}
{% if judged %}
{{ parts.doubts(judged.doubts) }}
{% endif %}
<details><summary>Footprint: {{ package.footprint.files | length }} files, {{ package.footprint.new_files }} of them new</summary>

{% set paths %}
{% for file in package.footprint.files %}
{{ file.path }}{{ " (new)" if file.new else "" }}
{% endfor %}
{% endset %}
{{ paths | code }}

- Lines changed: about {{ package.footprint.estimated_lines }}, of which {{ package.footprint.production_lines }} are production lines
{% for step in package.footprint.external_steps %}
- External step: {{ step }}
{% else %}
- External steps: none
{% endfor %}
{% for change in package.footprint.gate_changes %}
- Gate change: {{ change }}
{% else %}
- Gate changes: none
{% endfor %}
{% for item in package.footprint.overridden_assumptions %}
- Overridden assumption: {{ item.assumption }} Reason: {{ item.reason }}
{% else %}
- Overridden assumptions: none
{% endfor %}

</details>

<details><summary>Size: {{ package.size.value if package.size.value else "not read" }}</summary>

{% if not package.size.value %}
The size could not be read from the plan.
{% elif package.size.raised_from %}
The planned lines raise the size from {{ package.size.raised_from }} to {{ package.size.value }}.
{% else %}
The plan's own size is {{ package.size.value }}.
{% endif %}

{% for reason in package.size.reasons %}
- {{ reason }}
{% endfor %}

</details>

{{ parts.glossary(package.glossary, "plan") }}
{% if package.floor_hits is not none %}
<details><summary>Floor hits: {{ package.floor_hits | length if package.floor_hits else "none" }}</summary>

{% for hit in package.floor_hits %}
- **{{ hit.rule }}**
{% for reason in hit.reasons %}
  - {{ reason }}
{% endfor %}
{% else %}
The floor is clean.
{% endfor %}

</details>

{% endif %}
<details><summary>Dependency screen</summary>

{% macro known(value) %}{{ "unknown" if value is none else value }}{% endmacro %}
{% for p in package.packages %}
- **{{ p.name }}** in {{ p.manifest }}
{% if p.status == "no-record" %}
  - Not screened: there is no screen record.
{% elif p.status == "unusable-record" %}
  - Not screened: the screen record is not usable.
{% elif p.status == "not-listed" %}
  - Not screened: the screen record does not list it.
{% else %}
  - Version {{ known(p.version) }}, {{ p.status }}{{ ": " ~ p.reason if p.status == "unscreened" and p.reason else "" }}
  - Disqualifiers: {{ p.disqualifiers | join(", ") if p.disqualifiers else "none" }}{{ "; advisories " ~ (p.advisories | join(", ")) if p.advisories else "" }}{{ "; the name imitates " ~ p.typosquat_of if p.typosquat_of else "" }}
  - Dependencies: {{ known(p.direct) }} direct, {{ known(p.transitive) }} transitive
  - Publisher: {{ known(p.publisher) }}; changed: {{ known(p.publisher_changed) }}
  - Age in days: {{ known(p.age_days) }}; releases: {{ known(p.releases) }}
{% endif %}
{% else %}
The plan declares no new package.
{% endfor %}

</details>

{{ parts.related(package.related) }}
{% if package.remark %}
<details><summary>Remark from the session</summary>

{{ package.remark | raw }}

</details>

{% endif %}
<details><summary>{{ "Mode and records" if package.mode_line else "Records" }}</summary>

{% if package.mode_line %}
{{ package.mode_line | raw }}

- [Plan assessment]({{ package.urls.assessment }})
{% endif %}
- [TL;DR comment]({{ package.urls.tldr }})

</details>

{{ package.commands | raw }}
