# Audit — Guides & Documentation Drift

> **Status:** REVIEW — frozen snapshot (2026-12-23). Do not edit;
> fixes are tracked in `docs/STATUS.md` and `docs/planning/`.

**Date:** 2026-12-23 · **Scope:** `README.md` (114 ln), `AGENTS.md` (40 ln),
`docs/README.md` (77 ln), `docs/STATUS.md` (99 ln), all 7 `docs/reference/*`,
all 3 `docs/planning/*`, `deploy/README.md` (94 ln), `deploy/dev/README.md`,
`scripts/run-test-env.sh` (85 ln), `healthcheck.sh` (13 ln),
`debian/README.Debian` (67 ln), `Containerfile` (79 ln)
**Method:** Read every in-scope file; verified commands, config keys, env vars
and claimed file paths against `src/config/mod.rs`, `src/main.rs`,
`src/db/mod.rs`, `Cargo.toml`, `debian/*`, `deploy/compose.yml` and the
`deploy/Caddyfile`; ran `cargo test -p my-jcloud` (81 passed) and
`cargo test -p jcloud-media` (22 passed) = **103 workspace total**; checked
git state (`git status`, `git log origin/main..main` = 6 commits ahead,
`git ls-files debian/`, `git log -- deploy/dev`); link-checked every
relative Markdown link in the in-scope files (0 broken); grepped for
TODO/FIXME (none in user-facing guides). Read-only audit; no source or doc
edits.

## Verdict

The documentation set is unusually good for its size: the README
configuration table matches `src/config/mod.rs` defaults key-for-key
(`proxy_mode=false`, `auto_create_users=true`, `default_quota_gb=25`,
`admin_group="jcloud-admins"`, auto-generated session secret), the
`MYJCLOUD_*`/`__` env-override scheme, the `--config` / `/config/config.toml`
precedence chain, the Debian layout, the compose healthcheck wiring and the
dev-pod stack all verify against the code, and no relative Markdown link is
broken. The worst problems are **state drift, not content drift**: `docs/STATUS.md`
still describes the security-fix and dev-pod work as *uncommitted* in five
places when the tree is clean at `7c200cc` (6 commits ahead of origin, work
committed in `c255f5a`/`ca46b12`), and `AGENTS.md` — the file agents follow
first — sends them to a nonexistent `src/admin/` module while omitting the
`web/` module that actually exists. A cluster of smaller but real drift items
follows: a README dev command that fails on a fresh checkout (`--config
config.toml` with no root `config.toml`), a quick start whose default
`data_dir=/data` is an unstated prerequisite, `MEDIA_CRATE.md` claiming 95
workspace tests when the suite is 103, `run-test-env.sh`/`TESTING_CHECKLISTS.md`
describing a "release build (opt-level 3)" that is actually the dev profile at
opt-level 2, and a stale `docs/README.md` layout tree.

## What's genuinely good

- **Config authority is consistent.** `README.md:78-84`,
  `debian/config.toml`, `deploy/my-jcloud/config.toml` and
  `docs/reference/CONFIG_AND_PODMAN.md` all agree with `src/config/mod.rs`
  defaults and with each other on every `[server]`/`[auth]`/`[ssh_rsync]`/
  `[retention]` key and default value.
- **The `--config` / `/config/config.toml` / `MYJCLOUD_*` precedence chain**
  documented in `README.md:75-76`, `Containerfile:74-77`,
  `debian/README.Debian:45-48` and `CONFIG_AND_PODMAN.md` matches
  `AppConfig::load()` (`src/config/mod.rs:141-172`) exactly, including the
  "explicit path missing is an error, implicit `/config` fallback is not"
  behavior.
- **Deployment docs hold up.** `deploy/README.md` quickstart commands
  (`openssl rand`, `cargo run --example hash_password`, `podman compose up
  -d --build`, `curl …/status.php`) all exist and match `compose.yml`,
  `Caddyfile`, `examples/hash_password.rs` and the `/status.php` route
  (`src/api/status.rs`). The rootless-port note is accurate.
