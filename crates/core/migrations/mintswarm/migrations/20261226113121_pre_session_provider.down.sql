ALTER TABLE device_logins
    DROP CONSTRAINT device_logins_shown,
    DROP COLUMN verification_uri,
    DROP COLUMN user_code;
ALTER TABLE pre_sessions
    DROP COLUMN provider;
