{#- An annotation of the check mintswarm/review, rendered once per finding of `review.located` (item;
    review.example.json shows every key). The first line is the title and the rest the message. GitHub
    shows both as plain text, so print through `raw`, and `claim_text` rather than `claim`. -#}
{{ item.id | raw }} · {{ item.severity | raw }}
{{ item.claim_text | raw }}
