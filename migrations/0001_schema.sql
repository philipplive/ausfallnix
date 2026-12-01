CREATE EXTENSION IF NOT EXISTS timescaledb;

CREATE TYPE object_status AS ENUM ('unknown', 'up', 'warning', 'down', 'down_ack', 'paused', 'unusual');
CREATE TYPE object_kind AS ENUM ('group', 'device', 'sensor');

-- ---------------------------------------------------------------
-- Hierarchie
-- ---------------------------------------------------------------
CREATE TABLE groups (
    id           bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    parent_id    bigint REFERENCES groups(id) ON DELETE CASCADE,
    name         text NOT NULL,
    settings     jsonb NOT NULL DEFAULT '{}',
    paused       boolean NOT NULL DEFAULT false,
    paused_until timestamptz,
    pause_reason text,
    position     int NOT NULL DEFAULT 0,
    created_at   timestamptz NOT NULL DEFAULT now(),
    updated_at   timestamptz NOT NULL DEFAULT now(),
    UNIQUE NULLS NOT DISTINCT (parent_id, name)
);
CREATE UNIQUE INDEX groups_single_root ON groups ((parent_id IS NULL)) WHERE parent_id IS NULL;
INSERT INTO groups (name) VALUES ('Root');

CREATE TABLE devices (
    id               bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    group_id         bigint NOT NULL REFERENCES groups(id) ON DELETE CASCADE,
    name             text NOT NULL,
    host             text NOT NULL,
    settings         jsonb NOT NULL DEFAULT '{}',
    master_sensor_id bigint,
    paused           boolean NOT NULL DEFAULT false,
    paused_until     timestamptz,
    pause_reason     text,
    created_at       timestamptz NOT NULL DEFAULT now(),
    updated_at       timestamptz NOT NULL DEFAULT now(),
    -- Import und SNMP-Discovery identifizieren Geräte und Sensoren über den Namen
    UNIQUE (group_id, name)
);
CREATE INDEX ON devices (group_id);

CREATE TABLE sensors (
    id           bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    device_id    bigint NOT NULL REFERENCES devices(id) ON DELETE CASCADE,
    name         text NOT NULL,
    sensor_type  text NOT NULL,
    config       jsonb NOT NULL DEFAULT '{}',
    settings     jsonb NOT NULL DEFAULT '{}',
    paused       boolean NOT NULL DEFAULT false,
    paused_until timestamptz,
    pause_reason text,
    priority     smallint NOT NULL DEFAULT 3 CHECK (priority BETWEEN 1 AND 5),
    created_at   timestamptz NOT NULL DEFAULT now(),
    updated_at   timestamptz NOT NULL DEFAULT now(),
    UNIQUE (device_id, name)
);
CREATE INDEX ON sensors (device_id);
CREATE INDEX ON sensors (sensor_type);

ALTER TABLE devices ADD FOREIGN KEY (master_sensor_id) REFERENCES sensors(id) ON DELETE SET NULL;

CREATE TABLE channels (
    id                bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    sensor_id         bigint NOT NULL REFERENCES sensors(id) ON DELETE CASCADE,
    key               text NOT NULL,
    name              text NOT NULL,
    unit              text,
    is_primary        boolean NOT NULL DEFAULT false,
    limits_enabled    boolean NOT NULL DEFAULT false,
    limit_max_error   double precision,
    limit_max_warning double precision,
    limit_min_warning double precision,
    limit_min_error   double precision,
    limit_message     text,
    hidden            boolean NOT NULL DEFAULT false,
    created_at        timestamptz NOT NULL DEFAULT now(),
    UNIQUE (sensor_id, key)
);

-- Abhängigkeiten: Objekt (und alles darunter) wird pausiert, wenn depends_on down ist
CREATE TABLE dependencies (
    object_kind object_kind NOT NULL,
    object_id   bigint NOT NULL,
    depends_on  bigint NOT NULL REFERENCES sensors(id) ON DELETE CASCADE,
    PRIMARY KEY (object_kind, object_id, depends_on)
);
CREATE INDEX ON dependencies (depends_on);

