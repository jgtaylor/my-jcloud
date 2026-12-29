-- D13: per-file transmission checksum (docs/planning/FEATURE_TRIAGE.md D13):
-- backs the `oc:checksums` PROPFIND property. NULL = no checksum computed;
-- values are `ALGO:hex` strings — either the server-computed SHA-256 of the
-- file content or, on a plain PUT carrying an `OC-Checksum` header, the
-- client's own value stored verbatim (matching Nextcloud, where checksum
-- validation is a bulk-upload-only feature). Recomputed from file content on
-- every re-index, so MOVE/COPY/rename/rsync paths carry it without any
-- per-transport special casing.
ALTER TABLE files_metadata ADD COLUMN checksum TEXT;