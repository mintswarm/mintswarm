{#- The comment that answers a human review after an address round, over the data `fmt-review.py answer`
    builds (answer; answer.example.json shows every key) and the artefact's URL (links). Print `summary`,
    `finding`, `response` and `detail` through `raw`, each row in a list item of its own: code has made
    all but their code spans plain. `commit` is a commit id or null, and GitHub links it. -#}
### Answer to [this review]({{ answer.review }})

{% if answer.summary %}
{{ answer.summary | raw }}

{% endif %}
{% for r in answer.responses %}
- **{{ r.finding | raw }}**: {{ r.response | raw }}{% if r.commit %} in {{ r.commit }}{% endif %}{% if r.detail %}. {{ r.detail | raw }}{% endif %}

{% else %}
The round answers no finding.
{% endfor %}

[Full address round]({{ links.address }})
