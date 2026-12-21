{#- The TL;DR comment of a plan, over the data `package.py tldr` builds (package; tldr.example.json shows
    every key). `bullets` is null when the plan has no usable TL;DR. Print through `raw` only
    `bullets`, which code checks, each in a list item of its own. -#}
### Plan TL;DR

{% if package.bullets is none %}
The plan has no usable TL;DR.
{% else %}
{% for bullet in package.bullets %}
- {{ bullet | raw }}
{% endfor %}
{% endif %}

Full plan: {{ package.plan }}
