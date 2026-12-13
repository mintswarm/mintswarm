{#- mintswarm/gates: one line over the kept round's CTRF report (gates) and the session data. -#}
{%- set s = gates.results.summary -%}
Gates round {{ session.round }}: {% if s.failed == 0 %}{{ s.passed }} of {{ s.tests }} passed{% else %}{{ s.failed }} of {{ s.tests }} failed{% endif %}
