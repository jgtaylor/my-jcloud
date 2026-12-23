# Doc-ambiguity audit — my-jcloud

> **Status:** REVIEW — frozen snapshot (2026-12-23). Do not edit;
> fixes are tracked in `docs/STATUS.md` and `docs/planning/`.

**Date:** 2026-12-23 · **Scope:** `README.md`, `AGENTS.md`, `docs/` (index,
`STATUS.md`, 7 reference docs, 3 planning docs, history excerpts, 4 frozen
reviews), `templates/base.html`, `scripts/run-test-env.sh`,
`healthcheck.sh`, `Containerfile`, `deploy/`, `debian/`
**Method:** Read every in-scope file line-by-line; ran `cargo check
--workspace` (clean, warm) and `cargo test --workspace -- --list` (103
tests); cross-checked dependency pins against `Cargo.lock`; counted test
attributes; listed the actual `src/` tree; repo-wide greps for
`hx-alpine-compat`, stale doc paths, and triage ID ranges; `git log` /
`git status` / `git ls-files` / `git show` to verify commit state and doc
stamps. Full test suite, clippy, `cargo fmt`, and live-server runs were NOT
performed.

## Verdict

The documentation is unusually well maintained for a repo this size — every
dependency pin, the seven cited `web_ui` test names, the `proxy_mode`
default, the auth model, and the whole Debian packaging cross-check against
the tree and come back accurate. The failures are concentrated in
*state claims* and *instruction files*, not in descriptions of behaviour:
`docs/STATUS.md` and `SECURITY_TRIAGE.md` describe committed work as
"uncommitted / awaiting user commit decision" while HEAD is `7c200cc` with
6 unpushed commits; `AGENTS.md`'s module list names a `src/admin/` that does
not exist while omitting `src/web/`, the largest module group; the workspace
test count is split 103 vs 95 across reference docs; and "Last verified"
stamps violate the project's own bump rule. None of these change runtime
behaviour — every finding is doc-side — but together they make the docs
unreliable as an agent's source of truth until the state claims are
re-synced.

## What's genuinely good

- Every dependency pin in `AGENTS.md` matches `Cargo.lock` exactly
  (actix-web 4.23.0, tokio 1.54.2, sqlx 0.9.1, russh 0.65.4, argon2 0.6.0,
  figment 0.10.19, askama 0.16.1).
- All seven `web_ui` test names cited by `TESTING_CHECKLISTS.md` exist and
  run (`tests/web_ui.rs:469, 591, 735, 1924, 1971, 3488, 4216`).
- The `proxy_mode` default (`false`) is consistent across `README.md:80`,
  `CONFIG_AND_PODMAN.md`, `debian/config.toml:41`, and
  `src/config/mod.rs:83` — the pre-fix contradiction is fully resolved.
- The auth model (three channels; header → basic → cookie resolution order)
  is consistent across `README.md`, `CONFIG_AND_PODMAN.md` §2a,
  `ARCHITECTURE.md` §2, and `API_SPEC.md` §1.1.
- `API_SPEC.md`'s error-kind → status table matches `src/error.rs`
  (507 `InsufficientStorage`, etc.).
- `MEDIA_CRATE.md`'s module line counts are exact (133/73/502/755/525/437/408
  = 2,833).
- The docs reorg itself — index, ownership rules, frozen-review convention —
  is sound and self-consistent.
- The Debian packaging docs (`README.Debian`, `control`, `rules`,
  `config.toml`, `my-jcloud.service`, `changelog`) are mutually consistent
  and match the security-fix posture.

## Critical / High

### 1. 🔴 `docs/STATUS.md` describes committed work as "uncommitted" — the repo-state narrative has drifted from git — `docs/STATUS.md:6, 43, 68, 77–80`

