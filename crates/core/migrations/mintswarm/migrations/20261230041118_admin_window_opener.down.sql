ALTER TABLE sessions
    DROP CONSTRAINT sessions_admin_window_opener_paired,
    DROP COLUMN admin_window_opener;
