-- Runner directives (#1228, design §7.4 of #155): what the plane asks a serve-mode runner to do
-- outside its claims, written in the transaction that issues it and fed to the runner's stream
-- once that transaction commits. A directive stays until a receipt settles it with the runner's
-- disposition, or hello-reconcile voids it; settled rows are kept, so this table is outside the
-- queue's live-only rule, and nothing prunes it yet.
--
-- `directive_id` is a UUIDv7 minted in Rust; it is not commit order. `body` is the encoded
-- `runner.v1.Directive` with an empty `directive_id`. The fence names the attempt of a `cancel`,
-- `interrupt` or `deliver`, never its job row, so a Cancel issued with the deletion of its job
-- outlives it: there is no foreign key to `jobs`. A deleted runner takes its directives with it.
-- `issued_at` is the issuing transaction's kept clock; `sent_at`, when a feed last handed the
-- directive to a stream, and `settled_at` are their statements' own clocks.
CREATE TABLE directives (
    directive_id uuid        PRIMARY KEY,
    runner_id    text        NOT NULL REFERENCES runners ON DELETE CASCADE,
    kind         text        NOT NULL
        CHECK (kind IN ('cancel', 'interrupt', 'deliver', 'drain', 'upgrade')),
    body         bytea       NOT NULL,
    attempt      text,
    lease_epoch  bigint,
    issued_at    timestamptz NOT NULL,
    sent_at      timestamptz,
    settled_at   timestamptz,
    disposition  text        CHECK (disposition IN (
        'DIRECTIVE_DISPOSITION_APPLIED_IN_SESSION',
        'DIRECTIVE_DISPOSITION_APPLIED_AT_BOUNDARY',
        'DIRECTIVE_DISPOSITION_CANCELLED',
        'DIRECTIVE_DISPOSITION_NOT_APPLICABLE',
        'DIRECTIVE_DISPOSITION_UNSUPPORTED',
        'DIRECTIVE_DISPOSITION_DELIVERED'
    )),
    void         boolean     NOT NULL DEFAULT false,
    CONSTRAINT directives_fence CHECK (
        (attempt IS NULL) = (lease_epoch IS NULL)
        AND (attempt IS NOT NULL) = (kind IN ('cancel', 'interrupt', 'deliver'))
    ),
    CONSTRAINT directives_settlement CHECK (
        (settled_at IS NULL) = (disposition IS NULL AND NOT void)
        AND NOT (void AND disposition IS NOT NULL)
    )
);
CREATE INDEX directives_unsettled ON directives (runner_id, issued_at) WHERE settled_at IS NULL;
