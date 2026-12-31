{#- The Commands section that ends an approval package and the answers to `help` and a near
    miss. `kind` is the noun of what is approved (`plan`, `design` or `decomposition`), and
    `commands` lists each command, in order, by its `name` (`Approve`, `Changes`, `Reject` or
    `Help`) and the `word` that gives it. -#}
<details><summary>Commands</summary>

{% for command in commands %}
- `{{ command.word | raw }}`: {% if command.name == "Approve" %}approve the {{ kind | raw }} in the latest approval package; the comment's other lines are a note{% elif command.name == "Changes" %}ask for changes to the {{ kind | raw }} in the latest approval package; the comment's other lines say what to change{% elif command.name == "Reject" %}reject the {{ kind | raw }} in the latest approval package; the comment's other lines are a note{% else %}reply with the commands valid on this issue now{% endif %}.
{% endfor %}

A command counts only when it stands alone on its own line, outside quotes and code; only the first one in a comment counts.

</details>
