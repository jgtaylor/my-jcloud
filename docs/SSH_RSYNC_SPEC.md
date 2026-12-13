# Rsync-over-SSH Architecture & Security Specification

## 1. Execution Flow
`my-jcloud` runs an embedded SSH2 server using `russh` on port `2222` inside the main Tokio runtime. It does **not** run OpenSSH (`sshd`) or require system UNIX user accounts (`/etc/passwd`) for each cloud user.

```text
[Client: rsync -avz -e "ssh -p 2222" ./local/ alice@cloud.example.com:/]
       │
       ▼ (TCP Port 2222)
[russh Server in my-jcloud]

  1. Look up `alice` in SQLite `users` (verify status == 'active')
  2. Verify SSH public key against `ssh_keys` table
  3. Intercept `exec_request` channel payload (e.g., `rsync --server -vlogDtprze.iLsfxCIvu . /`)
  4. Validate & sanitize arguments; rewrite target path to `/data/users/alice/files/`
  5. Spawn `tokio::process::Command::new("rsync")` as container UID 1000
  6. Bridge SSH Channel <-> Child Process `stdin` / `stdout` / `stderr`
  7. On exit code 0: update `used_bytes` & re-index `files_metadata` for `alice`
```

## 2. Host Key Persistence

• On startup, my-jcloud checks for /data/ssh_host_ed25519_key.
• If missing, it generates a new Ed25519 keypair via russh::keys::PrivateKey::random and writes it to /data/ssh_host_ed25519_key (mode 0600) so clients do not see MITM host-key warnings across Podman container restarts.

## 3. Command Validation & Path Jailing (Critical Security)

Because all users share the single container UID (1000), my-jcloud acts as a strict command gatekeeper before spawning rsync:
1. Deny Interactive Shells & Port Forwarding: Reject shell_request, pty_request, tcpip_forward, and direct_tcpip in russh::server::Handler. Only exec_request is allowed.
2. Strict Command Parsing:
	• Parse the incoming command string using shell-words splitting.
	• Verify argv[0] == "rsync" and argv[1] == "--server". Reject any other binary.
	• Reject dangerous flags if passed by a malicious client (e.g., --daemon, --config, --rsh, -e, --rsync-path, --temp-dir pointing outside user space).
3. Path Rewriting & Traversal Protection:
	• Standard rsync --server passes . followed by the remote path as the final argument(s).
	• Resolve the requested remote path relative to /data/users/<username>/files/.
	• Canonicalize and verify the resolved path starts with /data/users/<username>/files/ (preventing ../ directory traversal into other users' directories or /data/db/).
	• Pass --safe-links (or --munge-links) to the spawned rsync server process so symlinks uploaded by a user cannot escape their jail directory.

## 4. Quota Enforcement & Post-Sync Reconciliation

• Pre-Check: If user.quota_bytes >= 0 and user.used_bytes >= user.quota_bytes, reject push transfers (!argv.contains("--sender")) immediately before spawning rsync.
• Post-Sync Hook: When rsync exits with status 0 after a write/push operation:
	1. Update ssh_keys.last_used_at in SQLite.
	2. Trigger storage::indexer::reconcile_user_files(user_id) in a background Tokio task.
	3. The indexer walks /data/users/<username>/files/, computes updated ETags and used_bytes, inserts/updates files_metadata rows, and deletes rows for removed files.
	4. Connected Nextcloud desktop/mobile clients detect the new root folder ETag on their next `PROPFIND` poll and sync the rsynced changes automatically.
