{#- What `help.md` and `hint.md` list: the Commands section of the approval the issue awaits,
    or that none is awaited. `kind` is the noun of what is awaited, or null for none, and
    `commands` those of `commands.md`. -#}
{% if kind %}
{% include "pipelines/templates/messages/commands.md" %}
{% else %}
No approval is awaited on this issue, so no command applies now.
{% endif %}
