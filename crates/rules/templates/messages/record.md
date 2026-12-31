{#- The record of a person's approval, changes request or rejection of a plan, design or
    decomposition.
    Code writes `markers` (the marker lines and the `decided` line), `package` (the `- Package:`
    line, the digest line and the binding list), `note` (the note in its fence, or null for none),
    and the code spans `approver` and `time`; `label` is `Plan`, `Design` or `Decomposition` and
    `ruling` is `approved`, `changes requested` or `rejected`. Keep `markers` first and `package` whole. -#}
{{ markers | raw }}

**{{ label | raw }} {{ ruling | raw }}** by {{ approver | raw }} at {{ time | raw }}.

{{ package | raw }}

{% if note %}
Note:

{{ note | raw }}
{% else %}
Note: none.
{% endif %}
