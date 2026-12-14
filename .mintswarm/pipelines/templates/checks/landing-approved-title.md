{#- mintswarm/landing at approve_pr, while it waits and on a person's verdict: one line over the session data. -#}
{% if session.state == "in_progress" %}Landing: awaiting approval{% elif session.state == "success" %}Landing: approved{% else %}Landing: changes requested{% endif %}