CREATE TABLE tags (
    object_kind object_kind NOT NULL,
    object_id   bigint NOT NULL,
    tag         text NOT NULL,
    PRIMARY KEY (object_kind, object_id, tag)
);
CREATE INDEX ON tags (tag);

CREATE TABLE maintenance_windows (
    id          bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    object_kind object_kind NOT NULL,
    object_id   bigint NOT NULL,
    starts_at   timestamptz NOT NULL,
    ends_at     timestamptz NOT NULL,
    reason      text,
    CHECK (ends_at > starts_at)
);
CREATE INDEX ON maintenance_windows (object_kind, object_id);

-- ---------------------------------------------------------------
-- Laufzeitzustand
-- ---------------------------------------------------------------
CREATE TABLE sensor_state (
    sensor_id        bigint PRIMARY KEY REFERENCES sensors(id) ON DELETE CASCADE,
    status           object_status NOT NULL DEFAULT 'unknown',
    status_since     timestamptz NOT NULL DEFAULT now(),
    message          text,
    last_check_at    timestamptz,
    last_up_at       timestamptz,
    last_down_at     timestamptz,
    consecutive_fail int NOT NULL DEFAULT 0,
    acknowledged_at  timestamptz,
    ack_message      text,
    last_values      jsonb
) WITH (fillfactor = 70);

-- Letztes Signal pro Heartbeat-Token (Sensortyp "heartbeat").
-- Nur für den Neustart: im Betrieb hält die Engine den Stand im Speicher.
-- Bewusst ohne Fremdschlüssel (das Token steht in sensors.config); verwaiste Einträge
-- (Sensor gelöscht, Token geändert) räumt die Engine beim Start auf.
CREATE TABLE heartbeats (
    token   text PRIMARY KEY,
    time    timestamptz NOT NULL,
    ok      boolean NOT NULL,
    message text
);

-- ---------------------------------------------------------------
-- Zeitreihen
-- ---------------------------------------------------------------
CREATE TABLE measurements (
    time       timestamptz NOT NULL,
    channel_id bigint NOT NULL,
    value      double precision NOT NULL
);
-- create_hypertable legt einen Index auf (time DESC) an. Hier bleibt er: die Refresh-Policy des Continuous Aggregate
-- filtert alle 5 Minuten nur über die Zeit und würde sonst den ganzen aktuellen Chunk lesen.
SELECT create_hypertable('measurements', by_range('time', INTERVAL '1 day'));
CREATE INDEX ON measurements (channel_id, time DESC);
ALTER TABLE measurements SET (
    timescaledb.compress,
    timescaledb.compress_segmentby = 'channel_id',
    timescaledb.compress_orderby   = 'time DESC'
);
SELECT add_compression_policy('measurements', INTERVAL '2 days');
SELECT add_retention_policy('measurements', INTERVAL '90 days');

CREATE TABLE sensor_results (
    time        timestamptz NOT NULL,
    sensor_id   bigint NOT NULL,
    status      object_status NOT NULL,
    duration_ms int,
    message     text
);
-- Gelesen werden fast nur die letzten 24 Stunden eines Sensors: kleine Chunks, frühe Kompression.
-- Kein Standardindex auf (time DESC): gelesen wird nur über (sensor_id, time), er würde nur Schreiblast kosten.
SELECT create_hypertable('sensor_results', by_range('time', INTERVAL '1 day'), create_default_indexes => false);
CREATE INDEX ON sensor_results (sensor_id, time DESC);
ALTER TABLE sensor_results SET (
    timescaledb.compress,
    timescaledb.compress_segmentby = 'sensor_id',
    timescaledb.compress_orderby   = 'time DESC'
);
SELECT add_compression_policy('sensor_results', INTERVAL '1 day');
SELECT add_retention_policy('sensor_results', INTERVAL '30 days');

CREATE TABLE state_changes (
    time       timestamptz NOT NULL,
    sensor_id  bigint NOT NULL,
    old_status object_status NOT NULL,
    new_status object_status NOT NULL,
    message    text
);
-- Den Standardindex auf (time DESC) nutzt die Liste der letzten Statuswechsel über alle Sensoren.
SELECT create_hypertable('state_changes', by_range('time', INTERVAL '30 days'));
CREATE INDEX ON state_changes (sensor_id, time DESC);

