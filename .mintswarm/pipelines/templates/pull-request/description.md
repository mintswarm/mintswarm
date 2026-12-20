{#- The description of a job's pull request, over the data `fmt-review.py description` builds
    (description; description.example.json shows every key). `tool ship` writes the closing line below the
    text. Print every text through `raw`: `summary`, `changes` and `notes` are the session's own Markdown,
    which code checks, and code has made all but the code spans of `verification` plain. Each stands in a
    paragraph or list item of its own. -#}
{{ description.summary | raw }}

## Changes

{% for change in description.changes %}
- {{ change | raw }}
{% endfor %}

{% for note in description.notes %}
## {{ note.title | raw }}

{{ note.text | raw }}

{% endfor %}
## Verification

{% for row in description.verification %}
- {{ row.criterion | raw }}
  - {{ row.evidence | raw }}
{% else %}
The handoff lists no criterion.
{% endfor %}
