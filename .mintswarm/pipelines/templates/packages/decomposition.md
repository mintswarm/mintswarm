{#- The decomposition approval package, over the data `package.py decomposition` builds (package;
    decomposition.example.json shows every key). `judged` is true when the session approves the split
    under the standing judged-80 policy, false when the maintainer is asked. `review` is the review
    file's data, which parts.review prints as the review line above the decomposition's link. The shared
    blocks are in parts.md. The script writes the marker, the digest line and the binding list above the
    text. Print through `raw` only `remark` and `commands`, which code checks, each in a paragraph of
    its own. A block needs a blank line after its summary. -#}
{%- import 'pipelines/templates/packages/parts.md' as parts -%}
{%- set count = package.children | length -%}
{%- set split = "this split into " ~ count ~ (" child" if count == 1 else " children") -%}
## Approval package: decomposition

{% if package.judged %}
**Approve {{ split }}.** The session takes this decision under the maintainer's standing judged-80 policy; nobody is asked to answer.
{% else %}
**Please approve, change or reject {{ split }}.**
{% endif %}

{% if package.questions %}
{% for q in package.questions %}
- **Open question {{ q.id }}:** {{ q.question }} {{ "Recommended: " ~ q.taken if q.taken else "It has no recommendation." }}
{% endfor %}

{% endif %}
{{ parts.confidence(package.assessment) }}
{% for doubt in package.assessment.doubts %}
- **Doubt {{ loop.index }}:** {{ doubt.statement }}
{% endfor %}

**The children**

{% for child in package.children %}
- **{{ child.key }}** ({{ child.kind }}{{ "; " ~ (child.components | join(", ")) if child.components else "" }}{{ "; already " ~ child.existing if child.existing else "" }}{{ "; after " ~ (child.after | join(", ")) if child.after else "" }}{{ "; waits for " ~ (child.waits_for | join(", ")) if child.waits_for else "" }}): {{ child.title }}
{% endfor %}

{{ parts.review(package.review) }}
[Read the decomposition]({{ package.urls.decomposition }})

{{ parts.doubts(package.assessment.doubts) }}
{% if package.questions or package.assumptions %}
<details><summary>{{ "Questions and assumptions" if package.questions else "Assumptions" }} in full</summary>

{% for q in package.questions %}
{{ parts.question(q, "recommended") }}
{% endfor %}
{% for q in package.assumptions %}
{{ parts.question(q, "taken") }}
{% endfor %}
</details>

{% endif %}
{{ parts.related(package.related) }}
{% if package.remark %}
<details><summary>Remark from the session</summary>

{{ package.remark | raw }}

</details>

{% endif %}
<details><summary>Records</summary>

- [Assessment]({{ package.urls.assessment }})
{% if package.floor is none %}
- The decomposition floor gave no result.
{% elif package.floor.verdict == "clean" %}
- floor: clean
{% else %}
- floor: {{ package.floor.verdict }}
{% for hit in package.floor.hits %}
  - **{{ hit.rule }}**{{ ": " ~ (hit.reasons | join("; ")) if hit.reasons else "" }}
{% endfor %}
{% endif %}

</details>

{{ package.commands | raw }}
