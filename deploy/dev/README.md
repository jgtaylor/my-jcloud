# Dev / Testing Pod (Caddy + Authelia + my-jcloud)

A local, pod-based stack for testing the full deployment experience —
SSO login, `forward_auth`, Login Flow v2, and rsync-over-SSH — without
DNS records, `/etc/hosts` edits, or privileged ports. Production uses
`../compose.yml` (separate containers, Docker Compose); **this stack is
dev/test only** and production data is never touched.

All three services run in **one Podman pod** (shared network
namespace), so Caddy reaches my-jcloud and Authelia on loopback —
no internal DNS. This uses the `podman-compose` python tool
(`x-podman: in_pod`); `podman compose` (Docker Compose) cannot create
pods.

| Service | Address |
| --- | --- |
| Web UI | `https://jcloud.localhost:8443` |
| Authelia portal | `https://auth.jcloud.localhost:8443` |
| rsync-over-SSH | `ssh -p 2222 <user>@127.0.0.1` |

`*.localhost` resolves to 127.0.0.1 in browsers, and TLS is Caddy's
internal CA (`tls internal`). Untrusted until you install the CA once
(see below); use the `jcloud.localhost` / `auth.jcloud.localhost`
hostnames — bare `localhost` redirects there. Host ports are 8443 and
2222 only; Authelia publishes no host port.

## Quickstart

```sh
sh deploy/dev/pod.sh up     # builds + starts all three in one pod
sh deploy/dev/pod.sh down   # stops/removes the pod (volumes persist)
sh deploy/dev/pod.sh logs   # follow pod logs
```

`pod.sh` runs `setup.sh` first if the Authelia config is unrendered,
and wraps `podman-compose` with the flags a real shared-netns pod
needs (named infra container; host ports published on the pod).
Direct `podman-compose` calls need the same treatment —
`--pod-args=--infra-name=jcloud-dev-infra --publish 8443:443
--publish 2222:2222` and an absolute `-f` path (podman-compose
changes into the compose file's directory before re-opening it).

Then:

1. Install Caddy's local root CA once (below) — without it the browser
   reports `SSL_ERROR_INTERNAL_ERROR_ALERT` / `SEC_ERROR_UNKNOWN_ISSUER`
   on first contact. Then open `https://jcloud.localhost:8443` →
   redirected to the Authelia portal. Log in as `admin` / `changeme`.
2. On first login Authelia requires TOTP setup: the one-time secret is
   written to the container's `/config/notification.txt`:
   `podman exec jcloud-dev-authelia cat /config/notification.txt`
3. Stop with `sh deploy/dev/pod.sh down`
   (data volumes persist; `podman volume rm jcloud_dev_data
   authelia_dev_data caddy_dev_data caddy_dev_config` to wipe).

## Files

| File | Purpose |
| --- | --- |
| `compose.yml` | Pod definition (all services in one pod), dev volumes, ports 8443/2222. |
| `Caddyfile` | `*.localhost` vhosts, `tls internal`, loopback backends. |
| `authelia/config/configuration.yml.tmpl` | Authelia config template (`*.localhost`, port 8443). |
| `authelia/config/users_database.yml` | Dev-only users — `admin` / `changeme`, group `jcloud-admins`. |
| `authelia/config/configuration.yml` | **Generated** by `setup.sh` (gitignored) — holds secrets. |
| `.secrets.env` | **Generated** by `setup.sh` (gitignored). |
| `my-jcloud/config.toml` | Dev app config; `external_url` includes `:8443`. |

## Acceptance checklist

- [ ] `curl -k -fsS https://jcloud.localhost:8443/status.php` → `200`
      (client endpoint bypasses Authelia).
- [ ] Browser login with password + TOTP; subsequent pages carry
      `Remote-User` (web UI works; `/admin` accessible as `admin`).
- [ ] A non-admin user is denied `/admin`.
- [ ] Nextcloud Login Flow v2 (`/index.php/login/v2`): approve in the
      browser and receive an app password that authenticates against
      `/remote.php/dav/`.
- [ ] `ssh -p 2222` with a key registered in the web UI serves
      `rsync --server`; the pod's my-jcloud `healthcheck` reports
      healthy (`podman ps`).
- [ ] `down` + `up` preserves users/files (named volumes).

## Trusting Caddy's local CA (one-time)

Caddy's `tls internal` issues certificates from its own local root
(`Caddy Local Authority`). Browsers distrust it until installed;
without trust, any `*.localhost` URL fails with `SSL_ERROR_INTERNAL_ERROR_ALERT`
(Firefox) or `SEC_ERROR_UNKNOWN_ISSUER`.

```sh
podman exec jcloud-dev-caddy cat /data/caddy/pki/authorities/local/root.crt > /tmp/caddy-local-root.crt
```

- **Firefox:** Settings → Privacy & Security → Certificates → View
  Certificates → Authorities → Import → check "Trust this CA to identify
  websites".
- **Chromium / Chrome:** OS store only. Debian/Ubuntu:
  `sudo cp /tmp/caddy-local-root.crt /usr/local/share/ca-certificates/caddy-local-root.crt
  && sudo update-ca-certificates` (system browsers pick it up; snap
  Chromium needs the snap's own store or the `system-chromium` layout).
- The root is persisted in the `caddy_dev_data` volume, so install it
  once; it changes only if you wipe that volume.

## Notes

- The first `up --build` compiles the Rust binary (a few minutes);
  dependency layers are cached by the stub-sources layer in the
  [Containerfile](../../Containerfile).
- Use `podman pod ps` / `podman logs <container>` for pod/container
  state; the pod is named `pod_jcloud-dev`.
- To run only the proxy tier while developing Rust natively, stop the
  `my-jcloud` service and point Caddy at the host — not wired up;
  decide after the full pod works.
