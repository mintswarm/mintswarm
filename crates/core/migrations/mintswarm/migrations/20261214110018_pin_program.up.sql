-- The compiled program of a pinned work item (#1583): the sha256 of the canonical bytes of its
-- pipeline definitions compiled at the definitions commit against the settings commit, which
-- the blob store holds under it. NULL when the definitions hold no pipeline document. Pins
-- written before this migration read NULL until their next repin.
ALTER TABLE work_item_pins ADD COLUMN program_sha256 text
    CHECK (program_sha256 ~ '^[0-9a-f]{64}$');
