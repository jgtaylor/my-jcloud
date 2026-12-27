# Audit 2026-12-27 — consolidated follow-up list

> Five-dimension audit (security, correctness, readability, optimisation,
> performance) of the tree at `f663f7f`→`c95793d`, delegated in three waves
> of two subagents (perf alone in wave 3). Full reports:
> `docs/reviews/AUDIT-2026-12-27-{security,correctness,readability,optimisation,performance}.md`
> (committed `6f11bf4`, `161fb95`, `c95793d`). This file is the ranked,
> de-duplicated follow-up list; per-finding detail lives in the reports.
> **No code was changed by the audit itself.**
>
> **2026-12-27 update:** items 1, 2, 4, 5, 6 and 7 are DONE via the hardening
> batch (`docs/history/plans/HARDENING-2026-12-27-PLAN.md`), merged to main at
> `344cd81`; gate 186/186. Items 3, 8, 9, 10 remain open.
>
> **2026-12-27 batch-2 update:** items 3, 8, 9 and 10 are DONE via hardening
> batch 2 (dav-core queue `19f55f8..53163bf` merged `0e9526b`; web-api queue
> `d996ca8..f3e266f` merged `f6ad3ef`; docs slice `0b97a4c`). The full audit
> backlog is delivered except O-7, parked with a recorded deferral. Per-item
> hashes: `history/planning/HARDENING-2026-12-27-BATCH2-PLAN.md`.

## Ranked follow-ups (impact/effort)

1. **P-1 — TTL-cache verified DAV auth** (perf, high). **DONE `9e0b056`.**
   Full Argon2id verify
   (t=3/m=19 MiB) on *every* request; desktop client = one request per file.
   Cache `(user_id, lookup_digest) → UserRow` for 30–60 s; removes >99% of
   verifies during bulk sync. Not found by any other dimension. Measure first
   (time `verify_password` on prod).
2. **P-3/C-2 — delete the per-child stat in PROPFIND for indexed rows**
   (perf high + correctness medium). **DONE `1330b58`.** `files_metadata` already stores
   size/is_dir/mime/mtime and the batched query already runs — the fix is
   deletion, not spawn_blocking.
3. **O-1/P-14 — one transaction per re-index + single stat per entry**
   (optimisation medium + perf medium). **DONE `19f55f8`** (C-3 folded in).
   Per-row autocommit + double stat
   dominate the 111.8 s / 100k-file re-index; batching should cut it
   dramatically. Also batch `restore_*` INSERT loops.
4. **S-1/C-9 — escape LIKE wildcards in `storage.rs`** (security medium,
   corroborated by two independent audits). **DONE `0911f8b`.** `%`/`_` folder names over-match
   siblings: quota drift, over-delete, and silent loss of sibling public
   shares on move/re-index. Reuse `reports.rs:197` `escape_like` +
   `ESCAPE '\'` in the three clauses.
5. **C-1 — finish the async-IO migration** (correctness high). **DONE
   `0a5f80a` + `b0c36af` + `df81260`.** Remaining
   blocking `std::fs` in serve/mkcol/put-tail/delete paths → `tokio::fs` or
   `spawn_blocking`. Note items 2 and 3 remove the hottest instances first,
   shrinking this.
6. **C-4 — atomic quota check** (correctness medium). **DONE `6378426`**
   (reserve-then-settle with abort rollback). `UPDATE users SET
   used_bytes = used_bytes + ? WHERE … AND (quota_bytes < 0 OR …)` +
   rows_affected, instead of the stale in-memory snapshot.
7. **P-7 — `ReaderStream::with_capacity(file, 256 KiB)`** (perf medium).
   **DONE `8b3a6c4`** (six sites).
   One line; ~640k→~20k dispatches/GB on media streams.
8. **Readability highs** — unify the divergent `etag_list_matches`
   (`handlers.rs:599` vs `ocs.rs:67`, two different contracts, same name);
   fix the stale `photos_collection`/`photos_not_found` docs ("no album
   storage exists yet" — albums.rs is implemented and routed); update
   AGENTS.md's jcloud-media contract from five to seven public items (C-11).
   Also: the 2026-12-23 naming-audit hand-off (N1–N5) was never actioned and
   never entered into `OPTIMIZATION_CANDIDATES.md`/STATUS.md — its P0
   quota-loop item was invisible for four days; verify-and-close or
   consciously drop. **DONE `fe5cc61` (etag_list_matches), `6bd48d4` (stale
   photos docs), `0b97a4c` (MEDIA_CRATE §3 five→seven; the tracked AGENTS.md
   fix rides in the user's uncommitted rewrite, which already lists all
   seven); N1–N5 delivered (`d996ca8`, `aeb4a31`, `8244e8f`, `4ee5ea7`,
   `f3e266f`) and transcribed into `OPTIMIZATION_CANDIDATES.md` §8.**
9. **O-2 — single-pass `xml_escape`** (optimisation low-medium): 4
   intermediate String allocs per call in the hottest loop. **DONE `3a5d45f`**
   (one shared escape pass; the OCS and WebDAV PROPFIND paths call it).
10. **Low-severity batch (bundle into one hardening pass):** S-2/C-6
    `parse_oc_mtime` overflow edges; S-3 paginate `count+1` saturating;
    S-4 OCS config-value XML escaping; C-3 log dropped `read_dir` entries;
    C-7 Depth infinity walks one level only; C-8 document nc-token's
    indexed-file requirement; C-10 warn on `restore_shares` token collision;
    O-3 drop 3 redundant indexes; O-5 `create_share` double-query; O-6
    trashbin fetch LIMIT; O-8 skip SHA256 without If-None-Match; P-11
    configured max body size; P-12 bound `THUMB_FLIGHTS`; P-13 bounded thumb
    reads; P-8 etag from index before SHA256; P-10 indexable SEARCH sort
    column. **DONE — batch 2: S-2/C-6 `a608770`; S-3 `73ed101`; S-4
    `9151ae1`; C-3 `19f55f8`; C-7 `448493d`; C-8 `0b97a4c` (documented, not
    fixed — defensible default recorded); C-10 `4893c2c`; O-3 `944415a`
    (2 of 3 indexes dropped; the third is needed by its FK); O-5 `85a68c9` +
    `4f1d1af`; O-6 `2716b5c`; O-8 `4b09ba8`; P-11 `325658a`; P-12 `4729c9c`;
    P-13 `cf754ef`; P-8 `71bbb16`; P-10 `6d39844`.**

## Corrections to earlier audits

- **C-5 is largely mitigated in practice** (perf P-15): the
  cache-then-canonicalize shape is already in the code; downgrade unless
  measurement shows otherwise.
- The performance audit confirmed C-2/O-1 scopes against source and found
  strictly cheaper fixes than the siblings proposed (items 2–3).

## Where to measure (settles the open questions)

1. Time one `verify_password` on the production box (P-1).
2. `strace -c` / `/proc/<pid>/io` during a bulk sync + large GET (P-7, O-1).
3. `EXPLAIN QUERY PLAN` on SEARCH at 100k rows (P-10).
4. RSS sampling during a 200-thumb grid burst (P-12).

## Gate at audit time

179/179 tests, clippy 0, fmt clean (re-verified by the correctness sibling,
exit 0, at `f663f7f`).