{#- The text of a check run whose stage record is over GitHub's limit: one line over where the record is (record: `url`, or null, and `round`, the job's kept round). -#}
The record is too long for a check run; {% if record.url %}see {{ record.url }}.{% else %}it is kept in the job's {{ record.round }} round.{% endif %}
