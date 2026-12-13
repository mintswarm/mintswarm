{#- mintswarm/review: the summary, over the review (review) and the session data. -#}
{%- set found = review.findings if review.findings is defined and review.findings else [] -%}
Review round {{ session.round }} of {{ session.cap }} of {{ session.job }}: {{ "no findings." if not found else "the findings below." }}
{% if found %}

| Finding | Severity | Location | Claim |
| --- | --- | --- | --- |
{% for f in found %}
| {{ f.id }} | {{ f.severity }} | {{ f.location if f.location is defined and f.location else "none" }} | {{ f.claim if f.claim is defined else "" }} |
{% endfor %}
{% endif %}