- **Debian packaging docs match the package.** `README.Debian` layout,
  conffile behavior, `StateDirectory=`, purge semantics and the
  `sudo -u my-jcloud` manual-start command all match `debian/postinst`,
  `postrm`, `my-jcloud.service`, `install`, `rules` and `changelog`
  (0.1.0-1, `/usr/bin/my-jcloud`).
- **Link hygiene is perfect**: every relative Markdown link in the
  in-scope files resolves; no TODO/FIXME placeholders in user-facing docs.
- **The four public `jcloud-media` items** claimed in `AGENTS.md:19`
  (`MetaEntry`, `media_kind`, `gather`, `cover_art`) are exactly the crate's
  public surface (`crates/jcloud-media/src/lib.rs`).

## Findings

## Critical / High

### 1. 🔴 `docs/STATUS.md` describes committed work as uncommitted (5 places)

`docs/STATUS.md:6` ("Last verified: 2026-12-22 · **uncommitted** on `main`
(`415c507`)"), `:43` ("All fixed 2026-12-23 (**uncommitted**)"), `:51`
("Uncommitted; see §2.6y"), `:68` ("103/103 green on `main` **+ uncommitted**
security fixes"), `:77-80` ("**Uncommitted local work:** Trixie→dev-pod stack
(`deploy/dev/`, …) and the §2.6y media audit fixes — both … awaiting user
commit decision"), `:95` ("all fixed (2026-12-23, **uncommitted** — see …)").

Actual state (verified): `git status` shows a clean tree at `7c200cc`
(only untracked `docs/reviews/*` from today's sibling audits); the security
fixes are committed as `c255f5a` ("security: fix all 7 critical/high
findings"), the media rework and `deploy/dev/` as `ca46b12`, and `main` is
**6 commits ahead of `origin/main`**. `415c507` (the cited "uncommitted"
base) is itself committed and is an *ancestor* of HEAD, 7 commits back.
`docs/planning/SECURITY_TRIAGE.md:7` carries the same stale claim ("Tree:
`ca46b12` + security fixes (uncommitted)"). Risk: an agent or newcomer
reading STATUS.md will believe there is dirty state to preserve/commit, may
re-do or revert committed work, and will mis-estimate what "push origin
main" (`STATUS.md:40`) covers. Corroborates the sibling DOC-AMBIGUITY
audit's finding, independently re-verified here.

**Fix:** Rewrite `STATUS.md` wholesale per its own ownership rule: update
the header to `Last verified: 2026-12-23 · commit 7c200cc (main, clean tree,
6 commits ahead of origin)`, drop every "uncommitted" qualifier (the fixes
landed in `c255f5a`/`ca46b12`), restate the open item as "push the 6
local commits", and correct `SECURITY_TRIAGE.md:7` to cite the committed
tree.

### 2. 🔴 `AGENTS.md:18` module map points at a nonexistent `src/admin/` and omits `src/web/`

`AGENTS.md:18`: "Keep modules cleanly separated under `src/`: `api/`,
`webdav/`, `admin/`, `auth/`, `db/`, `ssh_rsync/`, `config/`." Actual
`src/` tree (verified): `api/`, `auth/`, `config/`, `db/`, `ssh_rsync/`,
`web/`, `webdav/`, plus `lib.rs`/`main.rs`/`error.rs`. There is no
`src/admin/` — admin functionality lives in `src/web/admin.rs` (with
`src/web/files.rs`, `login.rs`, `settings.rs`, `share.rs`, `trashbin.rs`,
`mod.rs`). Risk: `AGENTS.md` is the first file an agent reads; placing new
admin endpoints "under `src/admin/`" creates a module the rest of the code
(base.html nav, `main.rs` routing) doesn't expect, and the missing `web/`
entry hides where every UI endpoint actually lives. Corroborates the sibling
DOC-AMBIGUITY finding (`src/admin/` vs `src/web/admin.rs`), independently
re-verified.

**Fix:** Replace line 18 with the real module list: `api/`, `auth/`,
`config/`, `db/`, `ssh_rsync/`, `web/` (admin UI at `web/admin.rs`),
`webdav/`.

## Medium

### 3. 🟡 `README.md:100` dev command fails on a fresh checkout

`README.md:98-101`: `cargo run -- --config config.toml` — but no
`config.toml` exists at the repo root (verified: `ls config.toml` → not
found; no `example.toml` either). `AppConfig::load()` (`src/config/mod.rs:155-163`)
turns an explicitly requested missing file into a hard error
(`config file not found: config.toml`), so the documented command exits
before serving. The README never says which `config.toml` it means
(`deploy/my-jcloud/config.toml` is the only in-tree candidate, and it's
written for the container's `/data` layout).

**Fix:** Either commit a root `example.toml`/`config.toml` and reference
it, or change the line to `cargo run -- --config deploy/my-jcloud/config.toml`
or simply `cargo run` (defaults, per the Quick start above).

### 4. 🟡 `README.md:64-68` Quick start assumes a writable `/data`

`cargo run` with no config uses the built-in default
`data_dir = "/data"` (`src/config/mod.rs:49`), and `ensure_data_dirs()`
(`:176-186`) must `create_dir_all` it before the server binds. On any dev
host where `/` isn't root-writable (verified on this one: `/data` does not
exist), plain `cargo run` fails at startup with a permission error — the
Quick start presents it as working out of the box. `scripts/run-test-env.sh`
solves this by exporting `MYJCLOUD_SERVER__DATA_DIR`, but the README never
mentions that prerequisite.

**Fix:** Add one line to the Quick start: set `MYJCLOUD_SERVER__DATA_DIR`
(or pass `--config`) if `/data` isn't writable, or point at
`scripts/run-test-env.sh`.

### 5. 🟡 `docs/reference/MEDIA_CRATE.md:44,184` test-count drift: 95 vs actual 103

`MEDIA_CRATE.md:44` "(95 workspace total)" and `:184`
`cargo test --workspace # 95 total (22 + 73)`. Verified by running the
suite: `cargo test -p my-jcloud` = 81 passed, `cargo test -p jcloud-media`
= 22 passed → **103 workspace total (22 + 81)**. `README.md:99` and
`docs/STATUS.md:68` already say 103, so the reference doc contradicts both
the code and the other guides. Its header (`:5`) also still reads "Last
verified: 2026-12-22 · uncommitted on `main` (`415c507`)" — both halves
stale (see finding 1). Corroborates the sibling audit's 103-vs-95 drift
note; re-verified by execution here.

**Fix:** Update `:44` and `:184` to `103 total (22 + 81)` and bump the
"Last verified" stamp (2026-12-23 · `7c200cc`) in the same commit, per the
`docs/README.md:64-66` rule.

### 6. 🟡 `scripts/run-test-env.sh:19-21` + `TESTING_CHECKLISTS.md` describe a release build that isn't run

`run-test-env.sh:19-20`: "The server runs as a **release build (opt-level
3, no debug assertions)**" and `:33-34` repeat it, but the script's final
line is plain `cargo run` (`:85`) — the **dev** profile, which
`Cargo.toml:33-38` sets to `opt-level = 2` *with* debug assertions on.
`docs/reference/TESTING_CHECKLISTS.md:34` repeats the "release build"
claim. Risk: performance numbers from test rounds (e.g. the 111.8 s
100k-file stress result quoted in `STATUS.md:81-83`) are attributed to a
build configuration the script doesn't actually produce, and anyone
"fixing" the script to match the comment would change benchmark behavior.

**Fix:** Correct the comment (and `TESTING_CHECKLISTS.md`) to describe the
dev profile at opt-level 2 — or change the script to
`cargo run --release` if a release build is what the docs intend.

### 7. 🟡 `docs/README.md:10-33` layout tree is stale

The `docs/` tree omits `planning/SECURITY_TRIAGE.md` (exists; referenced by
`STATUS.md:47`), lists `reviews/` with only 2 of the 5 entries now present
(`Muse-Glimmer-SEC-ARCH-REVIEW.md`, `JCLOUD-MEDIA-AUDIT-2026-12-22.md`,
plus today's three sibling audits and this one), and omits `assets/`
(`docs/assets/irl-tests/`, linked from `history/IRL_TESTS.md`). Risk: the
"one entry point" index under-reports where things live, and the ownership
rule ("never renumber, never duplicate prose") depends on the index being
trustworthy.

**Fix:** Add `SECURITY_TRIAGE.md` to the planning/ listing, add `assets/`,
and either list all reviews or mark the reviews/ subtree as illustrative
("…one entry per audit; see the directory").

## Low

### 8. ⚪ `Containerfile:75` points at a moved doc path

Comment references `docs/CONFIG_AND_PODMAN.md`; the file lives at
`docs/reference/CONFIG_AND_PODMAN.md` (moved in `a93ee6f`). Only a comment,
so no build impact, but it's the exact kind of stale path the link check
would catch in Markdown.

**Fix:** Change to `docs/reference/CONFIG_AND_PODMAN.md`.

### 9. ⚪ `AGENTS.md` bracketed citations dangle

Lines 23-39 carry source-style references (`[1.2.1, 2.4.1]`, `[3.6.2]`, …)
with no bibliography or target document anywhere in the repo — an agent
cannot resolve them, and they read as if they cite in-repo sections that
don't exist.

**Fix:** Either drop the brackets or state what they refer to (e.g. a
`docs/history/` or external source list) in one sentence.

### 10. ⚪ `AGENTS.md:31` "figment *or* config crate" is ambiguous

Line 31 says configuration uses "`figment` or `config` crate"; line 33 and
`Cargo.toml:102` show only `figment` `0.10.19` (no `config` dependency).
"Or" invites an agent to add the wrong one.

**Fix:** Say "`figment` `0.10.19` (`config.toml` + `MYJCLOUD_*` env
overrides)" and delete the "or `config`" alternative.

## Hand-off (proposed triage items — new stable IDs, no renumbering)

For `docs/planning/FEATURE_TRIAGE.md` (next free IDs; existing M/D/V series
untouched — highest seen: M9, D25, V1):

- [P0] **GD1** — Rewrite `docs/STATUS.md` (and `SECURITY_TRIAGE.md:7`) to
  the committed state: clean tree at `7c200cc`, 6 commits ahead of origin,
  security/media/dev-pod work committed in `c255f5a`/`ca46b12`; remove all
  five "uncommitted" claims.
- [P0] **GD2** — Fix `AGENTS.md:18` module map (`web/` replaces `admin/`;
  note `web/admin.rs`).
- [P1] **GD3** — Fix `README.md:100` (`--config config.toml` → a file that
  exists) and add the `/data`-writability prerequisite to the Quick start.
- [P1] **GD4** — Sync `MEDIA_CRATE.md` test counts (95 → 103, 73 → 81) and
  bump its "Last verified" stamp (2026-12-23 · `7c200cc`).
- [P1] **GD5** — Correct `run-test-env.sh:19-21` / `TESTING_CHECKLISTS.md`
  "release build (opt-level 3)" to the actual dev profile (opt-level 2) or
  switch the script to `cargo run --release`.
- [P1] **GD6** — Refresh the `docs/README.md` layout tree (SECURITY_TRIAGE,
  assets/, reviews/ policy note).
- [P2] **GD7** — Fix `Containerfile:75` doc path; drop or explain
  `AGENTS.md` bracketed citations; disambiguate "figment or config".

`docs/STATUS.md` deltas: after GD1 lands, STATUS should record this audit
as a new frozen review entry (immutable snapshot rule, `docs/README.md:62-63`)
and move its "Last verified" header to the fixing commit.
