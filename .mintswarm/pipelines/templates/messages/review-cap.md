{#- The comment that stops a job at its review cap, over the data `message.py data review-cap` builds
    (message; review-cap.example.json shows every key): `kind` is `plan`, `design`, `decomposition` or
    `code`, and `round` may be above or below `cap`. Code writes the note marker above the text and
    refuses a line that opens as a mintswarm marker. Print through `raw` only the two reasons, the
    session's own Markdown, which code checks, and the texts of `counts` and `findings`, which code
    has made plain but for their code spans. A block needs a blank line after its summary. -#}
{%- set what = "pull request" if message.kind == "code" else message.kind -%}
**Please choose: may the {{ what }} have one more round of fixes and review, or do you accept it as it is?** {% if message.kind == "code" %}Answer `continue` or `accept`.{% else %}Answer `continue`, `accept`, or `steer` with your words on the lines after it.{% endif %}

{% if message.recommendation %}
Recommended: **{{ message.recommendation.choice }}**. {{ message.recommendation.reason | raw }}

{% endif %}
- Cap: {{ message.cap }} review rounds. Last round: {{ message.round }}, [read the review]({{ message.url }}).
- Findings of the last round: {% for c in message.counts %}{{ c.count }} {{ c.severity | raw }}{{ "" if loop.last else ", " }}{% else %}none{% endfor %}

{% if message.reason %}
- {{ message.reason | raw }}
{% endif %}
{% if message.findings %}

<details><summary>The findings of round {{ message.round }}</summary>

{% for f in message.findings %}
- **{{ f.id | raw }} · {{ f.severity | raw }}**{% if f.location %} at {{ f.location | raw }}{% endif %}: {{ f.claim | raw }}
{% if f.suggested_fix %}
  - Fix: {{ f.suggested_fix | raw }}
{% endif %}
{% endfor %}

</details>
{% endif %}