-- ---------------------------------------------------------------
-- Benachrichtigungen
-- ---------------------------------------------------------------
CREATE TABLE notification_targets (
    id      bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    name    text NOT NULL UNIQUE,
    -- Der Webhook sendet das vollständige JSON; Slack-kompatible Empfänger lesen daraus das Feld "text".
    kind    text NOT NULL DEFAULT 'webhook' CHECK (kind = 'webhook'),
    config  jsonb NOT NULL,
    enabled boolean NOT NULL DEFAULT true
);

CREATE TABLE notification_triggers (
    id              bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    object_kind     object_kind NOT NULL,
    object_id       bigint NOT NULL,
    statuses        object_status[] NOT NULL DEFAULT '{down}',
    delay_seconds   int NOT NULL DEFAULT 0 CHECK (delay_seconds >= 0),
    notify_recovery boolean NOT NULL DEFAULT true,
    target_id       bigint NOT NULL REFERENCES notification_targets(id) ON DELETE CASCADE,
    enabled         boolean NOT NULL DEFAULT true
);
CREATE INDEX ON notification_triggers (object_kind, object_id);

-- Zustand und Warteschlange überstehen Neustarts.
-- Für welche (Trigger, Sensor) eine Problem-Meldung verschickt wurde; Grundlage für Recovery-Meldungen.
CREATE TABLE notification_sent (
    trigger_id bigint NOT NULL REFERENCES notification_triggers(id) ON DELETE CASCADE,
    sensor_id  bigint NOT NULL REFERENCES sensors(id) ON DELETE CASCADE,
    time       timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (trigger_id, sensor_id)
);
CREATE INDEX ON notification_sent (sensor_id);

-- Ausstehende Meldungen (Verzögerung des Triggers, Wiederholung nach Fehlern).
-- Pro (Trigger, Sensor) wird strikt in Reihenfolge der id zugestellt.
CREATE TABLE notification_outbox (
    id            bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    created_at    timestamptz NOT NULL DEFAULT now(),
    due_at        timestamptz NOT NULL,
    trigger_id    bigint NOT NULL REFERENCES notification_triggers(id) ON DELETE CASCADE,
    sensor_id     bigint NOT NULL REFERENCES sensors(id) ON DELETE CASCADE,
    event         text NOT NULL CHECK (event IN ('status_change', 'recovery')),
    -- Nur zustellen, wenn der Sensor beim ersten Versuch noch in diesem Zustand ist (Trigger mit Verzögerung)
    expect_status object_status,
    expect_since  timestamptz,
    payload       jsonb NOT NULL,
    attempts      int NOT NULL DEFAULT 0,
    last_error    text
);
CREATE INDEX ON notification_outbox (due_at);
CREATE INDEX ON notification_outbox (trigger_id, sensor_id, id);
CREATE INDEX ON notification_outbox (sensor_id);

CREATE TABLE notification_log (
    time       timestamptz NOT NULL,
    trigger_id bigint,
    target_id  bigint,
    sensor_id  bigint,
    success    boolean NOT NULL,
    payload    jsonb,
    error      text
);
SELECT create_hypertable('notification_log', by_range('time', INTERVAL '30 days'));
SELECT add_retention_policy('notification_log', INTERVAL '180 days');

-- ---------------------------------------------------------------
-- API-Zugriff & Audit
-- ---------------------------------------------------------------
-- Rollen:
--   read  : nur lesen
--   write : Objekte, Sensoren, Limits, Pausen, Wartungsfenster usw. ändern
--   admin : zusätzlich API-Keys, Audit-Log und Benachrichtigungen
CREATE TABLE api_keys (
    id           bigint GENERATED ALWAYS AS IDENTITY PRIMARY KEY,
    name         text NOT NULL,
    key_hash     bytea NOT NULL UNIQUE,
    prefix       text NOT NULL,
    role         text NOT NULL CHECK (role IN ('read', 'write', 'admin')),
    expires_at   timestamptz,
    last_used_at timestamptz,
    created_at   timestamptz NOT NULL DEFAULT now(),
    revoked_at   timestamptz
);
-- Namen müssen nur unter aktiven Keys eindeutig sein: nach einem Widerruf ist der Name wieder frei.
CREATE UNIQUE INDEX api_keys_name_active_key ON api_keys (name) WHERE revoked_at IS NULL;

