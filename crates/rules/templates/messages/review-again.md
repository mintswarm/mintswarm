{#- The comment on a person's review requested again. Code writes `marker` (the review-again
    marker) and the code spans `login`, `approved`, the commit the dismissed approval was given
    at, and `dismissing`, the commit whose push dismissed it; either commit is null when it is
    not known. Keep `marker` first; write no steer line. -#}
{{ marker | raw }}

Review requested again from {{ login | raw }}: their approval{% if approved %} of commit {{ approved | raw }}{% endif %} was dismissed{% if dismissing %} when commit {{ dismissing | raw }} was pushed{% endif %}.
