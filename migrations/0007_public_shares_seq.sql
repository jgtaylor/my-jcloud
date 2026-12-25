-- Numeric OCS share ids: the official clients address shares by integer
-- id (DELETE /shares/{id}) and key their local share database by it, but
-- public_shares is keyed by a UUID. `seq` is a stable per-row integer
-- exposed through the files_sharing OCS API; both insert sites assign
-- COALESCE(MAX(seq), 0) + 1.
ALTER TABLE public_shares ADD COLUMN seq INTEGER;

UPDATE public_shares SET seq = (
    SELECT COUNT(*) FROM public_shares p2 WHERE p2.id <= public_shares.id
);

CREATE UNIQUE INDEX idx_public_shares_seq ON public_shares(seq);