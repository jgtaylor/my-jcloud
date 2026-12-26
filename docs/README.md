# Documentation — my-jcloud

One entry point for all project docs. Each file carries a header block:
**Status** (REFERENCE · PLANNING · STATUS · LOG · FROZEN · REVIEW), what it
is **authoritative for**, and (for reference docs) when it was **last
verified**.

## Layout

```
docs/
├── README.md            ← you are here: index + reading paths + ownership rules
├── STATUS.md            ← current snapshot only (≤ ~200 lines)
├── reference/           ← "how the system works" — edit in place, code-adjacent
│   ├── ARCHITECTURE.md
│   ├── API_SPEC.md
│   ├── DATABASE_SCHEMA.md
│   ├── CONFIG_AND_PODMAN.md
│   ├── SSH_RSYNC_SPEC.md
│   ├── MEDIA_CRATE.md
│   └── TESTING_CHECKLISTS.md
├── planning/            ← "what should exist" — backlog, one item = one ID
│   ├── FEATURE_TRIAGE.md        (M/D/V items + acceptance criteria)
│   ├── OPTIMIZATION_CANDIDATES.md (tiered candidates + checkboxes)
│   ├── CLIENT_API_GAPS.md       (CS items: SEARCH/REPORT, avatars, OCS apps)
│   ├── PHOTOS_ALBUMS_PLAN.md    (F-2: DB-backed photos albums — implementation plan)
│   ├── SECURITY_TRIAGE.md       (security-review findings: triage + closure log)
│   ├── PLUGIN_ARCHITECTURE.md   (PA items: plugin options, parity roadmap)
│   └── implementation-gantt.html (dated Gantt: 4 h/workday, choice colors)
├── history/             ← append-only; never rewrite older entries
│   ├── PROJECT_STATUS.md        (full work log, §2.x entries)
│   ├── IRL_TESTS.md             (dated test-session log)
│   ├── IMPLEMENTATION_ROADMAP.md  (FROZEN — executed)
│   └── MANAGEMENT_AND_LIFECYCLE.md (FROZEN design intent)
└── reviews/             ← immutable dated snapshots
    ├── Muse-Glimmer-SEC-ARCH-REVIEW.md
    ├── JCLOUD-MEDIA-AUDIT-2026-12-22.md
    ├── MY-JCLOUD-{DOC-AMBIGUITY,ERRORS,GUIDES,LSP-DOCS,NAMING}-
    │   AUDIT-2026-12-23.md  (audit suite; absorbed into planning/*)
    └── NC-RESEARCH-2026-12-24-{core-architecture,caldav-carddav,
        document-editing,rust-plugin-runtimes}.md  (Nextcloud parity research)
```

## Reading paths

1. **Newcomer:** this file → `STATUS.md` → `reference/ARCHITECTURE.md` →
   `reference/CONFIG_AND_PODMAN.md`.
2. **Implementing:** `reference/API_SPEC.md` (contract) →
   `reference/DATABASE_SCHEMA.md` (if DB-touching) → `planning/FEATURE_TRIAGE.md`
   (the item you're picking up) → code → update the reference doc **in the same
   commit** → append a work-log entry to `history/PROJECT_STATUS.md` → refresh
   `STATUS.md`.
3. **Deploying:** `reference/CONFIG_AND_PODMAN.md` → `deploy/README.md` →
   `deploy/compose.yml`.
4. **Testing:** run the suite → append a dated session to
   `history/IRL_TESTS.md`; manual checks from
   `reference/TESTING_CHECKLISTS.md`.

## Ownership rules

- **One question per doc.** If two docs answer the same question, merge or
  delete one and leave a pointer.
- **Item IDs are stable.** `STATUS.md`, `planning/*` reference each other by
  item ID (M1–M11, D1–D31, V1–V5, CS1–CS9, PA1–PA4, tier numbers) — never
  renumber, never duplicate prose.
- **`STATUS.md` is the only place "where are we" lives.** It is a snapshot:
  rewrite it wholesale; history goes in `history/PROJECT_STATUS.md`.
- **`planning/FEATURE_TRIAGE.md` is the only place acceptance criteria live.**
- **History is append-only.** New sessions/entries go at the bottom, dated.
  Corrections to old entries get a new dated note, not an edit.
- **Reviews are frozen.** Fix what a review finds in code + `planning/` +
  `STATUS.md`; never edit the review itself.
- **Reference docs carry "Last verified".** Bump it (date + commit) whenever
  the doc is re-validated against the code, in the same commit as any
  content change.

## Doc types

| Type | Dir | Edit policy |
| --- | --- | --- |
| REFERENCE | `reference/` | edit in place, keep in sync with code |
| PLANNING | `planning/` | backlog; tick checkboxes, add/remove items |
| STATUS | `STATUS.md` | rewrite wholesale as a snapshot |
| LOG | `history/` | append at bottom, dated |
| FROZEN | `history/` (banner) | read-only; superseded pointer in header |
| REVIEW | `reviews/` | immutable |
