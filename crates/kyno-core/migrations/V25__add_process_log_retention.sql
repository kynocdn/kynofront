-- V25: the process log file's retention (issue #424)
--
-- The gateway's own log file -- the stderr tee configured by
-- `log.file` in `ngx.yml` -- used to grow without bound: nothing
-- rolled it and nothing deleted it. It is the only log file the
-- product keeps locally that the operator could not bound.
--
-- The gateway now rolls the file at UTC midnight (the rolled file is
-- `<path>.<YYYY-MM-DD>`) and the same cleanup worker that sweeps the
-- three JSONL streams deletes the rolled files.
--
-- The column lives on the `system_config` singleton, next to the
-- three stream retentions: one row, one place, one push from the
-- console.
--
--   log_process_retention_days  how many days of rolled process-log
--                               files are kept (0 = keep them
--                               forever)
--
-- The default is 30 days -- the same value the bot and the referer
-- stream carry. The column carries its default, so an upgraded row
-- reads it without a backfill and a fresh database seeds the same
-- value.

ALTER TABLE system_config
  ADD COLUMN log_process_retention_days INTEGER NOT NULL DEFAULT 30;