The snapshot's central claim is that the security/media work is uncommitted
and awaiting a commit decision. Git says otherwise: HEAD is `7c200cc`
(2026-12-23); the security fixes are committed (`c255f5a`), the media rework
(`ca46b12`), the Debian packaging (`c4f8271`); `deploy/dev/` is tracked (9
files); the working tree is clean apart from two untracked 2026-12-23 review
files. `origin/main..HEAD` is 6 commits — the real pending action is the
push, which `:40` already sequences after V1/V2, not a commit.
`docs/planning/SECURITY_TRIAGE.md:7` repeats the error ("Tree: `ca46b12` +
security fixes (uncommitted)"). Risk: an operator or agent reading STATUS.md
will re-run a commit flow that has nothing to commit, distrust the tree
state, or sequence the push wrong; "`:68` 103/103 green on `main` +
uncommitted security fixes" conflates two states that no longer coexist.

**Fix:** rewrite the `:6` stamp and the `:43`, `:68`, `:77–80` bullets to
the committed reality — "HEAD `7c200cc`; security + media fixes committed
(`c255f5a`, `ca46b12`); 6 commits ahead of `origin/main`, push pending" —
and keep the `:40` push step as the only open gate. Mirror the correction
in `SECURITY_TRIAGE.md:7`.

### 2. 🔴 The agent-facing module list names a directory that does not exist and omits the largest one — `AGENTS.md:18`, `docs/reference/ARCHITECTURE.md:76–77`

`AGENTS.md:18` instructs: "Keep modules cleanly separated under `src/`:
`api/`, `webdav/`, `admin/`, `auth/`, `db/`, `ssh_rsync/`, `config/`." The
actual tree has no top-level `src/admin/` — the admin console lives at
`src/web/admin.rs` (`pub mod admin;` in `src/web/mod.rs:1`) — and
`src/web/`, the largest module group (`files.rs`, `admin.rs`, `login.rs`,
`settings.rs`, `share.rs`, `trashbin.rs`), is missing from the list.
`ARCHITECTURE.md:76–77` lists both `admin/` and `web/`, half-right. Risk:
this is the file an agent is told to follow; an agent told to place admin
code under `admin/` will create a stray top-level module or grep for a
directory that isn't there, and the missing `web/` entry hides where the
UI/files code actually lives.

**Fix:** replace the `AGENTS.md:18` list with the real one —
`api/, auth/, config/, db/, ssh_rsync/, web/, webdav/` — and note that the
admin console is `web/admin.rs`; align `ARCHITECTURE.md:76–77` (drop
`admin/`, keep `web/`).

## Medium

### 3. 🟡 The workspace test count is split 103 vs 95 across the doc set — `docs/reference/MEDIA_CRATE.md:44, 184`, `docs/history/PROJECT_STATUS.md:1063`

`cargo test --workspace -- --list` returns **103** (51 `#[test]` + 52
`#[actix_web::test]`; 22 in `jcloud-media`, 81 in app + integration).
`README.md:99` and `docs/STATUS.md:68` say 103 (correct).
`MEDIA_CRATE.md:184` still carries `# 95 total (22 + 73)` and `:44` says
"(95 workspace total)"; `PROJECT_STATUS.md:1063` says "95/95 green".
MEDIA_CRATE is a reference doc with an edit-in-place duty, so its stale
total is actionable; PROJECT_STATUS is an append-only log, where 95/95 is
acceptable history but should be superseded by a dated note. Risk: an agent
verifying "is the suite green?" gets two different pass bars depending on
which doc it reads first.

**Fix:** update `MEDIA_CRATE.md:44, 184` to 103 (22 + 81); append a dated
correction line to `PROJECT_STATUS.md` per the append-only rule (do not
rewrite `:1063`).

### 4. 🟡 "Last verified" stamps violate the project's own bump rule — `docs/reference/CONFIG_AND_PODMAN.md:5`, `docs/reference/MEDIA_CRATE.md:5`

`docs/README.md:64–66` requires reference docs to bump the stamp "in the
same commit as any content change." `CONFIG_AND_PODMAN.md` was
substantively changed by `2bc8228` (2026-12-23 — the proxy_mode
default-false guidance) but still reads "Last verified: 2026-12-21 · commit
`4318c63`". `MEDIA_CRATE.md:5` reads "2026-12-22 · uncommitted on `main`
(`415c507`)" — but `415c507` is a committed ancestor of the file's own last
change (`ca46b12`), so "uncommitted" is self-contradictory and both halves
are stale. Risk: an agent trusting the stamps concludes the proxy_mode
guidance predates the 2026-12-23 fixes and re-derives (or distrusts) it.

**Fix:** bump both stamps (date + current commit) in the same commit that
lands the related content fixes, per `docs/README.md:64–66`.

### 5. 🟡 `run-test-env.sh` claims a release build it does not run — `scripts/run-test-env.sh:19–20, 85`, `docs/reference/TESTING_CHECKLISTS.md:37, 52, 67`

The script comment (`:19–20`) says "The server runs as a release build
(opt-level 3, no debug assertions)"; the command at `:85` is `cargo run` —
the dev profile, which `Cargo.toml [profile.dev]` sets to `opt-level = 2`
with debug assertions on. `TESTING_CHECKLISTS.md:37` and `:67` repeat
"release build", and the "by hand" equivalent at `:52` uses
`cargo run --release`, which is not equivalent to the script (different
profile, no log tee, no `MYJCLOUD_*` exports, no port-holder handling).
Risk: perf or timing observations attributed to "the release build" are
actually dev-profile numbers, and the two reproduction routes produce
different binaries.

**Fix:** either change `:85` to `cargo run --release` (matching the comment
and the checklist) or correct the comment + `TESTING_CHECKLISTS.md:37, 67`
to "dev profile, `opt-level = 2` (`Cargo.toml [profile.dev]`)" and mark
`:52` explicitly as a different build.

### 6. 🟡 The "three independent auth channels" list is broken by an unnumbered paragraph — `README.md:23–49`

The ordered list (1. reverse-proxy SSO, 2. local login, 3. app passwords)
is interrupted at `:42–48` by an unindented "**Admin Console user
management**" paragraph between items 2 and 3. Markdown renders "3." as a
new list, so the reader cannot tell whether Admin Console is a fourth
channel, a sub-point of #2, or an aside — and the "three channels" claim
(`:24`) now sits beside four described mechanisms. This is the README's
core auth model; the ambiguity costs the most exactly here.

**Fix:** either indent the Admin Console paragraph as a sub-bullet of item
2, or move it after the list under its own heading; keep the stated count
consistent with the described mechanisms.

### 7. 🟡 The shipped Podman config claims to match defaults but does not — `deploy/my-jcloud/config.toml:8, 13`

The comment at `:8` says "All values below match the defaults; edit as
needed." Two values do not: `external_url = "https://cloud.example.com"`
(`:13`) against the built-in `http://localhost:8080`
(`src/config/mod.rs:48`), and `proxy_mode = true` under `[auth]` against
the built-in `false` (`src/config/mod.rs:83`). The three shipped configs
now diverge (deploy: proxy on + example URL; `debian/config.toml`: proxy
off + localhost URL; the `CONFIG_AND_PODMAN.md` example: proxy on +
`version`/`trashbin_retention_days` that neither ships), and no doc presents
a single default-vs-per-deployment matrix. Risk: an operator who trusts the
comment leaves a placeholder URL in share links or assumes proxy behaviour
is the default.

**Fix:** reword `:8` to state the file is tuned for the Caddy+Authelia
stack and point at `docs/reference/CONFIG_AND_PODMAN.md` for built-in
defaults; add a one-key-per-row default matrix there.

### 8. 🟡 `docs/README.md:55` declares ID ranges the canonical triage does not contain — `docs/README.md:55`, `docs/planning/FEATURE_TRIAGE.md`

The index declares item IDs "M1–M11, D1–D26, V1–V3". `FEATURE_TRIAGE.md` —
the one place acceptance criteria live (`docs/README.md:57–59`) — defines
D1–D25 only; **D26 exists nowhere as a triaged item**, only as forward
references (`MEDIA_CRATE.md:36, 119, 170, 174, 177, 204`: "the D26
roadmap", "D26 follow-up"). The V-labels collide too: `STATUS.md:40` and
the PROJECT_STATUS verification table use V1/V2/V3, while FEATURE_TRIAGE's
verification plan is numbered 1–3 and its "V1" tokens (`:14`, `:109`,
`:151`) mean the WebDAV chunking protocol version, not a verification item.
Risk: an agent asked to implement "D26" or "V3" finds no acceptance
criteria, and the two meanings of "V1" can be silently conflated.

**Fix:** define D26 (WASM / seek-based media-player seam) and the V1–V3
verification items in `FEATURE_TRIAGE.md` with acceptance criteria, or
correct the range at `docs/README.md:55`; rename the chunking-protocol "V1"
references to avoid the collision.

## Low

### 9. ⚪ `AGENTS.md:27` lists a frontend plugin that is not loaded and an ambiguous Tailwind mode — `AGENTS.md:27`, `templates/base.html:15, 197–198`

"`HTMX` `2.x` (with `hx-alpine-compat`)": the string `hx-alpine-compat`
occurs nowhere in the repo except this line — `base.html:197–198` load plain
`htmx.org@2.0.4` + `alpinejs@3.17.6`, no plugin. "Tailwind CSS `4.3.5`
(standalone CLI or CDN)" is ambiguous about which mode is real: the template
uses the CDN (`@tailwindcss/browser@4`, `:15`), and CLI pre-compile is a
deferred optimisation (`OPTIMIZATION_CANDIDATES.md` Tier 3). Risk: an agent
may add the compat plugin (or a CLI build step) because the instruction file
says it exists.

**Fix:** drop `hx-alpine-compat` (or actually load it), and state the
current mode: "Tailwind via CDN (`@tailwindcss/browser@4`); standalone CLI
pre-compile is a deferred candidate".

### 10. ⚪ `AGENTS.md:31` offers a configuration crate that is not a dependency — `AGENTS.md:31, 33`, `Cargo.toml`

"`figment` or `config` crate" — `Cargo.toml` depends on `figment` 0.10.19
only; there is no `config` crate, and `:33` already pins figment. The "or"
leaves the reader to guess which is authoritative.

**Fix:** say "`figment` (`config.toml` + `MYJCLOUD_*` env overrides)" and
delete the alternative.

### 11. ⚪ `Containerfile:75` points at a doc path that no longer exists — `Containerfile:75`

The comment references `docs/CONFIG_AND_PODMAN.md`; the file moved to
`docs/reference/CONFIG_AND_PODMAN.md` in the `a93ee6f` reorg.

**Fix:** update the path in the comment.

### 12. ⚪ The docs index tree is stale against the directory it indexes — `docs/README.md:10–33`

The tree shows `reviews/` with 2 files (there are 4 — the two 2026-12-23
audits are missing), `planning/` with 2 files (`SECURITY_TRIAGE.md` is
missing), and no `assets/` entry (although `docs/assets/irl-tests/
transfer-rate.png` exists and is linked from `history/IRL_TESTS.md`).

**Fix:** refresh the tree, or state explicitly that it is illustrative and
not exhaustive.

### 13. ⚪ `README.md:99` omits one integration suite from its own test comment — `README.md:99`

"103 tests: unit + integration (web, dav, ssh, auth)" — the count is
correct, but `tests/discovery.rs` is a fifth suite not in the list.

**Fix:** add `discovery` (or drop the parenthetical list).

### 14. ⚪ `SSH_RSYNC_SPEC.md:41` justifies `~` handling with a shell that is no longer in the path — `docs/reference/SSH_RSYNC_SPEC.md:41`, `docs/planning/SECURITY_TRIAGE.md` (item 6)

The spec says `~` is "left unrewritten, `sh` would expand `~` to the server
process's `$HOME`" — but the `sh -c` layer was removed (direct validated-argv
exec, SECURITY_TRIAGE item 6; `src/ssh_rsync/mod.rs` bridge). The behaviour
is right; the rationale describes a mechanism that no longer exists.

**Fix:** restate the rationale against the direct-argv path (`~` is resolved
server-side to the files root because no shell expansion occurs).

## Suggested fix order

1. STATUS / SECURITY_TRIAGE repo-state correction (#1) — cheapest, unblocks
   correct operator sequencing.
2. `AGENTS.md` module list + `ARCHITECTURE.md` (#2), then the `AGENTS.md`
   frontend/config lines (#9, #10) — one pass over the two instruction files.
3. Test-count sync (#3) + stamp bumps (#4) in the same commit, per the bump
   rule.
4. `run-test-env.sh` / checklist build-profile agreement (#5).
5. README auth list (#6) + config comment / default matrix (#7).
6. ID-range definitions (#8); then the Low items (#11–#14) opportunistically.

## Proposed triage (not applied)

New stable IDs for `docs/planning/FEATURE_TRIAGE.md` (proposed "Doc hygiene"
section; existing M/D/V IDs untouched — nothing renumbered):

- [P0] DOC1 — `docs/STATUS.md:6, 43, 68, 77–80` + `SECURITY_TRIAGE.md:7` —
  committed-vs-uncommitted repo-state correction (finding #1).
- [P0] DOC2 — `AGENTS.md:18` + `ARCHITECTURE.md:76–77` — real `src/` module
  list; admin = `web/admin.rs` (finding #2).
- [P1] DOC3 — `MEDIA_CRATE.md:44, 184` + dated `PROJECT_STATUS.md` note —
  103-test sync (finding #3).
- [P1] DOC4 — `CONFIG_AND_PODMAN.md:5` + `MEDIA_CRATE.md:5` — stamp bumps
  per `docs/README.md:64–66` (finding #4).
- [P1] DOC5 — `run-test-env.sh:19–20, 85` + `TESTING_CHECKLISTS.md:37, 52,
  67` — build-profile agreement (finding #5).
- [P1] DOC6 — `README.md:23–49` — repair the three-channel list (finding
  #6).
- [P1] DOC7 — `deploy/my-jcloud/config.toml:8, 13` + default matrix in
  `CONFIG_AND_PODMAN.md` (finding #7).
- [P1] DOC8 — `docs/README.md:55` + `FEATURE_TRIAGE.md` — define D26 /
  V1–V3 or correct the ranges (finding #8).
- [P2] DOC9 — `AGENTS.md:27` — hx-alpine-compat / Tailwind mode (finding
  #9).
- [P2] DOC10 — `AGENTS.md:31` — figment-only wording (finding #10).
- [P2] DOC11 — `Containerfile:75` — doc path (finding #11).
- [P2] DOC12 — `docs/README.md:10–33` — refresh index tree (finding #12).
- [P2] DOC13 — `README.md:99` — add discovery to the suite list (finding
  #13).
- [P2] DOC14 — `SSH_RSYNC_SPEC.md:41` — post-`sh` rationale (finding #14).

`docs/STATUS.md` deltas (proposed, not applied):

- Replace the "uncommitted / awaiting user commit decision" framing at
  `:6, :43, :68, :77–80` with "HEAD `7c200cc`; fixes committed; 6 commits
  ahead of `origin/main` — push pending (see the V1/V2 gate at `:40`)".
- Commit (or explicitly track) the two untracked 2026-12-23 review files:
  `docs/reviews/MY-JCLOUD-ERRORS-AUDIT-2026-12-23.md`,
  `docs/reviews/MY-JCLOUD-NAMING-AUDIT-2026-12-23.md`.
- No test-count delta needed: `STATUS.md:68` already reports the correct
  103/103.

## Evidence

All line references were re-verified against the working tree on 2026-12-23
(HEAD `7c200cc`). Test count verified with `cargo test --workspace --
--list` (103); dependency pins verified against `Cargo.lock`; commit state
verified with `git log` / `git status` / `git ls-files` / `git show`. The
four frozen reviews were checked for staleness only: the 2026-12-23 ERRORS
and NAMING audits' factual anchors (test counts, `files.rs` line refs) still
match the tree, and no review contradicts current reality. This review edits
nothing but itself.