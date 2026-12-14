{#- mintswarm/landing on a person's verdict at approve_pr: one line over the session data. -#}
{% if session.state == "success" %}Landing: approved{% else %}Landing: changes requested{% endif %}
