{#- The record of the maintainer's answers, over the data `message.py data qa-record` builds (message;
    qa-record.example.json shows every key): `answered` has a `url` for an answer given on the issue, or
    the `date` of one given in the session. `mintswarm-server comment` writes the steer marker above the
    text, and code refuses a line that opens as a mintswarm marker. Print each `question` and `answer`
    through `raw`, alone on its line at the line's start, with a blank line on both sides: they are
    block quotes of the exact words, which later stages read, and code refuses a changed one. `notes`
    go through `raw` too, as the session's own Markdown, which code checks. -#}
**Q&A record{{ ": " ~ message.about if message.about else "" }}**

{% for a in message.answers %}
**Question**

{{ a.question | raw }}

**Answer**

{{ a.answer | raw }}

{% endfor %}
Answered by {{ message.answered.by }} {% if message.answered.url %}in [this comment]({{ message.answered.url }}){% else %}in the session on {{ message.answered.date }}{% endif %}.{% if message.asked %} Asked in [{{ message.asked.label }}]({{ message.asked.url }}).{% endif %}

{% for note in message.notes %}
- {{ note | raw }}
{% endfor %}
