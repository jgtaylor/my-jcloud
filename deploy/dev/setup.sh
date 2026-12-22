#!/bin/sh
# Render the dev Authelia configuration from its template.
#
# One-time (re-run only to rotate the dev secrets). Writes:
#   deploy/dev/.secrets.env              - random secrets (gitignored)
#   deploy/dev/authelia/config/configuration.yml - rendered (gitignored)
#
# Secrets are generated with openssl if .secrets.env does not exist.
# If it does exist, existing values are reused.
set -eu

dir=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
env_file="$dir/.secrets.env"
tmpl="$dir/authelia/config/configuration.yml.tmpl"
out="$dir/authelia/config/configuration.yml"

if [ ! -f "$env_file" ]; then
    {
        printf 'JWT_SECRET=%s\n' "$(openssl rand -hex 32)"
        printf 'SESSION_SECRET=%s\n' "$(openssl rand -hex 32)"
        printf 'ENCRYPTION_KEY=%s\n' "$(openssl rand -hex 32)"
    } > "$env_file"
    chmod 600 "$env_file"
    echo "generated $env_file"
fi

# shellcheck disable=SC1090
. "$env_file"

sed \
    -e "s|__JWT_SECRET__|$JWT_SECRET|g" \
    -e "s|__SESSION_SECRET__|$SESSION_SECRET|g" \
    -e "s|__ENCRYPTION_KEY__|$ENCRYPTION_KEY|g" \
    "$tmpl" > "$out"
chmod 600 "$out"
echo "rendered $out"
