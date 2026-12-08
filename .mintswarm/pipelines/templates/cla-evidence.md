The CLA signatures recorded on pull request #{{ pr.number }}:

| Signer | Version | Source | URL | SHA-256 | Edited | Recorded |
| --- | --- | --- | --- | --- | --- | --- |
{% for s in signatures.signatures %}
| @{{ s.login }} | {{ s.version }} | {{ "pull request description" if s.source == "pr_body" else ("comment" if s.source == "comment" else s.source) }} | {{ s.url }} | {{ s.sha256 }} | {{ s.edited_at }} | {{ s.recorded_at }} |
{% endfor %}
{% for s in signatures.signatures %}

Thank you, @{{ s.login }}, for signing the mintswarm CLA {{ s.version }}.
{% endfor %}
