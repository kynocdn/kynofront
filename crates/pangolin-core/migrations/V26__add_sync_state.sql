-- V26: the console's sync epoch and version token (issue #453)
--
-- The KynoCDN Console stages content changes and commits a sync batch by
-- writing its epoch and version token through PUT /api/v1/sync_state. The
-- node stores both as opaque strings: the console alone parses and
-- compares them. A fresh database starts empty, which the console treats
-- as version 0.
ALTER TABLE api_config ADD COLUMN sync_epoch   TEXT NOT NULL DEFAULT '';
ALTER TABLE api_config ADD COLUMN sync_version TEXT NOT NULL DEFAULT '';
