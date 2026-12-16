-- The account nickname a runner names in its Hello (#1894, design #1892 section 4.2): the name an
-- operator gives the harness account the runner uses, by which GetBudget groups the limits and
-- throttles the runners report. NULL for a runner that names none, never empty text, and NULL for
-- every row so far, until the runner's next Hello.
ALTER TABLE runners ADD COLUMN account_nickname text CHECK (account_nickname <> '');
