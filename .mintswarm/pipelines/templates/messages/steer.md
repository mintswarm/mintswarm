{#- A decision of the maintainer which the keeper relays, over the data `message.py data steer` builds
    (message; steer.example.json shows every key): `given` has a `url` for words given on the tracker, or
    the `date` of words given in the session. `mintswarm-server comment` writes the steer marker above
    the text, and code refuses a line that opens as a mintswarm marker. Print `words` through `raw`,
    alone on its line at the line's start, with a blank line on both sides: it is a block quote of the
    exact words, and code refuses a changed one. `decision` goes through `raw` too, as the session's
    own Markdown, which code checks. -#}
**Maintainer decision{{ ": " ~ message.about if message.about else "" }}**

{{ message.words | raw }}

Given by {{ message.given.by }} {% if message.given.url %}in [this comment]({{ message.given.url }}){% else %}in the session on {{ message.given.date }}{% endif %}.
{% if message.decision %}

What this decides:

{% for text in message.decision %}
- {{ text | raw }}
{% endfor %}
{% endif %}
