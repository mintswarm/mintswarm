{#- mintswarm/address: one line over the session data, naming the new commit once the round is pushed. -#}
Round {{ session.round }}: {% if session.state == "in_progress" %}addressing the review{% elif session.commit == session.reviewed %}answered, no new commit{% else %}fixed in {{ session.commit[:7] }}{% endif %}
