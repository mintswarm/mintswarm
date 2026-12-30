DROP INDEX user_actions_echo_delivery_id;
DROP INDEX user_actions_github_object_id;
DROP INDEX user_actions_project_user_requested;
ALTER TABLE user_actions
    DROP COLUMN echo_object_id,
    DROP COLUMN value,
    DROP COLUMN project;
