{#- The answer to a command that is not carried out. Code writes `marker` (the answer marker,
    and the `refused` line when the refusal is read back) and `reason`, the sentence of
    `reason.md` in a code span. Keep `marker` first. -#}
{{ marker | raw }}

Not done: {{ reason | raw }}
