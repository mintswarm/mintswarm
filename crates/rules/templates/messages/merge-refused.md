{#- The keeper's merge refusal on a pull request. Code writes `marker` (the merge-refused
    marker and the `refused` line), `head`, the head's code span, and `reasons`, the sentence
    of `merge-reason.md` for each reason, in a code span. Keep `marker` first; write no steer
    line. -#}
{{ marker | raw }}

Not merged at head {{ head | raw }}:

{% for reason in reasons %}
- {{ reason | raw }}
{% endfor %}
