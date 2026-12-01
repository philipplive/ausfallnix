-- no-transaction
-- Continuous Aggregates dürfen nicht in einer Transaktion erstellt werden.

CREATE MATERIALIZED VIEW IF NOT EXISTS measurements_5m
WITH (timescaledb.continuous, timescaledb.materialized_only = false) AS
SELECT time_bucket('5 minutes', time) AS bucket,
       channel_id,
       avg(value) AS avg,
       min(value) AS min,
       max(value) AS max,
       count(*)   AS samples
FROM measurements
GROUP BY bucket, channel_id
WITH NO DATA;

SELECT add_continuous_aggregate_policy('measurements_5m',
    start_offset => INTERVAL '1 hour',
    end_offset => INTERVAL '5 minutes',
    schedule_interval => INTERVAL '5 minutes',
    if_not_exists => true);

CREATE MATERIALIZED VIEW IF NOT EXISTS measurements_1h
WITH (timescaledb.continuous, timescaledb.materialized_only = false) AS
SELECT time_bucket('1 hour', bucket) AS bucket,
       channel_id,
       sum(avg * samples) / sum(samples) AS avg,
       min(min) AS min,
       max(max) AS max,
       sum(samples)::bigint AS samples
FROM measurements_5m
GROUP BY 1, channel_id
WITH NO DATA;

SELECT add_continuous_aggregate_policy('measurements_1h',
    start_offset => INTERVAL '1 day',
    end_offset => INTERVAL '1 hour',
    schedule_interval => INTERVAL '1 hour',
    if_not_exists => true);

SELECT add_retention_policy('measurements_5m', INTERVAL '1 year', if_not_exists => true);
SELECT add_retention_policy('measurements_1h', INTERVAL '5 years', if_not_exists => true);
