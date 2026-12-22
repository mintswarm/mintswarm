{#- The reply when an approval set by hand in `msw-state` is set back. Code writes `marker`
    (the set-back marker) and `reason`, the sentence of `reason.md` in a code span; `state` is
    the value it went back to and `approve` the command word that approves. Keep `marker`
    first. -#}
{{ marker | raw }}

`msw-state` went back to `{{ state | raw }}`: {{ reason | raw }}.

To approve, comment `{{ approve | raw }}` on a line of its own.
