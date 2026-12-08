Thank you, @{{ pr.author.login }}: everyone this pull request names has signed the mintswarm contributor licence agreement.
{% for s in status.signers if s.state == "signed" %}
{% if loop.first %}

{% endif %}
- {% if s.login is defined %}@{{ s.login }}{% else %}{{ s.identity }}{% endif %}{% if s.signature is defined %}: version {{ s.signature.version }}, [signed here]({{ s.signature.url }}){% endif %}

{% endfor %}
