{#- mintswarm/review: one line naming the round and the cap, over the review (review) and the session data. -#}
{%- set found = review.findings if review.findings is defined and review.findings else [] -%}
{%- set blockers = found | selectattr("severity", "equalto", "blocker") | list | length -%}
{%- set majors = found | selectattr("severity", "equalto", "major") | list | length -%}
Round {{ session.round }} of {{ session.cap }}: {% if session.state == "in_progress" %}under review{% elif not found %}no findings{% else %}{{ found | length }} finding{{ "" if found | length == 1 else "s" }}{% if blockers or majors %} ({% if blockers %}{{ blockers }} blocker{{ "" if blockers == 1 else "s" }}{% endif %}{% if blockers and majors %}, {% endif %}{% if majors %}{{ majors }} major{% endif %}){% endif %}{% endif %}
