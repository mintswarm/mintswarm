{#- The comment that lists the steps a person must do after a merge, over the data `message.py data
    external-steps` builds (message; external-steps.example.json shows every key). Code refuses a line
    that opens as a mintswarm marker. Print only `text` and `details` through `raw`: they are the
    session's own Markdown, which code checks; `details` may have several lines, so it stands on lines
    of its own. A block needs a blank line after its summary. -#}
**Please do {{ "this step" if message.steps | length == 1 else "these " ~ message.steps | length ~ " steps" }}, then say so here.** The change is merged, and this issue stays open until they are done.

{% for step in message.steps %}
{{ loop.index }}. {{ step.text | raw }}
{% endfor %}

[The merged pull request]({{ message.pr }}) · [The plan]({{ message.plan }})
{% for step in message.steps %}
{% if step.details %}

<details><summary>Step {{ loop.index }} in detail</summary>

{{ step.details | raw }}

</details>
{% endif %}
{% endfor %}
