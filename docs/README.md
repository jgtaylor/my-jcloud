# Documentation — my-jcloud

Entry point and routing rules for all project docs.

> **Agent Reading Budget:** For normal feature or bug work, read **only** `AGENTS.md` → `docs/STATUS.md` → the relevant `docs/reference/*.md`. **Skip `docs/history/*` and `docs/reviews/*`** unless explicitly auditing or tracing a historical regression.

## Layout

```text
docs/
├── README.md                    ← index, reading paths, ownership rules
├── STATUS.md                    ← current snapshot ONLY (rewrite wholesale, ≤ 100 lines)
├── reference/                   ← "how the system works" — edit in place, bump Last verified
│   ├── ARCHITECTURE.md
│   ├── API_SPEC.md
│   ├── CLIENT_REFERENCE.md      (iOS/desktop wire behavior & dogfood findings)
│   ├── DATABASE_SCHEMA.md
│   ├── CONFIG_AND_PODMAN.md
│   ├── SSH_RSYNC_SPEC.md
│   ├── MEDIA_CRATE.md
│   └── TESTING_CHECKLISTS.md
├── planning/                    ← active backlogs & uncompleted plans only
│   ├── FEATURE_TRIAGE.md        (M/D/V items + acceptance criteria)
│   ├── OFFBOARDING_LIFECYCLE_PLAN.md (D23 execution plan — active until DONE)
│   ├── OPTIMIZATION_CANDIDATES.md (tiered backlog + LDP/E follow-ups)
│   ├── CLIENT_API_GAPS.md       (CS items: SEARCH/REPORT, avatars, OCS apps)
│   ├── SECURITY_TRIAGE.md       (SEC-ARCH + errors-audit closure log)
│   ├── AUDIT-2026-12-27-FOLLOWUPS.md (ranked items from 2026-12-27 5-dim audit)
│   ├── PLUGIN_ARCHITECTURE.md   (PA items: plugin options, CalDAV/CardDAV/editing roadmap)
│   ├── IMAGE_FORMAT_SUPPORT.md  (IF items: image format coverage + crate paths)
│   └── implementation-gantt.html (dated roadmap visualization)
├── history/                     ← append-only logs & archived completed plans (never rewrite)
│   ├── PROJECT_STATUS.md        (full dated work log, §2.x entries)
│   ├── IRL_TESTS.md             (dated test-session log)
│   ├── IMPLEMENTATION_ROADMAP.md  (FROZEN — executed)
│   ├── MANAGEMENT_AND_LIFECYCLE.md (FROZEN design intent)
│   └── plans/                   (archived completed execution plans, e.g. HARDENING-2026-12-27-PLAN.md)
├── reviews/                     ← immutable dated snapshots (do not edit)
│   ├── Muse-Glimmer-SEC-ARCH-REVIEW.md
│   ├── JCLOUD-MEDIA-AUDIT-2026-12-22.md
│   ├── MY-JCLOUD-{DOC-AMBIGUITY,ERRORS,GUIDES,LSP-DOCS,NAMING}-AUDIT-2026-12-23.md
│   ├── NC-RESEARCH-2026-12-24-{core-architecture,caldav-carddav,document-editing,rust-plugin-runtimes}.md
│   └── AUDIT-2026-12-27-{security,correctness,readability,optimisation,performance}.md
└── assets/                      ← images & benchmark plots referenced by history/IRL_TESTS.md
```

## Reading Paths

1. **Newcomer:** `README.md` → `docs/STATUS.md` → `docs/reference/ARCHITECTURE.md` → `docs/reference/CONFIG_AND_PODMAN.md`.
2. **Implementing:** `docs/reference/API_SPEC.md` (contract) → `docs/reference/DATABASE_SCHEMA.md` (if DB-touching) → target item in `docs/planning/` → code + workspace gate → update affected `reference/` doc **in the same commit** → append entry to `history/PROJECT_STATUS.md` → rewrite `STATUS.md`.
3. **Deploying:** `docs/reference/CONFIG_AND_PODMAN.md` → `deploy/README.md` → `deploy/compose.yml`.
4. **Testing:** `cargo test --workspace` → append dated session to `history/IRL_TESTS.md` (manual checks in `reference/TESTING_CHECKLISTS.md`).

## Ownership Rules

- **One question per doc.** Merge duplicates and leave a pointer.
- **Item IDs are stable.** Cross-reference by ID (`M1–M11`, `D1–D31`, `V1–V5`, `CS1–CS9`, `PA-O1–PA-O5`/`PA-1–PA-4`, `IF-*`, `P-*`/`C-*`/`S-*`/`O-*`) — never renumber or duplicate prose.
- **`STATUS.md` is a ≤ 100-line snapshot.** Rewrite it wholesale so top and bottom never contradict; put completed narratives in `history/PROJECT_STATUS.md`.
- **Archive finished plans.** Once an execution plan in `planning/` is `DONE`, move it to `history/plans/` and record the summary + hashes in `history/PROJECT_STATUS.md`.
- **History is append-only; reviews are immutable.** Never rewrite older history or edit frozen reviews.
- **Commit-hash & verification stamps:** Every completion claim in `STATUS.md` / `planning/` cites a commit hash; every `reference/` doc updates `Last verified: YYYY-MM-DD · <hash>` in the same commit as any content change.