{#- An inline finding, rendered once per finding of `review.located` (item; review.example.json shows every
    key). Code writes the first line, with the finding's id and round, and a blank line above the text.
    Print `claim`, `evidence` and `suggested_fix` through `raw`, each in a paragraph of its own: code has
    made all but their code spans plain. Print `location`, never `path`; `claim_text` is for the
    annotation only. -#}
{{ item.claim | raw }}
{% if item.evidence %}

*Evidence:* {{ item.evidence | raw }}
{% endif %}
{% if item.suggested_fix %}

*Fix:* {{ item.suggested_fix | raw }}
{% endif %}
