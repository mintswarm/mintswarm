-- Reverts 20261229063854_item_draft_revision: the drafts stay, without their revision.
DROP TABLE item_draft_revision;
ALTER TABLE item_drafts DROP COLUMN revision;
