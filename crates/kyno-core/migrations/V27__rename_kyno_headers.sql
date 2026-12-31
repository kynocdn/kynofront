-- V27: rename the gateway-header switch to the KynoFront vocabulary.
--
-- V8 named the column after the product as it was then.  The product
-- is KynoFront now and the four gateway headers carry its name, so the
-- column is renamed in place — no alias and no legacy column survive.
-- SQLite keeps the value, the default and the NOT NULL constraint.
--
-- The old migration itself is left untouched: migrations are
-- append-only.

ALTER TABLE system_config RENAME COLUMN pgl_headers_enabled TO kyno_headers_enabled;
