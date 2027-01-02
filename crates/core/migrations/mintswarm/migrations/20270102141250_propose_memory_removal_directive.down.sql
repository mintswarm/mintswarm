DELETE FROM directives WHERE kind = 'propose_memory_removal';
ALTER TABLE directives DROP CONSTRAINT directives_kind_check,
    ADD CONSTRAINT directives_kind_check
    CHECK (kind IN ('cancel', 'interrupt', 'deliver', 'drain', 'upgrade'));
