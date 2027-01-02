{#- The design approval package, over the data `package.py design` builds (package; design.example.json
    shows every key). `review` is the review file's data, which parts.review prints as the review line
    above the design's link. The shared blocks are in parts.md. The script writes the marker, the digest
    line and the binding list above the text. Print through `raw` only `decision`, `decisions`,
    `summary`, `revision` and `commands`, which code checks, each in a paragraph or list item of its
    own. A block needs a blank line after its summary. -#}
{%- import 'pipelines/templates/packages/parts.md' as parts -%}
## Approval package: design

{% if package.decision %}
**Please approve, change or reject this design.** What it asks of you: {{ package.decision | raw }}
{% else %}
**Please approve, change or reject this design.**
{% endif %}

{% for q in package.questions %}
- **Open question {{ q.id }}:** {{ q.question }} {{ "Recommended: " ~ q.taken if q.taken else "It has no recommendation." }}
{% else %}
The design leaves no question open.
{% endfor %}

**The decisions it takes**

{% for text in package.decisions %}
- {{ text | raw }}
{% endfor %}

{{ parts.review(package.review) }}
[Read the design]({{ package.urls.design }})

{% if package.questions %}
<details><summary>Questions in full</summary>

An `approve` takes each recommendation, unless the comment answers that question otherwise.

{% for q in package.questions %}
{{ parts.question(q, "recommended") }}
{% endfor %}
</details>

{% endif %}
<details><summary>Summary and goals</summary>

{% for text in package.summary %}
- {{ text | raw }}
{% endfor %}

</details>

{% if package.revision %}
<details><summary>What this revision changed</summary>

{% for text in package.revision %}
- {{ text | raw }}
{% endfor %}

</details>

{% endif %}
{{ parts.glossary(package.glossary, "design") }}
{{ parts.related(package.related) }}
<details><summary>Records</summary>

- [Analysis]({{ package.urls.analysis }})
- A person always approves a design: no floor, assessment or decision ran.

</details>

{{ package.commands | raw }}
