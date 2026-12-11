CREATE TABLE cursors (
    handle_sha256 bytea PRIMARY KEY CHECK (octet_length(handle_sha256) = 32),
    requester_kind text NOT NULL,
    member text,
    view_fingerprint text NOT NULL,
    verb text NOT NULL,
    state jsonb NOT NULL,
    expires_at timestamptz NOT NULL,
    CHECK ((requester_kind = 'bootstrap_admin' AND member IS NULL)
        OR (requester_kind = 'member' AND member IS NOT NULL))
);

CREATE INDEX cursors_expires_at ON cursors (expires_at);
