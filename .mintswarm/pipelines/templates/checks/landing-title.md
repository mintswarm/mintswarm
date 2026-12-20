{#- mintswarm/landing's verdict: one line over the landing decision record (landing) and the session data. -#}
{%- set j = landing.layers.judgement -%}
{%- set bands = {"safe": "Safe", "likely-safe": "Likely safe", "needs-review": "Needs review", "uncertain": "Uncertain", "blocked": "Blocked"} -%}
Landing: {{ bands[j.band] if j.band else "no band" }} · {{ j.confidence if j.confidence is not none else "no confidence" }}, {% if session.state == "success" %}auto-approval band{% elif session.state == "failure" %}judged unsafe{% else %}goes to the maintainer{% endif %}
