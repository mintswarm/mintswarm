{#- The keeper's record of a plan or decomposition approved under the maintainer's standing
    judged-80 policy. Code writes `markers` (the marker lines and the `decided` line), `package`
    (the `- Package:` line and the digest line) and the code spans `keeper` and `time`; `kind` is
    `plan` or `decomposition` and `label` its capitalised form, `confidence` the assessment's band
    and confidence, `assessment_url` and, for a plan, `shadow_url` the links, and `exemption`
    whether the plan's experimental exemption applies. Keep `markers` first and `package` whole. -#}
{{ markers | raw }}
**{{ label | raw }} approved** by {{ keeper | raw }} at {{ time | raw }} under the maintainer's standing judged-80 policy.

{{ package | raw }}
{% if exemption %}
- Experimental exemption: every path of the plan lies in an experimental folder, so its confidence, its hard triggers and the other floor rules do not count.
{% endif %}

{% if kind == "plan" %}
> Judged: {{ confidence | raw }}; floor, judgement, digest, base and safety verdicts checked by msw-judged-plan ([assessment]({{ assessment_url | raw }}), [shadow record]({{ shadow_url | raw }})).
{% else %}
> Judged: {{ confidence | raw }}, floor clean ([assessment]({{ assessment_url | raw }})).
{% endif %}
