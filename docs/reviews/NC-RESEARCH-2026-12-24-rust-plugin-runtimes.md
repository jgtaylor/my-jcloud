# Rust Plugin Runtime Options for my-jcloud — Research Findings

> **Status:** RESEARCH · findings document referenced by
> `docs/planning/PLUGIN_ARCHITECTURE.md` §6–§8.
> **Date:** 2026-12-24 · Tree: `d1dd158` · Researcher: subagent (web research)
> **Method:** every crate version below was checked live against the
> crates.io API (`https://crates.io/api/v1/crates/<name>`) on 2026-12-24.
> Claims not confirmed from a fetched source are marked **UNVERIFIED**.
> The crates.io API returned no `license` field for these crates, so
> license statements below come from prior knowledge and are **UNVERIFIED**
> unless a fetched page states them.

---

## 0. Baseline constraints (from AGENTS.md / docs, verified in-repo)

These constrain every option:

- **Single binary:** everything (templates, migrations, assets) embeds into
  `target/release/my-jcloud`; the `.deb` ships one binary
  (`debian/control`, `debian/install`).
- **Deployment:** `.deb` + systemd as a dedicated user; separately a
  rootless-Podman multi-stage build (`rust:1.99-slim-trixie` →
  `debian:trixie-slim`) (`docs/reference/CONFIG_AND_PODMAN.md`).
- **Stack:** actix-web 4 + tokio, sqlx (SQLite, WAL), askama SSR + HTMX +
  Alpine (no bundler), russh, argon2, figment. Rust MSRV 1.89, edition 2024.
- **Scale/aspiration:** lightweight, zero-bloat; Nextcloud parity is the
  goal (CalDAV/CardDAV/editing/apps surface — `docs/planning/PLUGIN_ARCHITECTURE.md` §4).
