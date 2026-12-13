# Configuration & Podman Deployment

## 1. Container & Reverse Proxy Versions
- **Builder Image:** `docker.io/library/rust:1.99-slim-bookworm`
- **Runtime Image:** `docker.io/library/debian:bookworm-slim` (includes `rsync`, `ca-certificates`, `sqlite3`, `zstd`)
- **Caddy:** `docker.io/library/caddy:2-alpine` (uses native `forward_auth` directive)
- **Authelia:** `ghcr.io/authelia/authelia:4.39.28`

## 2. Configuration Precedence
Settings are loaded via `figment` in the following order (later overrides earlier):
1. Built-in defaults
2. Configuration file (`/config/config.toml` or path via `--config`)
3. Environment variables prefixed with `MYJCLOUD_` (double underscore `__` for nested keys)

### Example `config.toml`

```toml
[server]
bind_address = "0.0.0.0"
port = 8080
external_url = "https://example.com"
data_dir = "/data"

[auth]
# Trust Remote-User / Remote-Email / Remote-Groups from Caddy + Authelia
proxy_mode = true
auto_create_users = true
default_quota_gb = 25
admin_group = "jcloud-admins"

[ssh_rsync]
enabled = true
bind_address = "0.0.0.0"
port = 2222
host_key_path = "/data/ssh_host_ed25519_key"

[retention]
default_archive_days = 90
```

### Equivalent Environment Variables
- `MYJCLOUD_SERVER__EXTERNAL_URL=https://example.com`
- `MYJCLOUD_AUTH__PROXY_MODE=true`
- `MYJCLOUD_AUTH__DEFAULT_QUOTA_GB=50`
- `MYJCLOUD_SSH_RSYNC__ENABLED=true`

## 3. Podman Deployment (`Containerfile` & Quadlet)
- **Containerfile:** Multi-stage build compiling a release binary (`cargo build --release`) and copying it into `debian:bookworm-slim` (with `rsync` and `ca-certificates` installed). Runs as non-root UID `1000`.
- **Volume Mounts:**
  - `/data:/data:Z` (Persistent SQLite DB, user files, SSH host key, archives)
  - `/config/config.toml:/config/config.toml:ro,Z` (Optional config file)
- **Ports:**
  - `8080/tcp` (HTTP/WebDAV for Caddy reverse proxy)
  - `2222/tcp` (Rsync-over-SSH)

