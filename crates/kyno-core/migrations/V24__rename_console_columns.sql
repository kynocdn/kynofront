-- V24: the console contract is renamed (issue #423)
--
-- The central fleet manager is **KynoCDN Console** now, and the two
-- columns that carry it are renamed with it:
--
--   * `is_cluster` becomes `console_enabled` — the state is not a
--     "runtime mode" with two names any more, but one switch: the
--     node connects to the console, and the console manages the node.
--   * `dash_api` becomes `console_api` — the base address the node
--     dials to reach the console.
--
-- The rename is a **clean break**: the columns are renamed in place,
-- so no alias and no legacy column survive the upgrade (issue #423,
-- R11).
--
-- The default address is baked in as well. An empty column used to
-- mean "use the built-in default", and the write path carried that
-- branch: every row now carries the address it dials, and an empty
-- field is written back as the default (issue #423, R6).
--
-- SQLite's `RENAME COLUMN` needs 3.25 or newer; the workspace
-- builds rusqlite 0.41 with the `bundled` feature, which ships a
-- SQLite new enough for it.

ALTER TABLE api_config RENAME COLUMN is_cluster TO console_enabled;

ALTER TABLE api_config RENAME COLUMN dash_api TO console_api;

UPDATE api_config
   SET console_api = 'https://dash.kynocdn.com/api/v1/'
 WHERE TRIM(console_api) = '';
