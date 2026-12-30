-- The sliding admin window (#2559, design #634 sections 10.2 and 14): what opened a session's
-- admin window.
--
-- A window a GitHub fresh sign-in opened holds the admin-level GitHub actions; one an OIDC fresh
-- sign-in or a host confirmation opened holds only the plane administration actions. The opener
-- is set exactly when `admin_window_at` is. Nothing set `admin_window_at` before, so every
-- session from before keeps two nulls.
ALTER TABLE sessions
    ADD COLUMN admin_window_opener text
        CHECK (admin_window_opener IN ('github_fresh_sign_in', 'oidc_fresh_sign_in',
                                       'host_confirmation')),
    ADD CONSTRAINT sessions_admin_window_opener_paired
        CHECK ((admin_window_opener IS NULL) = (admin_window_at IS NULL));
