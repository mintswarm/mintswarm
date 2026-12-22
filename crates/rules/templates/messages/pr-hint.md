{#- The answer to an approve command on a pull request. Code writes `marker` (the answer
    marker); `approve` is the command word and `review_url` the pull request's files page, where
    a review is given. Keep `marker` first. -#}
{{ marker | raw }}

A pull request is approved by a GitHub review of its head commit; an `{{ approve | raw }}` comment is no approval.

Give the [review]({{ review_url | raw }}).
