-- The draft's revision (#2483): every write that stores a draft in `item_drafts` takes a new
-- revision, a UUIDv7 the plane mints above the highest one it ever issued, and the Control API
-- serves it as the draft's etag. Drafts are written only under the job queue's transaction
-- advisory lock, which serialises the writers.
--
-- The rows already in `item_drafts` are deleted: no served call wrote a draft before this
-- migration, so they are test data no client can reach, and none needs a revision backfilled.
--
-- `item_draft_revision` holds one row, plane-wide: `latest`, the highest revision ever issued,
-- NULL until the first draft write. A draft's deletion, by a sent reply, by its work item's
-- deletion or by its project's, never touches it, so no later draft carries a deleted one's etag.
DELETE FROM item_drafts;

ALTER TABLE item_drafts ADD COLUMN revision uuid NOT NULL;

CREATE TABLE item_draft_revision (
    one    boolean PRIMARY KEY DEFAULT true CHECK (one),
    latest uuid
);
INSERT INTO item_draft_revision (one, latest) VALUES (true, NULL);
