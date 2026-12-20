{#- The PR approval package, over the data `package.py pr` builds (package; pr.example.json shows every
    key). Print through `raw` only `decision`, `external_steps` and `change`, the session's own
    Markdown, which code checks, each in a paragraph or list item of its own. A block needs a blank
    line after its summary. -#}
{%- set judged = package.landing.assessment if package.landing else none -%}
## Approval package: pull request

{% if package.decision %}
**Please approve this PR or request changes.** What it asks of you: {{ package.decision | raw }}
{% else %}
**Please approve this PR or request changes.**
{% endif %}

{% if package.external_steps %}
**Steps outside the repository**

{% for step in package.external_steps %}
- {{ step | raw }}
{% endfor %}

{% endif %}
{% if judged is none %}
**Confidence:** no landing assessment ran.
{% elif judged.status == "usable" %}
**Confidence: {{ judged.band }}, {{ judged.confidence }} of 100.** {{ judged.reason if judged.reason else "The assessment gives no reason." }}
{% if judged.hard_triggers %}

**Hard triggers:** {{ judged.hard_triggers | join(", ") }}
{% endif %}

{% for doubt in judged.doubts %}
- **Doubt {{ loop.index }}:** {{ doubt.statement }}
{% endfor %}
{% elif judged.status == "not-run" %}
**Confidence:** no landing assessment ran.
{% else %}
**Confidence:** none, as the landing assessment is not usable.
{% endif %}

**What the change does**

{% for text in package.change %}
- {{ text | raw }}
{% endfor %}

[Read the review]({{ package.review }})

{% if judged is not none %}
<details><summary>Doubts in full: consequence and resolution</summary>

{% for doubt in judged.doubts %}
- **Doubt {{ loop.index }}:** {{ doubt.statement }}
  - If it holds: {{ doubt.consequence }}
  - What would settle it: {{ doubt.resolution }}
{% else %}
There is no doubt to list.
{% endfor %}

</details>

<details><summary>Landing floor hits: {{ "not usable" if not package.landing.floor_usable else (package.landing.floor_hits | length if package.landing.floor_hits else "none") }}</summary>

{% if not package.landing.floor_usable %}
The landing floor is not usable.
{% else %}
{% for hit in package.landing.floor_hits %}
- **{{ hit.rule }}**
{% for reason in hit.reasons %}
  - {{ reason }}
{% endfor %}
{% else %}
The landing floor is clean.
{% endfor %}
{% endif %}

</details>

{% endif %}
<details><summary>Approval modes</summary>

- Plan mode: {{ package.plan_mode }}
- Landing mode: {{ package.landing_mode }}

</details>
{% if package.links %}

<details><summary>Other links</summary>

{% for link in package.links %}
- [{{ link.label }}]({{ link.url }})
{% endfor %}

</details>
{% endif %}
