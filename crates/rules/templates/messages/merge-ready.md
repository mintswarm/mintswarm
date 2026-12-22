{#- The keeper's merge-ready record on a pull request. Code writes `marker` (the merge-ready
    marker), `head_line` (the `Head:` line) and the code spans in `reviews` (each `author`, with
    the review's `url`) and `checks` (each `name` and `conclusion`). Keep `marker` first and
    `head_line` the first line after it that is not blank; write no steer line. -#}
{{ marker | raw }}

{{ head_line | raw }}
{% if reviews %}

{% for review in reviews %}
- Approved by {{ review.author | raw }} ([review]({{ review.url | raw }}))
{% endfor %}
{% endif %}
{% if checks %}

<details><summary>Checks ({{ checks | length }})</summary>

{% for check in checks %}
- Check {{ check.name | raw }}: {{ check.conclusion | raw }}
{% endfor %}

</details>
{% endif %}
