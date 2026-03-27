-- tokens for ongoing automatic cli login attempts
CREATE TABLE IF NOT EXISTS device_auth_sessions
(
    token        CHAR(16) PRIMARY KEY,
    user_id      TEXT                 DEFAULT NULL,
    started_at   TIMESTAMPTZ NOT NULL DEFAULT CURRENT_TIMESTAMP,
    completed_at TIMESTAMPTZ,

    FOREIGN KEY (user_id) REFERENCES users (user_id)
);

CREATE OR REPLACE FUNCTION notify_on_change() RETURNS TRIGGER AS
$$
DECLARE
    channel_name TEXT;
BEGIN
    IF TG_NARGS > 0 THEN
        channel_name := TG_ARGV[0];
    ELSE
        RAISE EXCEPTION 'no channel name supplied for change notification trigger';
    END IF;
    PERFORM PG_NOTIFY(
        channel_name,
        JSON_BUILD_OBJECT(
            'level', TG_level,
            'operation', TG_op,
            'record', TO_JSON(CASE WHEN TG_OP = 'DELETE' THEN OLD ELSE NEW END)
        )::TEXT
    );
    RETURN CASE WHEN TG_OP = 'DELETE' THEN OLD ELSE NEW END;
END;
$$ LANGUAGE plpgsql;

CREATE OR REPLACE TRIGGER notify_changes
    AFTER INSERT OR UPDATE OR DELETE
    ON device_auth_sessions
    FOR EACH ROW
EXECUTE FUNCTION notify_on_change('device_auth_session_changes');

CREATE OR REPLACE FUNCTION prevent_auth_session_token_deletion() RETURNS TRIGGER AS
$$
BEGIN
    -- -- Prevent "simple" record deletion from the `device_auth_sessions` table
    -- IF OLD.token = 'deleted' THEN
    --     RETURN OLD;
    -- END IF;

    RAISE EXCEPTION 'the "device_auth_sessions" table is immutable!';
END;
$$ LANGUAGE plpgsql;

CREATE OR REPLACE TRIGGER enforce_auth_session_immutability
    BEFORE DELETE
    ON device_auth_sessions
    FOR EACH ROW
EXECUTE FUNCTION prevent_auth_session_token_deletion();


CREATE OR REPLACE FUNCTION prevent_reused_device_auth_tokens() RETURNS TRIGGER AS
$$
BEGIN
    -- NOTE: uncomment the `IF` check below, along with the commented section
    -- in `prevent_auth_session_token_deletion` to enable manual, one-at-a-time
    -- deletion of auth token records
    --
    -- -- enable special case, manual deletion of auth token records
    -- IF (
    --     -- allow `token` to be set to 'deleted'
    --     NEW.token = 'delete-me'
    --     -- disallow the deletion of "incomplete" tokens
    --     AND OLD.user_id IS NOT NULL
    --     -- enforce immutable `user_id` values once set
    --     AND OLD.user_id = NEW.user_id
    --     -- enforce immutable `started_at` timestamps once set
    --     AND OLD.started_at = NEW.started_at
    --     -- disallow the deletion of "incomplete" tokens
    --     AND OLD.completed_at IS NOT NULL
    --     -- enforce immutable `completed_at`s once set
    --     AND OLD.completed_at = NEW.completed_at
    -- ) THEN
    --     RETURN NEW;
    -- END IF;

    IF (
        -- once set, `token` values are immutable
        OLD.token = NEW.token
        -- token "completion" is signaled by setting the
        -- `user_id` value of "incomplete" auth tokens
        AND OLD.user_id IS NULL AND NEW.user_id IS NOT NULL
        -- both the "old" and "new" `completed_at` timestamps must
        -- be NULL, as completion is set by this trigger
        -- if a value is present in either column, something is
        -- likely being done manually, and we should disallow the
        -- update for general security reasons
        AND OLD.completed_at IS NULL AND NEW.completed_at IS NULL
    ) THEN
        NEW.completed_at = CURRENT_TIMESTAMP;
        RETURN NEW;
    END IF;

    RAISE EXCEPTION 'the "device_auth_sessions" table is immutable!';
END;
$$ LANGUAGE plpgsql;

CREATE OR REPLACE TRIGGER enforce_single_use_device_auth_tokens
    BEFORE UPDATE OR DELETE
    ON device_auth_sessions
    FOR EACH ROW
EXECUTE FUNCTION prevent_reused_device_auth_tokens();
