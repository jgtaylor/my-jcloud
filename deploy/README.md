# Deploy: my-jcloud + Caddy + Authelia

Podman Compose stack for a production-style deployment:

- **my-jcloud** — storage server (built from `../Containerfile`), HTTP on
  8080 (internal) and rsync-over-SSH on 2222 (published).
- **Authelia** — SSO portal; protects the web UI with 2FA.
- **Caddy** — reverse proxy with automatic TLS for the app domain and the
  Authelia portal subdomain.

## Files

| File | Purpose |
| --- | --- |
| `compose.yml` | The stack definition (services, volumes, networks, ports). |
| `Caddyfile` | Reverse proxy template; set `JCLOUD_DOMAIN` / `JCLOUD_AUTH_DOMAIN`. |
| `my-jcloud/config.toml` | Optional my-jcloud config (matches defaults). |
| `authelia/config/configuration.yml` | Authelia server config (secrets, sessions, ACL rules). |
| `authelia/config/users_database.yml` | Authelia users + Argon2id password hashes. |
| `authelia_rules.yml` | Standalone reference copy of the access-control rules (also embedded in `configuration.yml`). |

## Quickstart

```sh
# 1. Set your domains in compose.yml (JCLOUD_DOMAIN / JCLOUD_AUTH_DOMAIN)
#    and point DNS for both hostnames at this machine.

# 2. Generate secrets (paste into configuration.yml):
openssl rand -hex 32   # identity_validation.reset_password.jwt_secret
openssl rand -hex 32   # session.secret
openssl rand -hex 32   # storage.encryption_key (min 20 chars)

# 3. Set the admin password hash in users_database.yml:
cargo run --example hash_password -- 'your password'

# 4. Build and start (from this directory):
podman compose up -d --build

# 5. Check logs and the site:
podman compose logs -f my-jcloud
curl -fsS https://cloud.example.com/status.php
```

Rootless Podman note: publishing ports 80/443 requires
`sudo sysctl net.ipv4.ip_unprivileged_port_start=0`, or run the stack
rootful, or republish Caddy on 8080/8443 behind an existing proxy.

## Traffic flows

1. **Browser → web UI** (`https://cloud.example.com/...`): Caddy calls
   Authelia's `forward_auth`; unauthenticated users are redirected to the
   portal (`auth.cloud.example.com`), log in with password + TOTP, and are
   sent back with a session cookie. Authenticated requests carry
   `Remote-User` / `Remote-Groups` / `Remote-Email` / `Remote-Name`, which
   my-jcloud trusts (`auth.proxy_mode = true`). The `jcloud-admins` group
   gates `/admin` (2FA required).
2. **Nextcloud Desktop/Mobile clients** (`/remote.php`, `/ocs`,
   `/status.php`, `/index.php/login/v2`): Caddy bypasses Authelia; clients
   authenticate with per-device app passwords obtained via Nextcloud Login
   Flow v2 (the browser still goes through the SSO-protected portal to
   approve the login).
3. **rsync over SSH** (port 2222, direct to my-jcloud): public-key auth
   against keys registered in the web UI; only `rsync --server` runs, jailed
   to the user's files root.

## Data layout

- `jcloud_data` volume → `/data`: SQLite DB, user files, SSH host key,
  user archives.
- `authelia_data` volume → `/data`: Authelia session/2FA state database.
- `caddy_data` / `caddy_config` volumes: ACME certificates and Caddy state.