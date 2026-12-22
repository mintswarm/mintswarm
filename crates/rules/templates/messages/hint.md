{#- The answer to a near miss of a command. Code writes `marker` (the answer marker); `hint`
    has the `name` `NotACommand`, with `token`, the code span of the token written, or
    `DidYouMean`, with `command`, the word of the nearest command; `kind` and `commands` are
    those of `commands-or-none.md`. Keep `marker` first. -#}
{{ marker | raw }}

{% if hint.name == "NotACommand" %}
{{ hint.token | raw }} is not a command.
{% else %}
Did you mean `{{ hint.command | raw }}`?
{% endif %}

{% include "pipelines/templates/messages/commands-or-none.md" %}