- **Parity surface to reproduce:** Nextcloud apps ship routes, DB tables,
  event listeners, capabilities, settings, nav entries, dashboard widgets,
  background jobs; apps communicate via events, not direct calls
  (https://nextcloud.com/blog/nextcloud-app-development-beginners-guide/).

A "calendar app" written by a third party is the reference workload: it
needs routes, its own DB tables, event subscriptions, a capabilities entry,
and UI integration. Any option must be judged against that.

---

## 1. WASM plugins

### 1.1 wasmtime — the Component Model / WIT route (recommended WASM shape)

**What it is.** Wasmtime is the reference implementation of the Component
Model. A plugin is a Wasm *component* built to `wasm32-wasip2`, described by
a WIT interface (like proto for plugins); `wit-bindgen` generates typed
bindings for both guest and host
(https://component-model.bytecodealliance.org/,
https://rust-lang-nursery.github.io/rust-cookbook/wasm/component.html).
WASI itself defines interfaces in WIT (`wasi-cli`, `wasi-http`); Wasmtime
can serve components implementing the `wasi:http/service` or
`wasi:http/proxy` world (`wasmtime serve`, supported since CLI v14/v18 per
the component-model docs page)
(https://component-model.bytecodealliance.org/running-components/wasmtime.html).
Wasmtime 46+ has WASI 0.3 + `component-model-async` on by default, and
`wit-bindgen` 0.46+ supports the 0.3 bindings
(https://component-model.bytecodealliance.org/print.html).
Embedding API: `wasmtime::component` mirrors the core API; host functions are
arbitrary Rust closures added to a `Linker`; WASI is provided by the separate
`wasmtime-wasi` crate
(https://docs.wasmtime.dev/api/wasmtime/).

**Versions (verified 2026-12-24 via crates.io API):**
`wasmtime` **52.0.1**, `wasmtime-wasi` **52.0.1**, `wit-bindgen` **0.64.1**,
`wasmparser` **0.264.0**. (jco on crates.io shows 0.0.1 — that is a
different/placeholder crate; the JS toolchain lives in the Bytecode Alliance
monorepo, **UNVERIFIED** exact crate.)

**What it takes to build.**
- Host API surface: author a WIT world, e.g. `jcloud:plugin` with imports
  (fs, db, http, events, capabilities) and exports (`on_boot`,
  `handle_request`, `on_shutdown`). Generate host bindings with
  `wasmtime::component::bindgen!`, guest bindings with `wit_bindgen::generate!`
  (recipe: https://rust-lang-nursery.github.io/rust-cookbook/wasm/component.html;
  full native-plugin walkthrough: https://tartanllama.xyz/posts/wasm-plugins/).
- Loader: read `.wasm` from `<data>/plugins/`, compile via
  `wasmtime::Component::compile` (or `Module::from_bytes`), instantiate per
  plugin with its own `Store`/WASI ctx. Config knobs: epoch deadlines /
  fuel for CPU bounding, `Store` memory limits, a max-instances cap.
- Sandboxing: inherent — Wasm linear memory + no ambient syscalls; whatever
  you don't add to the linker the plugin cannot reach. Wasmtime also has
  first-class WASI capability policies (UNVERIFIED: exact API names not
  fetched).
- Lifecycle/hot-reload: no native unload in Wasmtime; hot-reload = compile
  new component, swap the `Arc<dyn>` route handlers, drop the old store (the
  old instance's memory is reclaimed when its last handle drops). This is a
  design you write, not a crate feature. Cranelift compilation cache exists
  (wasmtime config) — the extism docs note wasmtime caching is configurable
  (https://extism.org/docs/... via crates.io snippet), **UNVERIFIED** details.
- Actix integration: plugin `handle_request` must be callable from tokio;
  wasmtime's component calls are sync-over-async by default — you'd drive them
  on a worker thread or use `component-model-async` (Wasmtime 46+ default per
  the component-model docs). **UNVERIFIED:** whether async WIT imports
  (e.g. plugin awaiting a DB query) integrate cleanly with actix workers;
  treat as the main integration risk.

**What it costs.** Build: **L** (WIT world design, bindgen wiring, per-plugin
store lifecycle, route dispatch, error/ABI versioning). Maintain: **M**
(WIT is versioned and stable — a plugin built against WIT v1 keeps working
against a new host; that's the payoff). Ongoing: you own the WIT schema as a
public contract.

**Performance for non-CPU work.** Wasm is near-native for CPU: a 2025
comparative study found Wasmtime and Wasmer "perform similar as native (and
slightly outperforming it)" in JIT mode
(https://www.opencloudification.com/wp-content/uploads/2025/07/comparative_study_WA_runtimes.pdf).
An ACM measurement study of Wasm containers found Wasmtime-based containers
1.52× slower to start than Docker containers on average but only ~8% median
computational slowdown; Wasmer-based ~19% slower compute, 11.5% slower
end-to-end (https://dl.acm.org/doi/10.1145/3712197). A serverless-focused
study reports WASM cuts cold-start latency up to 88% vs containers, at ~36%
slower execution for compute-intensive work (HybridServe,
https://leeky.me/publications/hybridserve.pdf). For a file server the hot
path is I/O-bound (disk, SQLite, network) — plugin host-function call
overhead lands on the boundary-crossing marshalling, not compute; per-call
overhead is sub-microsecond class in these studies' terms, though jcloud
should benchmark (UNVERIFIED — no jcloud-specific numbers exist yet).

**Can a third party write a calendar app?** Yes — that's exactly what WIT
worlds are for. Language support depends on guest toolchains: Rust via
`wit-bindgen` (first-class), JS/TS via ComponentizeJS/StarlingMonkey or jco,
Python via componentize-py, Go/others via tiny-js-class toolchains
(https://docs.fluentci.io/guides/components/ lists Rust/TS/PureScript/Gleam/
Python/Elixir component compilers; jco supports starlingmonkey + quickjs
backends — https://bytecodealliance.github.io/jco/). Every guest must target
`wasm32-wasip2` and your WIT — a real constraint on non-Rust authors, but the
standard path.

**Debian packaging.** Wasm files are plain data: ship them under
`/usr/share/my-jcloud/plugins/` or `/var/lib/my-jcloud/plugins/` (admin
uploads), or embed a curated set with `include_bytes!`. No runtime C
dependency beyond wasmtime itself (pure Rust; Cranelift backend) — the
`.deb` stays a single binary with no new shared libs (UNVERIFIED: wasmtime's
transitive C deps are nil on Linux x86_64/aarch64 as of 52.x per its pure-Rust
reputation; confirm with `cargo tree` at integration time).

### 1.2 wasmer

**Versions (verified):** `wasmer` **7.6.0**, `wasmer-wasix` **0.706.0**.

Wasmer is an alternative engine, also Cranelift-based (LLVM optional). In the
same 2025 study it was closest to native on small datasets and comparable to
Wasmtime overall; the ACM study measured ~19% median compute slowdown and
slower initialization than Wasmtime inside containers
(https://dl.acm.org/doi/10.1145/3712197). Wasmer's differentiator is WASIX
(a superset of WASI adding threads, sockets, filesystem access beyond WASI)
via `wasmer-wasix` — useful for plugins that want POSIX-ish I/O without a
host ABI, but it widens the capability surface you must police
(https://crates.io/crates/wasmer-wasix).

**Assessment for jcloud:** no decisive advantage over wasmtime for a
plugin host: wasmtime is the Component Model reference implementation (best
WIT/toolchain support — jco, componentize-py, StarlingMonkey all target it
first), and the performance gap in the cited studies is within noise for
I/O-bound work. Choose wasmtime unless a specific wasmer feature is needed.
Build cost same as §1.1 (**L**), maintain **M**.

### 1.3 extism — plugin host + ready-made ABI, any language

**What it is.** Extism embeds wasmtime and offers a byte-oriented plugin
system: plugins export named functions with bytes-in/bytes-out, and the host
injects "host functions" (arbitrary Rust closures) the plugin can import. PDKs
exist for Rust, JS/TS, Go, C#, C, Zig, AssemblyScript, Haskell, and more
(https://extism.org/docs/quickstart/plugin-quickstart/). Host functions are
"simply some Rust functions you write which can be passed down and invoked
from any language inside the plug-in"
(https://crates.io/crates/extism;
https://extism.org/docs/concepts/plug-in/).

**Versions (verified):** `extism` **1.42.0**, `extism-pdk` **1.4.1**.

**Key facts.**
- Extism core is Rust on top of wasmtime, compiled to `libextism` for C
  consumers (https://hivebook.wiki/wiki/extism-cross-language-webassembly-plugin-system).
- **It is not the Component Model:** no WIT, no `wit-bindgen`, no component
  ABI — a hand-rolled calling convention over raw memory. Plugins target
  `wasm32-wasip1`, not wasip2
  (https://github.com/zeroclaw-labs/zeroclaw/issues/6943 — a project that
  started on Extism and migrated to a direct wasmtime component host because
  Extism has no WIT/components and pinned wasmtime's cranelift feature,
  blocking some targets).
- Project health caveat: the hivebook write-up (fetched 2026) describes Extism
  as "alive but between releases and slowing" — two core releases in
  fifteen months, `xtp-bindgen` (the binding generator the README points to)
  last committed 2025-02, and extism.org no longer mentions XTP
  (https://hivebook.wiki/wiki/extism-cross-language-webassembly-plugin-system).
  **UNVERIFIED:** current release cadence as of 2026-12.
- Plugin-to-plugin calls must be mediated by the host
  (https://extism.org/docs/questions/).
- WASI support: JS plugins need WASI to run; Wasmtime caching is
  config-driven (https://extism.org/docs/quickstart/host-quickstart/).

**Assessment for jcloud.** Extism buys the fastest possible plugin system
(weeks, not months): define a JSON-over-bytes protocol, ship a Rust PDK, get
multi-language plugins immediately. What it costs: you hand-roll the ABI (no
typed WIT contracts, no component composition), and you build on a runtime
whose project momentum is questionable. For a file server whose plugin API
will grow (fs/db/http/events), the bytes-in/bytes-out model means every host
function is a hand-written serializer — exactly the maintenance surface WIT
removes.

**Build: M. Maintain: M–L** (you own the wire protocol forever). **Language
support: best of any WASM option** (PDKs for ~15 languages). **Packaging:**
same as §1.1 (pure data `.wasm`), but `libextism` adds a C-ABI surface
UNVERIFIED whether it complicates the `.deb` (extism the Rust crate vendors
wasmtime; no system C deps expected — confirm at integration).

### 1.4 starlingmonkey (+ ComponentizeJS / jco)

**What it is.** Not a plugin runtime per se — StarlingMonkey is a
SpiderMonkey-based JS runtime compiled to Wasm for the Component Model
(a Bytecode Alliance project). ComponentizeJS (`jco componentize`) bundles
your JS app *with the engine inside* a `.wasm` component against a WIT world;
the component runs under wasmtime and composes with other components
(https://tartanllama.xyz/posts/wasm-plugins/,
https://bytecodealliance.org/articles/five-ways-of-looking-at-jco-part-1,
https://bytecodealliance.github.io/jco/). StarlingMonkey also supports
AOT-ish partial evaluation ("weval") to pre-compile JS to Wasm for fast
startup (https://tartanllama.xyz/posts/wasm-plugins/).

**Versions:** not on crates.io (404 verified 2026-12-24); it ships as Wasm
artifacts. Latest GitHub release: tag
`libspidermonkey_bb93a54a5cfce0401bade5dd3fa2b6e27e9bc63b`, published
2026-11-24 (bytecodealliance/starlingmonkey-ng via GitHub API). The successor
repo is `starlingmonkey-ng`
(https://github.com/bytecodealliance/starlingmonkey-ng); docs at
https://bytecodealliance.github.io/StarlingMonkey/. jco's QuickJS backend is
an alternative for smaller components.

**Assessment for jcloud.** StarlingMonkey is how you let *JavaScript* authors
write jcloud plugins inside the wasmtime/Component-Model world: the plugin is
still a WIT component, so it composes with §1.1's host API; only the authoring
language changes. It does not remove the need for wasmtime as host. Cost:
add **S** on top of §1.1 (document the WIT world for JS authors; test a
componentize pipeline), and the resulting components are large (engine
embedded — Megabytes per plugin; startup faster than container JS runtimes
per the ComponentizeJS explainer, **UNVERIFIED** exact numbers).

**Packaging:** same story — `.wasm` data files; no new `.deb` deps.

### 1.5 WASM summary

One coherent story: **wasmtime as host + a jcloud WIT world**, optionally
StarlingMonkey/jco for JS-authored plugins. Extism only if speed-to-first-
plugin outranks ABI durability. Wasmer only for WASIX specifics.

---

## 2. Native dynamic libraries (cdylib + libloading)

**What it is.** Plugins are `cdylib`s loaded with `libloading`
(**0.9.1**, verified) and called through a C-ABI function table.

**The ABI stability problem.** Rust's ABI is unstable: `rustc` is free to
change type layouts between compiler versions — and even between compiler
*runs* — so a `.so` built with a different rustc than the host is "undefined
behaviour waiting to happen"
(https://nullderef.com/blog/plugin-start/). The industry answers, per that
post and a sibling plan doc (https://raw.githubusercontent.com/rexlunae/RustyClaw/main/docs/PLUGIN_ARCHITECTURE.md):
(a) commit to `extern "C"` + `#[repr(C)]` everywhere with hand-rolled
vtables; (b) `abi_stable` (**0.11.3**, verified) which automates it:
`StableAbi` derive asserts ffi-safety, provides `RString`/`RVec`/`RResult`
etc., `#[sabi_trait]` for ffi-safe trait objects, prefix types for
extensible vtables, and a **layout checksum verified at load time** turning
silent UB into a clean "ABI mismatch" error; MSRV back to 1.61
(https://docs.rs/crate/abi_stable/latest). Note abi_stable's own caveats:
plugin systems "without support for unloading", and each abi_stable `0.y.0`
/ `x.0.0` defines its own mutually-incompatible ABI (same page). (c) `stabby`
— younger alternative (mentioned in the RustyClaw doc; version **UNVERIFIED**).
(d) pin the exact toolchain and use plain Rust types.
`ghost-cell` (**0.2.6**, verified) is adjacent: compile-time zero-cost
borrow-checking of aliased references (branded `GhostCell`/`GhostToken`),
useful inside a plugin host for sharing host state with plugins safely
(https://docs.rs/crate/ghost-cell/latest,
https://dl.acm.org/doi/10.1145/3473597); it is not itself an ABI-stability
solution.

**How nginx/postgres/redis compare (fetched sources).**
- **PostgreSQL:** no ABI promise between major versions — extensions must be
  recompiled per major release; `PG_MODULE_MAGIC` embeds a magic block so a
  mismatched `.so` is rejected at load, not silently mis-loaded; PGXS exists
  to build against an installed server
  (https://www.postgresql.org/docs/current/xfunc-c.html,
  https://www.postgresql.org/docs/current/extend-pgxs.html).
- **nginx:** dynamic modules carry an exact-version check plus a signature
  string; "ABI stability is not guaranteed on version changes, even minor"
  and mismatched modules fail at load, every time
  (https://www.getpagespeed.com/server-setup/nginx/nginx-module-version-mismatch,
  https://mailman.nginx.org/pipermail/nginx/2019-November/058735.html).
  Debian papers a virtual `nginx-abi-<version>-<n>` package over this so APT
  can't install an unloadable module (same getpagespeed article;
  https://changelogs.ubuntu.com/changelogs/pool/main/n/nginx/nginx_1.28.3-2ubuntu1.12/changelog).
- **Redis:** the opposite design — modules are pure C, `redismodule.h` is
  copied into each module's tree, the module exports `RedisModule_OnLoad()`,
  registers an API version, and every struct passed across the boundary starts
  with a `uint64_t version` field for forward/backward compatibility;
  `RMAPI_FUNC_SUPPORTED(func)` guards optional APIs
  (https://redis.io/docs/latest/develop/reference/modules/,
  https://github.com/redis/redis/blob/a4bb3543834eb6a0625fb77f182d424a7a05c1c0/src/redismodule.h).
  The lesson: Redis's ABI works because it's C-only with explicit versioned
  structs — you get that discipline in Rust only via abi_stable-style
  machinery.

**Crash isolation.** None in-process: a plugin segfault or `panic = abort`
takes down the whole server. `panic = unwind` across an `extern "C"`
boundary is its own hazard (must catch with `catch_unwind` and translate).
Unloading is shaky on Linux (dlclose with live code/data is a known source of
teardown crashes; abi_stable documents no unload support — same page as above).
Hot-reload therefore means "load new, drain old, never actually unload".

**What it takes to build.** cdylib plugin crate exporting
`extern "C" fn jcloud_plugin_abi() -> *const PluginVTable` (versioned struct,
redis-style); host loads via libloading, checks version, registers routes.
abi_stable removes most of the manual work but is a real dependency with its
own versioning discipline. **Build: M. Maintain: L** — every jcloud host-API
change is an ABI change; you either version the ABI forever (redis-style) or
rebuild-and-republish every plugin per jcloud release (postgres-style).

**Can a third party write a calendar app?** Only in Rust (or C with great
patience), and only if they can match your toolchain or accept abi_stable's
contract. The "must rebuild against my exact host" problem is the adoption
killer for a small project.

**Packaging.** Plugins are `.so` files — data files, fine for the `.deb`.
But now the `.deb`'s runtime guarantees (glibc version, rustc std linkage)
constrain what third-party `.so`s can be built against, and a plugin built
against a newer std may fail to load (Supabase's glibc note for PG extensions
is the same class of problem:
https://supabase.com/docs/guides/self-hosting/custom-postgres-extensions).
Under Podman this is *worse*: a plugin `.so` built on the admin's laptop must
match the trixie-slim runtime image's glibc, not their distro.

---

## 3. Embedded scripting

### 3.1 rhai (**1.27.0**, verified) — config hooks, not apps

Pure-Rust embedded language (JS+Rust flavor). Features per its book
(https://rhai.rs/book/about/features.html, https://crates.io/crates/rhai):
fast (1M iterations ≈ 0.14 s single-core on the AST walker; a "Grain" bytecode
VM adds ~1.8–2.2×, work-in-progress); plugin system via proc macros for
clean custom APIs; sandboxed — an immutable `Engine` can't mutate its
environment unless permitted; scripts never panic the host; progress tracking
and manual termination; `sync` feature makes the engine `Send + Sync`;
no-std/WASM support; **no async API** — "essentially a blocking, single-
threaded engine" with workarounds via worker threads
(https://rhai.rs/book/print.html).

**Fit for jcloud:** retention/lifecycle hooks, admin automation, share-rule
DSL, webhook transforms — small, trusted-or-admin-authored snippets with a
Rust-shaped API. **Not** full apps: no route registration ergonomics, no DB
driver, single-threaded blocking, and dynamic typing hides bugs until runtime.
**Build: S. Maintain: S.** Sandboxing is good enough for admin scripts;
untrusted third-party code should be treated as "trusted-ish" (rhai is
memory-safe, but a script can still loop forever or OOM — use the
interrupt/limits API). Packaging: zero new deps beyond the crate; pure Rust.

### 3.2 mlua (**0.12.3**) / rlua (**0.20.1**) — verified

mlua: high-level bindings to Lua 5.5/5.4/5.3/5.2/5.1 (incl. LuaJIT) and Luau,
with **async/await** (via coroutines, any executor), serde support, vendored
static Lua builds (`vendored` feature), native Lua modules written in Rust,
and a large feature-flag matrix
(https://crates.io/crates/mlua, https://github.com/yazi-rs/mlua). rlua is the
older, lower-level, single-version binding (0.20.1; **UNVERIFIED** current
maintenance level — yazi-rs now concentrates on mlua).

**Fit:** Neovim-style extensibility if jcloud ever wants a Lua plugin
ecosystem; the `async` feature plus tokio integration makes full-app plugins
*possible* (route handlers as Lua callbacks). Cost: Lua FFI types across the
boundary, GC interacting with tokio, and a much smaller author audience than
JS. **Build: M. Maintain: M.** Sandboxing: `lua_open` sandbox + restricted
env tables is a well-trodden pattern but you build it yourself; memory limits
via `lua_gc`/alloc hooks. Packaging: `vendored` keeps the `.deb` single-
binary (static Lua); non-vendored adds a liblua5.4 dep (trivial on trixie).

### 3.3 deno_core / V8 (**deno_core 0.415.0**, verified) — full JS apps, heavy

V8 bindings (`v8` / rusty_v8) plus deno_core's ops/event-loop/module
infrastructure; deno_core does *not* include Deno's runtime (no built-in
fetch/fs — you supply ops)
(https://github.com/yfedoseev/browser_oxide/blob/main/docs/JS_RUNTIME.md).
V8 ships as **prebuilt static libs per platform** downloaded at build time
(~30 MB class; source build ~30 min; `RUSTY_V8_ARCHIVE` /
`RUSTY_V8_SKIP_DOWNLOAD` / `V8_FROM_SOURCE=1` controls
— https://docs.rs/crate/v8/152.2.0/). deno_core 0.415.0 verified on crates.io.

**Fit:** the only embedded option with real Chrome-grade JS performance and
full ES support; good for "run a user's JS transformation/automation
codebase". **But:** heavy C++ dependency in a project whose whole identity is
lightweight; per-isolate memory cost (megabytes) vs QuickJS's kilobytes;
build complexity for the `.deb` (network fetch of prebuilt V8 at build time,
or vendoring the archive); glibc-coupled prebuilt binaries are a Podman
deployment wrinkle (see §2 packaging note). A load-testing platform's ADR
captured the trade-off shape: QuickJS runtimes cost kilobytes and microseconds
to create; V8 isolates cost megabytes and milliseconds; deno_core's async
ops/event-loop model fights deterministic per-request hosting
(https://loadr.io/docs/adr/001-js-runtime.html). **Build: L. Maintain: L.**
Sandboxing: V8 isolates with heap limits + terminate; strong but you configure
it.

### 3.4 boa_engine (**0.22.0**, verified) — pure Rust JS, too slow for apps

Interpreter-only (no JIT), pure Rust, ~94–95.6% Test262 depending on the
source cited; third-party benchmarks put it ~3× slower than QuickJS-NG and
~200× slower than V8 on script-heavy work; `Context` is `!Send`; no
cross-thread interrupt; killing a Boa instance after a timeout is unsafe due
to GC/destructor issues (boa-dev/boa#3238, cited in
https://github.com/dinglebear-ai/labby/issues/168;
https://github.com/KernelErr/CatPaw/blob/main/docs/handoff/2026-10-22-next-steps/research/u11-language-framework.md —
and https://github.com/abyme-studio/bevy-ts/blob/main/docs/research/js-runtime.md
reports 228 vs QuickJS's 1227 on Boa's own V8-suite run, 2026-10). Its
attraction is supply-chain purity (no C/C++ toolchain). **Verdict for jcloud:**
only if "pure Rust JS" is a hard requirement and performance is irrelevant;
otherwise rquickjs dominates it. **Build: M. Maintain: M.**

### 3.5 quickjs via rquickjs (**0.15.0**, verified) — the pragmatic JS embed

QuickJS is a tiny C engine (~1 MB runtime, interpreter, no JIT); rquickjs
exposes it with a `futures` feature ("Rust futures can be passed to JS as ES6
Promises" — docs.rs quote via
https://github.com/infiquetra/talaria/blob/main/docs/handoff/2026-10-22-next-steps/research/u11-language-framework.md).
QuickJS is ~half the speed of jitless V8 and ~3× faster than Boa
(loadr ADR; CatPaw ADR above). Sandboxing is straightforward: per-runtime
memory limits + interrupt handler for wall-clock budgets
(https://loadr.io/docs/adr/001-js-runtime.html). The crates.io `quickjs`
crate at 0.1.0 is a different/older binding — use rquickjs.

**Fit:** same niche as deno_core but 100× lighter; good for JS config hooks
and modest automation. **Build: M. Maintain: M.** Packaging: C toolchain at
build time (quickjs is small; builds fine in the rust trixie image with
build-essential already a Build-Depends — `debian/control` verified), static
link keeps the single binary.

### 3.6 Scripting as a WASM sandbox layer

Worth noting the inversion: instead of scripting *in* the host, run the
scripting engine *in* Wasm (StarlingMonkey/quickjs-via-jco components, §1.4)
— then the wasmtime linear-memory sandbox contains the script engine itself,
not just the plugin. The Labby project describes exactly this containment
layering ("Wasm's linear-memory sandbox is a containment layer independent of
QuickJS's own native-code correctness" —
https://github.com/dinglebear-ai/labby/issues/168). For untrusted
admin-authored JS this is the strongest story, at the cost of the WASM
toolchain (jco/componentize) rather than a simple `add_dependency`.

---

## 4. Sidecar / microservice plugins

**What it is.** Plugins are separate processes (or containers) talking to
jcloud over HTTP/gRPC/Unix sockets. Nextcloud's own direction is the proof
and the cautionary tale:

- **The PHP app model maps onto this only partially.** Classic Nextcloud apps
  are in-process PHP: directory scan of `apps/<id>/appinfo/info.xml`, two-
  phase bootstrap (`IBootstrap::register` + `IBootContext::boot`), routes by
  reflection over attributes, ~35 extension points on `RegistrationContext`,
  typed event bus with priorities, durable background-job queue
  (`oc_jobs` + `reserved_at` lease), capabilities aggregated from
  `ICapability` providers, and app-store install with signature verification
  (SHA512 + cert chain + CRL)
  (https://docs.nextcloud.com/server/27/developer_manual/app_development/tutorial.html;
  findings/01-core-architecture.md in this research dir, from the NC 36
  source tree).
- **ExApps/AppAPI** is Nextcloud's answer to non-PHP apps: "ExApps are sorts
  of microservices. They can be written in any language and should be packaged
  as a Docker image"; AppAPI (a PHP app) is the orchestrator that asks Docker
  **or Podman** to pull the image, spawn a container, and launch it;
  Kubernetes support is planned; providers talk back over the Nextcloud
  network API; one container = one app instance
  (https://github.com/nextcloud/app_api/issues/693). The server admin manual
  documents the Deploy Daemon as "the way for Nextcloud to install,
  communicate with, and control ExApps", with per-daemon Podman configuration
  in `/etc/containers/containers.conf`
  (https://docs.nextcloud.com/server/stable/Nextcloud_Server_Administration_Manual.pdf, §16.1).

**What it takes to build (jcloud variant).**
- Protocol: a plugin manifest (name, version, routes, capabilities, events
  subscribed) + an HTTP contract (jcloud forwards matched requests to the
  sidecar over a Unix socket or 127.0.0.1 port; sidecar calls back into
  jcloud's OCS-style API for files/db/shares).
- Lifecycle: a supervisor in jcloud (or systemd/podman) that starts/stops/
  health-checks sidecars; the Nextcloud AppAPI Deploy Daemon is the reference
  design (same manual §16.1).
- "Apps as containers (podman exec)": jcloud already runs under rootless
  Podman; a plugin container can be launched via the Podman socket
  (`podman run`/`podman exec`), which rootless supports natively. But note
  the deployment twist: in the `.deb` + systemd story there is no container
  runtime in front of jcloud — you'd need the Podman socket available to the
  `jcloud` user, which is an operational dependency the current stack does
  not have (`CONFIG_AND_PODMAN.md` describes two *separate* deployment
  stories: systemd `.deb` and podman compose).
- Spin-like WASI apps: Fermyon Spin (**v4.4.0**, GitHub release
  2026-12-16; the crates.io `spin` 0.12.3 is an unrelated sync-primitives
  crate — verified) is a manifest-driven host for Wasm components with HTTP /
  Redis / cron / bucket triggers (`spin.toml`, `[[trigger.http]]` route →
  component) (https://spinframework.dev/v2/writing-apps,
  https://spinframework.dev/v2/triggers). jcloud could embed wasmtime and
  adopt Spin's *trigger* model as its plugin manifest without adopting the
  Spin runtime — a "spin-lite" pattern. (UNVERIFIED: whether Spin's Rust
  SDK crates are published separately; `spin-common` 404'd on crates.io.)

**Cost.** Build: **L–XL** (protocol design, supervisor, authZ of sidecar
callbacks, per-plugin isolation of config/secrets, upgrade story). Maintain:
**L** — you now operate a process fleet, not a binary. Perf: best isolation
and language freedom (any runtime, any language, real OS processes), worst
resource efficiency and latency (network hop per request; container start
seconds). **Third-party authorability: excellent** — "write an HTTP service"
is the lowest-friction contract, and it matches how modern plugin systems
(Slack, GitHub Apps, Nextcloud ExApps) actually work.

**Packaging.** `.deb` unchanged (plugins are external); under Podman, plugin
containers are additional images — this is the one option that stretches the
single-binary/single-image story into a multi-container one, exactly as
Nextcloud AIO does (https://github.com/nextcloud/all-in-one/blob/main/readme.md).

---

## 5. Compile-time trait registry ("just Rust")

**What it is.** Plugins are Rust modules in the workspace (or first-party
crates) registered at startup via trait objects (`Arc<dyn Plugin>`) or an
enum dispatch; optionally `linkme` (**0.3.40**, verified) distributed slices
for cross-crate static registration: a `#[distributed_slice]` static is
populated at *link time* from any crate in the dependency graph, no runtime
init, behaves like `&'static [T]`
(https://crates.io/crates/linkme, https://docs.rs/linkme/latest/linkme/struct.DistributedSlice.html).
This is the option PA-O1 in the planning doc.

**What it gives.**
- Zero loader, zero ABI problem, zero sandbox question (plugins are trusted
  by construction — they're Rust like the host).
- Full access to everything: actix, sqlx pools, russh, templates. A calendar
  app is just a crate that registers routes + tables + event handlers.
- linkme removes the "central list to update when a new crate joins"
  problem (https://hysenlabs.com/projects/dtolnay-linkme — third-party write-up).
- Fastest possible dispatch (enum match / vtable, no boundary crossing).
- Hot-reload: none, by definition — ship a new binary.

**What it lacks.**
- Third-party authorship requires them to build *against your workspace*
  (path/git deps on your API crate) and ship a binary you re-publish, or a
  `.deb`/cargo install that links your API crate — the release-coupling
  problem in mild form. No runtime plugin marketplace.
- No isolation: a plugin bug is a host bug (same crash surface as §2, minus
  the ABI/UB class).
- Binary size grows with every bundled plugin (fine for 3–5 first-party
  apps; fatal for an app-store model).

**Cost.** Build: **S–M** (define `Plugin` trait + registration; the hard part
is the same in every option — deciding the host API surface). Maintain:
**S** for first-party apps; **M** if third parties must compile against your
API crate (you now version a public Rust API semver-style).

**Packaging.** Perfect: single binary, no data files, no new deps. This is
the option that best preserves jcloud's identity today.

**Can a third party write a calendar app?** Yes, in Rust, in-tree or as a
git dependency — but they must accept your release train. It's "plugin
architecture" in name more than in ecosystem.

---

## 6. Comparison matrix

Scores: ✗✗ poor → ✗✓✓ excellent. Effort-to-build assumes jcloud's existing
stack (actix/sqlx/tokio) and excludes the host-API design itself (common to
all options).

| Criterion | O1 compile-time registry | O2 cdylib+libloading (abi_stable) | O3 scripting (rhai/mlua/quickjs) | O3+ deno_core/V8 | O4 WASM (wasmtime+WIT) | O4' Extism | O5 sidecar/containers |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Isolation | ✗ none (trusted Rust) | ✗ none in-process; crash kills host; no unload | ~ sandboxed engine, memory-safe, bounded by limits | ✓✓ V8 isolate + heap limits | ✓✓✓ linear memory, no ambient syscalls, per-plugin store | ✓✓ same engine, coarser API | ✓✓✓ OS process / container |
| Language support | Rust only | Rust (+C) | Rust host; Lua/JS scripts | JS/TS | Rust, JS (StarlingMonkey/jco), Python (componentize-py), others via wasip2 toolchains | any Extism PDK (~15 langs) | anything |
| Third-party authorability | poor–fair (must build against your API crate; your release train) | poor (toolchain/glibc coupling; rebuild per host) | fair (script authors, admin scope) | fair (JS authors; heavy toolchain) | good (WIT is a stable contract; WASI-2 toolchains exist) | good (PDKs) | excellent (HTTP service contract) |
| Perf overhead (non-CPU work) | none | none | low (script interp); rhai fast for its class | high (V8 per-isolate MBs) | low–none near-native; ~8–19% compute penalty measured vs Docker in cited studies; boundary marshalling on host calls | same engine as wasmtime | high (process/network hop, container start) |
| Packaging (single .deb + podman) | perfect | good (.so data files; glibc/rustc coupling) | good (static link; vendored Lua/C toolchain) | poor (30 MB+ prebuilt V8, glibc-coupled) | good (.wasm data; pure-Rust host) | good (libextism C surface; verify) | stretches story (extra images/containers; Podman socket needed in .deb story) |
| Effort-to-build | S–M | M | S (rhai) / M (mlua, quickjs) / L (deno_core) | L | L (WIT world, bindgen, lifecycle) | M | L–XL |
| Effort-to-maintain | S (first-party) / M (public Rust API) | L (ABI/versioning forever) | M | L | M (WIT is versioned; host API is a contract) | M–L (own the wire protocol; project momentum questionable) | L (process fleet, supervisor, upgrades) |
| Blocks a 3rd-party calendar app? | no, but only in-Rust authors on your train | no, but only if they match your toolchain | yes for full apps (hooks only) | partial | no | no | no |

---

## 7. Recommendation

**Recommended: hybrid, phased — O1 now, O4 (wasmtime + WIT) as the plugin
runtime, O5 later only if the app ecosystem demands non-Rust services.**

Justification tied to jcloud's constraints:

1. **O1 first is not a compromise, it's the foundation.** Every option needs
   the same host API (lifecycle, routes, DB, files, events, capabilities);
   §8 below is that API. Building it as first-party trait-object apps with
   linkme registration delivers CalDAV/CardDAV/editing parity *this quarter*
   with zero new runtime deps and a perfect packaging story — and it
   exercises the API before it becomes a contract. The planning doc's PA-O1
   and the parity inventory (§4 of PLUGIN_ARCHITECTURE.md) point the same
   way.
2. **O4 (wasmtime Component Model) is the right dynamic tier.** It is the
   only option that simultaneously gives: real isolation (linear memory, no
   ambient syscalls), a *versioned typed contract* (WIT) so plugins survive
   host upgrades — the exact problem that kills cdylib (postgres/nginx-style
   rebuild-per-release) and forces hand-rolled protocols (extism),
   near-native performance for I/O-bound work (cited studies), pure-Rust
   host deps that keep the `.deb` and trixie-slim image single-binary, and
   `.wasm` files as inert data (easy to ship, verify, signature-check —
   matching Nextcloud's app-store verification posture). Wasmtime is the
   reference Component Model implementation and every JS/Python guest
   toolchain targets it first.
3. **Extism is the fast-but-fragile alternative.** If time-to-first-plugin
   matters more than ABI durability, ship extism first and migrate to the
   WIT host later — but the zeroclaw migration story (issue #6943) and the
   hivebook health note say expect to migrate. Don't start there unless the
   schedule forces it.
4. **cdylib is rejected.** The crash-isolation and toolchain-coupling costs
   are structural, and under rootless Podman the glibc/rustc-matrix problem
   gets worse, not better. abi_stable mitigates UB but not crashes or
   deployment coupling.
5. **Scripting is a feature, not the architecture.** rhai (S effort) is
   worth adding *alongside* for admin/retention hooks — it's the cheapest
   extensibility win and its sandbox/limits story is fine for trusted-ish
   automation. It cannot carry full apps (no async, blocking engine).
6. **Sidecars last.** They're the only option that trivially supports any
   language and gives the best isolation, but they break the single-binary
   identity, add a process fleet to operate, and in the `.deb` story require
   a Podman socket jcloud doesn't have today. Revisit when a real
   non-Rust-service plugin (e.g. an ML indexer) actually appears — and even
   then, an HTTP sidecar can be implemented *on top of* the §8 host API as
   one more plugin type.

**Phasing:** P1 O1 (registry + host API + 2–3 first-party apps incl.
CalDAV) → P2 rhai hooks → P3 wasmtime+WIT dynamic tier (plugins as `.wasm`
in `/var/lib/my-jcloud/plugins`, admin enable/disable = DB rows, mirroring
Nextcloud's app model) → P4 (optional) StarlingMonkey/jco for JS authors,
sidecar bridge as an O1 plugin type.

---

## 8. Host API sketch (common to all runtime tiers)

Versioned, capability-based. A plugin declares what it needs; the host grants
only that. This is the contract a WIT world (or its cdylib/sidecar
equivalent) would expose.

```wit
version jcloud-plugin 1.0.0

package jcloud:plugin

/// Lifecycle — the host calls these in order.
interface lifecycle {
  boot: func(ctx: host) -> result<manifest>;   // advertise identity+capabilities
  shutdown: func() -> result;
}

/// What the plugin declares at boot (Nextcloud info.xml analogue).
record manifest {
  id: string,                 // unique, stable
  name: string,
  version: string,
  api-version: u32,           // must match host's supported range or be refused
  capabilities: list<capability>,  // what /status.php-style capabilities it adds
  subscriptions: list<event>,      // events it wants (host validates + grants)
  routes: list<route>,             // prefix/method contract, host registers
}

record capability { name: string, version: string }

record route { method: string, path: string, handler: func }  // opaque handle

/// Host services — imports the plugin may use, granted per capability.
interface host {
  // identity & request context
  request-id: func() -> string;
  current-user: func() -> option<string>;   // null for anonymous/WebDAV

  // filesystem — sandboxed to the plugin's granted roots
  read-file: func(path: string, max-bytes: u64) -> result<list<u8>>;
  write-file: func(path: string, data: list<u8>) -> result;
  list-dir: func(path: string) -> result<list<file-entry>>;
  stat: func(path: string) -> result<file-stat>;

  // database — plugin gets its own schema namespace / sqlite attach,
  // or a query API; prefer "plugin owns tables prefixed <plugin-id>_".
  db-query: func(sql: string, params: list<value>) -> result<list<value>>;
  db-execute: func(sql: string, params: list<value>) -> result<u64>;

  // http client (for sidecar-style or external APIs)
  http-request: func(req: http-request) -> result<http-response>;

  // events — publish/subscribe over jcloud's internal bus
  subscribe: func(event: event-name, callback: func) -> result<subscription>;
  publish: func(event: event-name, payload: list<u8>) -> result;

  // background jobs — durable, lease-based (oc_jobs analogue)
  schedule-job: func(job: job) -> result<job-id>;   // host persists across restarts

  // quota + accounting
  usage-delta: func(bytes: i64) -> result;
}

world jcloud-plugin {
  import host;
  export lifecycle;
}
```

Mapping to Nextcloud's ~35 `RegistrationContext` extension points
(findings/01): `routes` ≈ route collection; `subscriptions` ≈ event
listeners; `capabilities` ≈ `ICapability` providers; `manifest` ≈
`info.xml` + `appinfo`; `schedule-job` ≈ `oc_jobs`; settings/dashboard/
navigation are a second-tier interface (`ui { nav-entry, settings-panel,
dashboard-widget }`) added once the core works — they need template/asset
conventions that fit askama+HTMX (e.g. plugin ships a fragment or an
iframe-equivalent page under `/apps/<id>/`, mirroring Nextcloud's
`/index.php/apps/<id>/` URL convention — verified pattern in the NC dev
manual tutorial).

**Versioning rule (critical, learned from §2):** the host publishes
`api-version`; a plugin whose `api-version` is outside the host's supported
range is refused at load with a clear error (postgres `PG_MODULE_MAGIC` /
nginx version-check discipline, redis `RMAPI_FUNC_SUPPORTED` optional-API
guards). With WIT this is free — old components keep working against new
hosts; with cdylib/sidecar it must be hand-built.

**Deployment mapping:**
- `.deb`/systemd: plugins in `/var/lib/my-jcloud/plugins/*.wasm` (wasm) or
  built-in (O1); enable/disable is a DB row (Nextcloud's `oc_appconfig`
  pattern); signature verification on upload (Nextcloud app-store model:
  SHA512 + cert chain).
- Podman: same paths inside the container's `/data` volume — nothing in the
  image changes; plugin `.wasm`s are data, so the trixie-slim runtime image
  needs no new packages (true for wasmtime/rhai/mlua-vendored/quickjs-static;
  **deno_core would add a V8 archive fetch to the build stage** — another
  reason it loses).

---

## 9. Source list

Fetched/verified 2026-12-24:

- Component Model & Wasmtime: https://component-model.bytecodealliance.org/ ·
  https://component-model.bytecodealliance.org/running-components/wasmtime.html ·
  https://component-model.bytecodealliance.org/print.html ·
  https://docs.wasmtime.dev/api/wasmtime/ ·
  https://rust-lang-nursery.github.io/rust-cookbook/wasm/component.html ·
  https://tartanllama.xyz/posts/wasm-plugins/
- Extism: https://extism.org/docs/questions/ ·
  https://extism.org/docs/concepts/plug-in/ ·
  https://extism.org/docs/quickstart/plugin-quickstart/ ·
  https://crates.io/crates/extism ·
  https://hivebook.wiki/wiki/extism-cross-language-webassembly-plugin-system ·
  https://github.com/zeroclaw-labs/zeroclaw/issues/6943 ·
  https://docs.fluentci.io/guides/components/
- StarlingMonkey / jco: https://github.com/bytecodealliance/starlingmonkey-ng ·
  https://bytecodealliance.github.io/StarlingMonkey/ ·
  https://bytecodealliance.github.io/jco/ ·
  https://bytecodealliance.org/articles/five-ways-of-looking-at-jco-part-1
- Native ABI: https://docs.rs/crate/abi_stable/latest ·
  https://nullderef.com/blog/plugin-start/ ·
  https://raw.githubusercontent.com/rexlunae/RustyClaw/main/docs/PLUGIN_ARCHITECTURE.md ·
  https://docs.rs/crate/ghost-cell/latest · https://dl.acm.org/doi/10.1145/3473597
- Module-ABI priors: https://www.postgresql.org/docs/current/xfunc-c.html ·
  https://www.postgresql.org/docs/current/extend-pgxs.html ·
  https://www.getpagespeed.com/server-setup/nginx/nginx-module-version-mismatch ·
  https://mailman.nginx.org/pipermail/nginx/2019-November/058735.html ·
  https://changelogs.ubuntu.com/changelogs/pool/main/n/nginx/nginx_1.28.3-2ubuntu1.12/changelog ·
  https://redis.io/docs/latest/develop/reference/modules/ ·
  https://github.com/redis/redis/blob/a4bb3543834eb6a0625fb77f182d424a7a05c1c0/src/redismodule.h ·
  https://supabase.com/docs/guides/self-hosting/custom-postgres-extensions
- Scripting: https://rhai.rs/book/about/features.html ·
  https://rhai.rs/book/print.html · https://crates.io/crates/rhai ·
  https://crates.io/crates/mlua · https://github.com/yazi-rs/mlua ·
  https://docs.rs/crate/v8/152.2.0/ ·
  https://github.com/yfedoseev/browser_oxide/blob/main/docs/JS_RUNTIME.md ·
  https://loadr.io/docs/adr/001-js-runtime.html ·
  https://github.com/dinglebear-ai/labby/issues/168 ·
  https://github.com/KernelErr/CatPaw/blob/main/docs/handoff/2026-10-22-next-steps/research/u11-language-framework.md ·
  https://github.com/abyme-studio/bevy-ts/blob/main/docs/research/js-runtime.md
- Sidecars / Nextcloud apps: https://docs.nextcloud.com/server/27/developer_manual/app_development/tutorial.html ·
  https://nextcloud.com/blog/nextcloud-app-development-beginners-guide/ ·
  https://github.com/nextcloud/app_api/issues/693 ·
  https://docs.nextcloud.com/server/stable/Nextcloud_Server_Administration_Manual.pdf ·
  https://github.com/nextcloud/all-in-one/blob/main/readme.md ·
  https://spinframework.dev/v2/writing-apps ·
  https://spinframework.dev/v2/triggers ·
  https://spinframework.dev/v2/manifest-reference
- linkme: https://crates.io/crates/linkme ·
  https://docs.rs/linkme/latest/linkme/struct.DistributedSlice.html ·
  https://hysenlabs.com/projects/dtolnay-linkme
- Performance studies: https://www.opencloudification.com/wp-content/uploads/2025/07/comparative_study_WA_runtimes.pdf ·
  https://dl.acm.org/doi/10.1145/3712197 ·
  https://leeky.me/publications/hybridserve.pdf ·
  https://dl.acm.org/doi/10.1145/3714465

Version verification (crates.io API, 2026-12-24): wasmtime 52.0.1,
wasmtime-wasi 52.0.1, wasmer 7.6.0, wasmer-wasix 0.706.0, extism 1.42.0,
extism-pdk 1.4.1, libloading 0.9.1, abi_stable 0.11.3, ghost-cell 0.2.6,
rhai 1.27.0, mlua 0.12.3, rlua 0.20.1, deno_core 0.415.0, boa_engine 0.22.0,
rquickjs 0.15.0, linkme 0.3.40, wit-bindgen 0.64.1, wasmparser 0.264.0.
fermyon/spin v4.4.0 (GitHub, 2026-12-16); starlingmonkey-ng latest release
2026-11-24 (GitHub). `starlingmonkey` and `spin-common` are not on crates.io
(404 verified).