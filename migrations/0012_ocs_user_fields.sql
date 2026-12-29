-- D12: OCS user-profile parity fields (docs/planning/FEATURE_TRIAGE.md D12):
-- `language`, `timezone` and additional mail addresses, exposed by
-- `GET /ocs/v{1,2}.php/cloud/user`. NULL = unset. `additional_mail` stores
-- a JSON array of strings, matching the provisioning API's UserDetails
-- shape (additional_mail: string[]).
ALTER TABLE users ADD COLUMN language TEXT;
ALTER TABLE users ADD COLUMN timezone TEXT;
ALTER TABLE users ADD COLUMN additional_mail TEXT;