-- Sessions der Weboberfläche (Login mit API-Key). Gespeichert wird nur der Hash des Cookies.
-- Widerruf oder Ablauf des Keys beendet auch seine Sessions (Prüfung bei jedem Request).
CREATE TABLE ui_sessions (
    token_hash   bytea PRIMARY KEY,
    api_key_id   bigint NOT NULL REFERENCES api_keys(id) ON DELETE CASCADE,
    created_at   timestamptz NOT NULL DEFAULT now(),
    last_seen_at timestamptz NOT NULL DEFAULT now(),
    expires_at   timestamptz NOT NULL,
    user_agent   text
);
CREATE INDEX ON ui_sessions (api_key_id);
CREATE INDEX ON ui_sessions (expires_at);

CREATE TABLE audit_log (
    time        timestamptz NOT NULL DEFAULT now(),
    api_key_id  bigint,
    action      text NOT NULL,
    object_kind text NOT NULL,
    object_id   bigint,
    data        jsonb
);
SELECT create_hypertable('audit_log', by_range('time', INTERVAL '90 days'));

-- ---------------------------------------------------------------
-- Polymorphe Referenzen aufräumen (greift auch bei Kaskaden)
-- ---------------------------------------------------------------
CREATE FUNCTION cleanup_object_refs() RETURNS trigger LANGUAGE plpgsql AS $$
DECLARE
    k object_kind := TG_ARGV[0]::object_kind;
BEGIN
    DELETE FROM tags                  WHERE object_kind = k AND object_id = OLD.id;
    DELETE FROM dependencies          WHERE object_kind = k AND object_id = OLD.id;
    DELETE FROM maintenance_windows   WHERE object_kind = k AND object_id = OLD.id;
    DELETE FROM notification_triggers WHERE object_kind = k AND object_id = OLD.id;
    RETURN OLD;
END $$;

CREATE TRIGGER groups_cleanup  AFTER DELETE ON groups  FOR EACH ROW EXECUTE FUNCTION cleanup_object_refs('group');
CREATE TRIGGER devices_cleanup AFTER DELETE ON devices FOR EACH ROW EXECUTE FUNCTION cleanup_object_refs('device');
CREATE TRIGGER sensors_cleanup AFTER DELETE ON sensors FOR EACH ROW EXECUTE FUNCTION cleanup_object_refs('sensor');

-- ---------------------------------------------------------------
-- Zeitreihen gelöschter Sensoren und Kanäle aufräumen
-- (asynchron durch die Engine; Löschen in komprimierten Chunks kann dauern)
-- ---------------------------------------------------------------
CREATE TABLE deleted_objects (
    kind       text NOT NULL CHECK (kind IN ('sensor', 'channel')),
    id         bigint NOT NULL,
    deleted_at timestamptz NOT NULL DEFAULT now(),
    PRIMARY KEY (kind, id)
);

CREATE FUNCTION remember_deleted() RETURNS trigger LANGUAGE plpgsql AS $$
BEGIN
    INSERT INTO deleted_objects (kind, id) VALUES (TG_ARGV[0], OLD.id) ON CONFLICT DO NOTHING;
    RETURN OLD;
END $$;

-- Greift auch bei Kaskaden (Gerät oder Gruppe gelöscht)
CREATE TRIGGER sensors_remember_deleted  AFTER DELETE ON sensors  FOR EACH ROW EXECUTE FUNCTION remember_deleted('sensor');
CREATE TRIGGER channels_remember_deleted AFTER DELETE ON channels FOR EACH ROW EXECUTE FUNCTION remember_deleted('channel');
