-- 0006_seed.sql — seed the company-wide 'general' channel.
--
-- team_id NULL = company-wide (core-team) channel; new users auto-join it at
-- registration (auth_api::register).
--
-- ON CONFLICT DO NOTHING keeps the statement safe to re-run. Note that the
-- unique (team_id, name) index never fires for NULL team_id (NULLs are
-- distinct), so de-duplication of a second run is the application's job
-- (ensure_general_channel, advisory-lock serialized) — and sqlx migrations
-- only ever run once per version.
INSERT INTO channels (name, is_private, topic, team_id)
VALUES ('general', false, 'Company-wide general chat', NULL)
ON CONFLICT DO NOTHING;
