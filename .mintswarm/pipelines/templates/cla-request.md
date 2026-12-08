Thank you for this pull request, @{{ pr.author.login }}.

Before anything else runs on it, everyone who opened it, authored its commits or is named as a co-author in them has to sign the mintswarm contributor licence agreement, `CLA.md` at the root of the repository. Posting the line is enough: the check runs again on the edit or the comment.
{% for s in status.signers if s.state == "pending" %}

{% if s.login is defined %}@{{ s.login }}{% if s.identity != s.login %} ({{ s.identity }}){% endif %}{% else %}{{ s.identity }}{% endif %}, please post this line on its own line, in this pull request's description or in a comment on it, to sign version {{ s.required_version if s.required_version is defined else status.version }} of the CLA:
{% if s.line is defined %}
{{ s.line | code -}}
{% endif %}
{% endfor %}
{% for s in status.signers if s.state == "unresolved" %}

{% if s.roles %}
{{ s.identity }} {{ ("is " ~ s.reason) if s.reason is defined else "resolves to no account" }}, so it cannot sign. Re-author the commit, or rewrite its Co-authored-by trailer, with the e-mail address of a GitHub account, such as its noreply address, or ask a maintainer for help.
{% else %}
{{ s.identity }}: {{ s.reason if s.reason is defined else "the check could not read this pull request in full" }}.
A maintainer has to look at it.
{% endif %}
{% endfor %}
