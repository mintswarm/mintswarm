{#- The comment that stops a job for a person's answer, over the data `message.py data needs-input`
    builds (message; needs-input.example.json shows every key): `questions` are the blocking questions,
    `reason` what else stopped the job, or null, `kind` and `url` the artefact's. Code writes the note
    marker above the text and refuses a line that opens as a mintswarm marker. Print only `reason`
    through `raw`: it is the session's own Markdown, which code checks. The question block is in
    packages/parts.md. A block needs a blank line after its summary. -#}
{%- import 'pipelines/templates/packages/parts.md' as parts -%}
{% if message.questions %}
**Please answer {{ "this question" if message.questions | length == 1 else "these " ~ message.questions | length ~ " questions" }}.** The work on this issue waits for the answer.
{% else %}
**This issue needs your decision.** The work on it has stopped.
{% endif %}

{% if message.reason %}
{{ message.reason | raw }}

{% endif %}
{% for q in message.questions %}
{{ parts.question(q, "recommended") }}
{% endfor %}
[Read the {{ message.kind }}]({{ message.url }})
{% if message.assumptions %}

<details><summary>Assumptions: {{ message.assumptions | length }}, which hold unless you say otherwise</summary>

{% for q in message.assumptions %}
{{ parts.question(q, "taken") }}
{% endfor %}
</details>
{% endif %}
