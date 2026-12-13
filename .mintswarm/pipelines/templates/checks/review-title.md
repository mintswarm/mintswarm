{#- mintswarm/review: one line naming the round and the cap, over the session data and, once the round is done, the review (review). -#}
{%- if session.state == "in_progress" -%}
Round {{ session.round }} of {{ session.cap }}: under review
{%- else -%}
{%- set found = review.findings if review.findings is defined and review.findings else [] -%}
{%- set blockers = found | selectattr("severity", "equalto", "blocker") | list | length -%}
{%- set majors = found | selectattr("severity", "equalto", "major") | list | length -%}
Round {{ session.round }} of {{ session.cap }}: {% if not found %}no findings{% else %}{{ found | length }} finding{{ "" if found | length == 1 else "s" }}{% if blockers or majors %} ({% if blockers %}{{ blockers }} blocker{{ "" if blockers == 1 else "s" }}{% endif %}{% if blockers and majors %}, {% endif %}{% if majors %}{{ majors }} major{% endif %}){% endif %}{% endif %}
{%- endif %}
