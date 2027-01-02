-- The memory removal directive (#2725, #694 design §13): a `propose_memory_removal` directive asks
-- a runner to propose removing a memory that leaks a secret from the memory store. It carries no
-- attempt fence, so directives_fence holds for it unchanged; only the kind list of
-- 20261227152515_runner_directives widens.
ALTER TABLE directives DROP CONSTRAINT directives_kind_check,
    ADD CONSTRAINT directives_kind_check
    CHECK (kind IN ('cancel', 'interrupt', 'deliver', 'drain', 'upgrade',
                    'propose_memory_removal'));
