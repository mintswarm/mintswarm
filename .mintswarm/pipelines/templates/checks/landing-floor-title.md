{#- mintswarm/landing at its start and on a floor hit: one line over the session data alone. -#}
{% if session.state == "in_progress" %}Landing: assessing{% elif not session.floor.usable %}Landing floor: unusable{% else %}Landing floor: {{ session.floor.hits | join(", ") }} hit{% endif %}
