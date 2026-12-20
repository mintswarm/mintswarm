-- The permission policy of a pinned work item (#1861): the sha256 of the canonical bytes of the
-- policy built from the stage files and the ceiling at the definitions commit and the grants at
-- the settings commit, which the blob store holds under it. NULL means that the item has no
-- policy, never an open one: pins written before this migration read NULL until their next repin.
ALTER TABLE work_item_pins ADD COLUMN policy_sha256 text
    CHECK (policy_sha256 ~ '^[0-9a-f]{64}$');
