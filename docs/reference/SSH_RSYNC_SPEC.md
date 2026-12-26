# Rsync-over-SSH Architecture & Security Specification

> **Status:** REFERENCE · edit in place, keep in sync with code.
> **Authoritative for:** rsync-over-SSH server behavior, jail rules, host keys.
> **Last verified:** 2026-12-26 · commit `388b3e1` (main; docs-audit sync —
> §1 step 7 and §4 rewritten to match the Drop-based re-index in
> `src/ssh_rsync/mod.rs`).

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
  7. On SSH-channel teardown: update `used_bytes` & re-index `files_metadata`
     for `alice` (background task; independent of the transfer's exit status)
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
	• Standard rsync --server invocations pass `.` followed by the remote path as the final positional argument (push: the destination; pull with `--sender`: the source). The last positional argument is always the server-side path, so that is what gets rewritten.
	• The requested remote path is resolved relative to /data/users/<username>/files/ before the child is spawned:
		- `~` and `~/...` address the files root (left unrewritten, `sh` would expand `~` to the server process's $HOME — outside the jail).
		- A leading `files` component aliases the files root, so `/`, `/files/`, and `/files/<x>` address `<root>` and `<root>/<x>` (the Nextcloud-style layout form users reach for). A literal `files` subdirectory stays reachable one level deeper (`/files/files/<x>`).
		- Paths already absolute under the jail are accepted as-is.
	• Canonicalize lexically and verify the resolved path starts with /data/users/<username>/files/ (`..` pops that exceed the root are rejected with a channel failure, preventing ../ directory traversal into other users' directories or /data/db/).
	• Trailing slashes are preserved: rsync distinguishes `dir` (the directory itself) from `dir/` (its contents) and that rule applies on the remote side.
	• The spawned rsync also runs with its cwd set to the files root — defense in depth beneath the rewrite.
	• Pass --safe-links (or --munge-links) to the spawned rsync server process so symlinks uploaded by a user cannot escape their jail directory.

## 4. Quota Enforcement & Post-Sync Reconciliation

• Pre-Check: If `user.quota_bytes >= 0` and `user.used_bytes >= user.quota_bytes`, reject push transfers (`!argv.contains("--sender")`) immediately before spawning rsync (`src/ssh_rsync/mod.rs`).
• Key-use tracking: `ssh_keys.last_used_at` is refreshed at SSH public-key **authentication**, not on transfer exit (`src/ssh_rsync/mod.rs::authenticate`).
• Post-Sync Reconciliation (`impl Drop for RsyncHandler`): when the SSH connection that bridged an `rsync --server` channel goes away — **regardless of the transfer's exit status** — a background Tokio task re-indexes the user:
	1. Snapshot the user's public shares (the prune below cascade-deletes them with the old index rows even though rsync left the files themselves in place).
	2. Prune all `files_metadata` rows for the user (rsync may have deleted files on disk).
	3. Rebuild the index via `webdav::storage::sync_tree` (ETags, sizes, mtimes), restore the share snapshot, and recompute `used_bytes` (quota).
	Only connections that actually bridged an rsync channel are marked dirty; an auth-only connection or port scan costs nothing. Documented tradeoff (in the code): out-of-band disk drift heals after a real rsync or a manual `POST /admin/reindex`, not on every connection.
• Connected Nextcloud desktop/mobile clients detect the new root folder ETag on their next `PROPFIND` poll and sync the rsynced changes automatically.
