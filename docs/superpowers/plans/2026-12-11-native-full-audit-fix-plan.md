# Native Full Audit and Fix Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Audit every line of the native Rust code (`src/*.rs`, 36 files) and fix every confirmed defect, with a failing-test-first step and a self-check for each task.

**Architecture:** Keep the single binary crate, Win32 message loop, and existing module boundaries. Fix defects at their source module; group mechanical findings (missing `SAFETY:` comments, cast lints, bare `#[allow]`) into single tasks instead of per-line churn. No redesign, no new dependencies unless a task states one.

**Tech Stack:** Rust edition 2024, `windows`/`windows-sys`/`windows-core` 0.101.0 (git rev pinned in `Cargo.lock`), reqwest blocking + rustls, serde/serde_json/serde_yaml, roxmltree, image (jpeg/png).

**Spec:** User request of 2026-12-11 (full line-by-line native audit + fix plan + self-check). Prior audits `AUDIT.md` and `AUDIT_FINDINGS.md` (untracked, stale line numbers) and plan `docs/superpowers/plans/2026-12-08-audit-follow-up.md` (all tasks done) are inputs to cross-check, not sources of truth; every finding below was re-verified against the current tree.

## Global Constraints

- Never change the app version in `Cargo.toml` (currently `0.0.1`).
- English for committed repository content and commit messages; `README_vn.md` and Vietnamese UI strings are the only exceptions. Update `README.md` and `README_vn.md` together when user-facing behavior changes.
- Run `.\scripts\check.ps1` before committing Rust changes (fmt `--check`, clippy `--locked --all-targets -D warnings`, `cargo test --locked`, `cargo build --locked`).
- Be concise and complete; do not repeat existing information; fix the cause, not the symptom count.
- Production code stays panic-free on external input: no `unwrap()` in production code (verified 0 today — keep it 0), every intentional `expect` carries a message with the relevant values.
- Every `unsafe` block carries a `// SAFETY:` comment stating the actual invariant; every `unsafe fn` carries a `# Safety` doc section. `unsafe_op_in_unsafe_fn = warn` stays enabled in `Cargo.toml`.
- Fix a lint rather than silencing it; where silencing is right, use `#[expect(clippy::…, reason = "…")]` on the narrowest item, or one `[lints]` entry in `Cargo.toml` for a crate-wide idiom (casts in Win32/DPI code).

## Review Focus

- Hostile or malformed external input (release feed, lyric provider responses, settings file, registry, window messages) must never panic, allocate unboundedly, or reach a download/execute path unvalidated.
- Thread-spawn or timer-registration failure at runtime must degrade (log + retry/skip) instead of panicking the UI thread.
- Undocumented ordinal FFI (`dark_scrollbar.rs`) and every `transmute` must have a written invariant and a fail-closed check before first call.
- GDI/COM handle ownership must hold on every early-return and error path, including modal loops.
- Lock-poisoning handling must be one convention everywhere; a panicked holder must not cascade into a UI-thread panic or a blank panel.

## Decisions (2026-12-11, deep-dive round)

Recorded by the user after empirical re-verification (YAML alias expansion measured on the pinned `serde_yaml` 0.9.34; signing status grepped across `.github/`; CNG ECDSA surface checked in the pinned `windows-sys` sources):

1. **F41 fix = ECDSA detached signature, not Authenticode.** Release binaries are unsigned today (no `signtool`/certificate step anywhere in `.github/`), so a WinTrust gate would need a purchased certificate first. Chosen instead: the release workflow signs the exe SHA-256 with an ECDSA P-256 key (GitHub Actions secret), the app embeds the public key (CNG `ECCPUBLICBLOB`) and verifies with `BCryptVerifySignature` — the `Win32_Security_Cryptography` feature is already enabled (`Cargo.toml:37`), so **zero new dependencies and no `Cargo.toml` change**. Honest limit: a key in Actions secrets raises the bar against token compromise (attacker needs a second exfiltration step) but does not stop an attacker who already owns CI.
2. **F59/F09 poison policy = recover + log once.** `into_inner()` recovery for the simple-data locks (media state/commands/mailbox, provider statics, accessibility `Data`), one log line per process on first sighting. Fail-fast panic was rejected: a worker panic must not kill the overlay, and `close()` (F54) acquiring the lock in `Drop` must never panic. T3 (accessibility) and T16 (media/provider) implement the same policy.
3. **F42 confirmation = first-idle-tick flag.** The new version writes `confirmed_tag` after its first successful present; `.old` is deleted only when confirmation matches the applied tag. (Survival-window and keep-forever variants rejected as unnecessary complexity/disk cost.)
4. **Scope = all 67 findings** (T1–T17 as written), not Must-only.

Severity calibration from the deep dive (attacker/source model per finding): F55/F56 are remotely reachable through user-submitted LRCLIB lyrics — no account compromise needed; F41 is supply-chain (GitHub token); F40 (feed dates are GitHub-generated) and F31 (HKCU value) need a compromised repo or corrupt local state, so they are **robustness-Must** (wedge/abort-loop prevention, trivial fixes) rather than practically exploitable; F15 requires a same-integrity window sending crafted messages (crash only); F26/F27/F42/F54 need no attacker at all.

## Baseline evidence (2026-12-11, this tree, before any fix)

| Check | Command | Result |
|---|---|---|
| Format | `cargo fmt --check` | exit 0 |
| Lint (project policy) | `cargo clippy --locked --all-targets -- -D warnings` | exit 0 |
| Tests | `cargo test --locked` | **606 passed, 45 ignored, 0 failed** (53.23 s) |
| Pedantic sweep (info only) | `cargo clippy --locked --all-targets -- -W clippy::pedantic` | 2291 hits, 42 distinct lints; cast family 1605, `borrow_as_ptr` 261 (see Task 9) |

Cross-checks over `src/*.rs` (production = before first `#[cfg(test)]`):

- Production `unwrap()`: **0** (independently proven by `unwrap_used = warn` in `Cargo.toml` + `allow-unwrap-in-tests = true` in `clippy.toml` + clippy `-D warnings` exit 0). Production `panic!`/`unreachable!`: **0**. Production `expect(`: **11** sites, each direct-read verified — `media.rs:175,638,691,714`, `compact_glow.rs:146,152`, `lyric_search.rs:286,364`, `lyric_provider.rs:203`, `window.rs:229`, `window_chrome.rs:521` (see findings). Test code holds the remaining ~48.
- `unsafe {` blocks: ~460 total; production blocks without a `SAFETY:` comment within the previous 4 lines: **143**, concentrated in `window.rs` (53) and `lyric_search.rs` (45) (see F-…).
- `std::mem::transmute`: **6** sites — `dark_scrollbar.rs:39,61,62,64,70` (ordinal FFI) and `lyric_search.rs:4557`.
- `#[allow(…)]`: **22** sites, all without `reason =` — 11× `clippy::too_many_arguments`, 5× `dead_code`, 5× `non_snake_case`, 1× in `text.rs` group (counted in the 11).
- `TODO`/`FIXME`/`XXX`/`HACK`: **0**.
- Existing `SAFETY:` comments: 63.

## Coverage ledger (every file read 1..EOF, no gaps)

<!-- Filled from agent reports; each row: lines read, chunk ranges, auditor group. -->

| File | Lines | Read | Group |
|---|---|---|---|
| `src/accessibility.rs` | 1141 | 1–1141 (1–600, 601–1141) | G7 |
| `src/animation.rs` | 881 | 1–881 (1–600, 601–881) | G4 |
| `src/autostart.rs` | 222 | 1–222 | G8 |
| `src/canvas.rs` | 900 | 1–900 (1–600, 601–900) | G7 |
| `src/clock.rs` | 194 | 1–194 | G8 |
| `src/compact.rs` | 1159 | 1–1159 (1–600, 601–1159) | G4 |
| `src/compact_glow.rs` | 483 | 1–483 (single chunk) | G4 |
| `src/dark_scrollbar.rs` | 123 | 1–123 (also coordinator full read) | G8 |
| `src/display.rs` | 144 | 1–144 | G8 |
| `src/fullscreen.rs` | 360 | 1–360 | G8 |
| `src/geometry.rs` | 317 | 1–317 | G8 |
| `src/hotkey.rs` | 144 | 1–144 | G8 |
| `src/hover.rs` | 232 | 1–232 | G8 |
| `src/i18n.rs` | 848 | 1–848 (1–600, 601–848) | G7 |
| `src/island_surface.rs` | 186 | 1–186 | G8 |
| `src/lyric_provider.rs` | 1761 | 1–1761 (1–600, 601–1200, 1201–1761) | G5 |
| `src/lyric_search.rs` | 5965 | 1–5965 (600-line chunks to EOF; tests 2534–5965) | G3 |
| `src/lyrics.rs` | 899 | 1–899 (1–600, 601–899) | G5 |
| `src/main.rs` | 91 | 1–91 | G8 |
| `src/media.rs` | 2485 | 1–2485 (600-line chunks to EOF) | G5 |
| `src/native_ui.rs` | 2349 | 1–2349 (600-line chunks to EOF) | G6 |
| `src/net.rs` | 287 | 1–287 | G5 |
| `src/player.rs` | 3342 | 1–3342 (600-line chunks to EOF) | G4 |
| `src/preferences.rs` | 5983 | 1–5983 (600-line chunks to EOF, tests from 2697) | G2 |
| `src/presentation.rs` | 157 | 1–157 | G8 |
| `src/quick_menu.rs` | 397 | 1–397 | G8 |
| `src/render.rs` | 975 | 1–975 (1–600, 601–975) | G4 |
| `src/settings.rs` | 816 | 1–816 (1–600, 601–816) | G7 |
| `src/sha256.rs` | 82 | 1–82 | G5 |
| `src/text.rs` | 2018 | 1–2018 (1–600, 601–1200, 1201–1800, 1801–2018) | G7 |
| `src/theme.rs` | 114 | 1–114 | G8 |
| `src/tray.rs` | 103 | 1–103 (also coordinator full read) | G8 |
| `src/tray_icon.rs` | 200 | 1–200 | G8 |
| `src/update.rs` | 2950 | 1–2950 (600-line chunks to EOF) | G6 |
| `src/window.rs` | 5699 | 1–5699 (600-line chunks to EOF; tests 3200–5699) | G1 |
| `src/window_chrome.rs` | 825 | 1–825 (1–600, 601–825) | G6 |
| **Total** | **44832** | **1–44832 across G1–G8 (no gaps)** | |

Plus `Cargo.toml` (60 lines) and `clippy.toml` read in full (G8, manifest section).

## Findings

<!-- Severity: Must = bug, soundness hole, reachable panic, security path. Should = real cost, works today. Consider = style/polish grouped. Every finding: file:line, rule, consequence, fix. Must-fix items are re-verified by direct read before this plan is finalized. -->

Finding IDs are stable across groups. `[verified]` = re-read directly by the coordinator after the group report; others are group-reported and get the same direct-read check before their task starts.

### F01 — `unsafe` blocks without `// SAFETY:` (all groups) `[verified for G7 scope]`

**Severity:** Should overall; the specific blocks listed under F02/F03-style items are Must where the invariant is both missing and load-bearing. **Rule:** project rule + rust-review Correctness ("every `unsafe` block carries a `// SAFETY:` comment stating the actual invariant"). **Evidence (G7):** `text.rs:356,369,384,387,430,865` (the 863 comment covers only the flush, not the DIB slice at 865); `accessibility.rs:32,37,43,155,196,199,284,320,350,358,363,479,524` (the load-bearing comment at 339 is unlabeled); test-only `text.rs:1555,1640`, `settings.rs:564,565,758,772,794`. Crate-wide count of production blocks with no `SAFETY:` within 4 preceding lines: 143 (`window.rs` 53, `lyric_search.rs` 45, rest ≤9 each). **Fix:** one `// SAFETY:` line per block stating the concrete invariant (owned DC/font, allocation outlives subclass, `PostMessageW` is asynchronous); no code change. **Task:** T2.

### F02 — `accessibility::Host` subclass lifetime is an unenforced thread invariant `[verified]`

**Severity:** Must. **Rule:** soundness — a safe type must not permit undefined behavior through any sequence of safe calls (`Arc::from_raw` contract). **Evidence:** `accessibility.rs:187-206` (`Host` is auto `Send + Sync`; `SetWindowSubclass` at 200 stores `Arc::as_ptr(&data)`, result ignored), `:314-324` (`Drop` ignores `RemoveWindowSubclass` result at 321), `:326-364` (callback reconstructs the `Arc` at 340-343 relying on the comment at 339). Moving a `Host` to another thread and dropping it there is legal safe code today; if removal then fails silently, the subclass keeps pointing at freed `Arc` storage and the next `WM_GETOBJECT` is a use-after-free. **Fix:** make `Host` `!Send`/`!Sync` (`PhantomData<*mut ()>`), check both subclass calls, log failure. No current app path moves `Host` off the UI thread (created at `window.rs:240` on the loop thread) — the defect is that the type does not enforce it. **Task:** T3.

### F03 — Unchecked `SelectObject` results in text font handling `[verified, downgraded Must→Should]`

**Severity:** Should (group agent rated Must; coordinator downgrades: consequence on reachable paths is a leaked selected font or stale-font metrics, not UB, because a failed `SelectObject` of a just-created font requires an already-invalid DC). **Evidence:** `text.rs:337-339` (`label_font`), `:357-359` (`label_advance`), `:369,431` (`label_mask`), `:1115-1117` (`pick_font`), `:475`; contrast checked sites at `text.rs:456,728`. **Fix:** treat null/`HGDI_ERROR` previous as a miss — skip candidate / return `0.0` / `None`. **Task:** T5.

### F04 — GDI font left selected on early returns `[G7]`

**Severity:** Should. `text.rs:740-803,805-826,828-858`: `draw_time`/`draw_date`/`draw_seconds` never restore the previous font on the normal path; early exits at 782-784, 818-821, 834, 841 return with the suffix/time font selected. Today this is safe only because every entry point re-selects first and `Drop` restores (957) before deleting fonts. Same fragility in `label_mask`: a panic inside 364-434 unwinds past the restore at 430-433, leaking the label `HFONT`. **Fix:** RAII guard restoring the previous font (and `SetTextCharacterExtra(0)` in `draw_date`) on drop. **Task:** T5.

### F05 — Silent GDI failures in `text.rs` `[G7]`

**Severity:** Should. `text.rs:1014` (`install_fonts` swallows write errors), `:1039` (`create_fonts` collapses all failures to one string), `:1176,1185,1194` (`text_extent`/`text_metrics`/`draw_text` ignore returns — failure indistinguishable from empty text). **Fix:** log/`debug_assert!` on failure; name the failed font in the error. **Task:** T5.

### F06 — `install_fonts` staleness check is byte-length only; non-atomic write `[G7]`

**Severity:** Should. `text.rs:1011-1015`: same-length upgraded font never rewritten; concurrent instances can tear the file. House pattern is temp+rename (`settings.rs:311-316`). **Fix:** hash-compare embedded bytes, or temp+rename. **Task:** T5.

### F07 — Canvas caches: count-bounded, not byte-bounded; failure poisoning `[G7]`

**Severity:** Should. `canvas.rs:51-73`: clear-all at >800 masks / >4000 widths (ceilings 801/4001 entries), but entry bytes scale with caller-controlled text length; >800-line working sets re-render through GDI every frame. `width()` caches the `0.0` font-failure result (67-71) until eviction; `mask()` does not (asymmetric). `width()` also allocates a key `String` on hits. **Fix:** byte-budget eviction or at minimum do not cache zero-width failures. **Task:** T6.

### F08 — Scale invariant divergence: `Painter` vs `TextLayer` `[G7]`

**Severity:** Should. `canvas.rs:42-49` stores raw scale; `text.rs:438` clamps to ≥0.5. Below 0.5 (and for non-finite), geometry and supersampling silently disagree. **Fix:** sanitize once in `Painter::new`, pass the same value down. **Task:** T6.

### F09 — Poisoned accessibility `Data` lock fails silently forever `[G7]`

**Severity:** Should. 19 sites in `accessibility.rs` swallow `lock()` failure (208, 231, 240, 244-249, 251, 273, 291, 301, 316, 380, 399, 437, 467-469, 488, 543, 563, 612, 634, 656), including `Drop` at 316 skipping `alive=false`. Not recovering is safe; total silence is the defect. **Fix:** log once on first poison sighting. **Task:** T3.

### F10 — `BoundingRectangle` ignores hidden/dead state `[G7]`

**Severity:** Should. `accessibility.rs:541-557` returns rects for hidden/destroyed elements via `.ok()` at 542, unlike `Navigate`/`SetFocus`/`ElementProviderFromPoint`. **Fix:** same `!alive || hidden → UNAVAILABLE` guard. **Task:** T3.

### F11 — Empty `APPDATA` produces a relative settings path `[verified]`

**Severity:** Should. `settings.rs:443-446`: `var_os("APPDATA")` → `Some("")` yields relative `HiyoDyna/settings.ini` under the CWD for load, save, and the `.bak` rename. **Fix:** `.filter(|v| !v.is_empty())`. **Task:** T7.

### F12 — `save_to`: no flush before rename; shared temp name `[G7]`

**Severity:** Should (durability) / Consider (temp collision). `settings.rs:305-318`: temp+rename protects concurrent readers (verified), but no `FlushFileBuffers` before rename (power-loss can expose empty file) and concurrent saves share one temp path (spurious `NotFound` rename failure). **Fix:** sync before rename if power-loss durability is required; unique temp name (pid+counter). **Task:** T7.

### G7 Consider batch (grouped, one task)

- `text.rs:502-542`: `update_in` advances the cache key even when the draw fails — transient scratch failure blanks the clock until the next minute/day boundary. Only advance on `Some`.
- `canvas.rs:238-263`: ellipsis binary search assumes width monotonicity (kerning); if even `…` exceeds the rect, the truncated string is drawn and clipped. Verify final candidate, else draw empty.
- `accessibility.rs:272-289`: `Host::activate` lacks the 16-action cap enforced in `send`/`SetFocus` (403, 583). Add for symmetry.
- `accessibility.rs:527-533`: `GetRuntimeId` reports allocation failure as `E_NOTIMPL` (use `E_OUTOFMEMORY`); `id as i32` wraps above `i32::MAX` (internal ids small; use `try_from`).
- `text.rs` int-cast edges (`976-977`, `836/849/853`; `canvas.rs:201-215`): currently unreachable (DPI/clock-bounded, float casts saturate); `saturating_add` at `create_scratch_bitmap` opportunistically.
- Undocumented slice-length contracts (`text.rs:1384-1387,1262,1324`; `canvas.rs:143-144,225,359`): all in-crate constructors uphold them; add `debug_assert_eq!`.
- `#[allow]` without reason (see F22 group): `text.rs:1206,1223,1328,1357`, `accessibility.rs:417,485,609,644,654` (trait-dictated names).
- Globe import `accessibility.rs:11` (`Accessibility::*`): only external-crate glob in G7 scope; enumerate or comment.
- `i18n.rs:421-457`: `provider_error_in` recursion depth bounded by input length (≥28 bytes stripped/level); cap depth at 1. `i18n.rs:507-517`: whitespace-only shortcut renders blank hint; trim-check.
- `settings.rs`: case sensitivity inconsistent (`language=VI` parses, `motion=FAST` defaults); duplicate keys last-wins undocumented; `top_gap as i32` lossy for non-discrete values (internal values only 0/8/16); whole-file `read_to_string` uncapped (cap the read).
- `transport(kind: i32)` at `accessibility.rs:284`/`canvas.rs:284`: magic 0/1/2 — enum would be clearer (Consider only; call sites are named).
- Test gaps (G7): scratch-failure paths in `text.rs`; subclass-callback and `ComApartment` S_FALSE in `accessibility.rs`; `BoundingRectangle`/`Navigate`/queue-full; `settings.rs` duplicate-key/CRLF/empty-file; canvas eviction thresholds and scale<0.5. The two canvas timing tests are `#[ignore]`d, so cache-thrash regressions cannot fail CI.

### G7 already-good (keep)

`canvas.rs` proves fast paths against scalar references exhaustively (256 alphas, lookup equivalence, grapheme boundaries). `accessibility.rs` raises focus events after lock release and rolls back `SetFocus` queue state on `PostMessageW` failure. `settings.rs` is tolerant and non-destructive (per-key fallback, `.bak` preservation, save-failure keeps old file — all test-verified). `i18n.rs` catalog makes missing translations compile errors; inserted values are never re-parsed.

### G7 AUDIT.md verification

Canvas thresholds: substance true, citation wrong (`>800` clear at `canvas.rs:54-56`, `>4000` at 68-70; bound is count-only — see F07). Settings temp+rename: substance true, lines wrong (now `settings.rs:311-316`; 269-293 is `load_from`). GDI discipline: normal paths and `Drop` order correct, but `draw_*` early returns abandon the selected font (F04), so the AUDIT.md claim is overstated. `GdiFlush` correctly precedes both DIB reads (384-386, 863-865) — verified.

### F13 — Tab handler divides/modulos by zero on empty order `[verified]`

**Severity:** Must. **Rule:** reachable panic on the UI thread; a panic unwinding through an `extern "system"` window proc aborts the process. **Evidence:** `preferences.rs:1813-1824` — `order.retain(...)` at 1813 can empty the list (every handle null/disabled after a creation failure; creation results are unchecked, F14), then `% order.len()` (1820-1821) and `order.len() - 1` (1822) run unchecked, and `order[next]` is indexed at 1829/1835. **Fix:** `if order.is_empty() { return false; }` after the retain. **Task:** T4 (failing test: Tab with a disabled-only order must return unhandled, not panic).

### F14 — `preferences::show` ignores FFI status; inconsistent error-path cleanup `[G2]`

**Severity:** Should (items rise to Must-adjacent where noted). **Evidence:** unchecked `RegisterClassW` (1342), `GetCursorPos`, every child `CreateWindowExW`, `SetWindowSubclass`, `SetTimer(UPDATE_POLL)`, `ShellExecuteW`, all `PostMessageW` (1331, 1342, 1433-1481, 1493, 1680-1695, 2142-2160, 329, 1840-1853, 2343, 2373, 2444-2451, 2455, 2495). Concrete harms: failed subclass → native BUTTON painter fights the owner-draw raster; failed `SetTimer` → update poll silently dead; failed `PostMessageW` at 2455 → shortcut stuck on "Applying shortcut..." forever (state set at 2421-2425 assumes delivery); unchecked `CombineRgn` (2231) → empty region + `entry.clip` marked set → permanently invisible button. Cleanup: the `WindowSurface::new()` failure arm (1373-1376) omits `UnregisterClassW` present in sibling arms; unchecked `SetWindowLongPtrW` (1410) can strand the `Box::into_raw` (1408) leak; success path never unregisters the class (bounded one-class leak). Errors are bare `String`s (1359, 1370, 1375, 1971) with `GetLastError` never captured. **Fix:** check each creation/subclass/timer/post, capture `last_os_error()` before cleanup clobbers it, symmetric `UnregisterClassW` on every failure arm, free the box if `SetWindowLongPtrW` fails; set "Applying shortcut..." only after successful post. **Task:** T4.

### F15 — Crafted-message surface: null `lParam` derefs, unbounded raster allocation, accidental footer-ID logic `[verified]`

**Severity:** Should (crash/abort reachable by any same-integrity window via `SendMessage`; no privilege boundary crossed, hence not Must). **Evidence:** unchecked derefs at `preferences.rs:2021` (`MINMAXINFO`), `:2325` (`DRAWITEMSTRUCT`), `:2656` (`GWLP_USERDATA` in `position_in_work_area`), `WM_PRINTCLIENT` forwarding `wparam` as `HDC` (321-322, 355); raster extent at 509-510 uses plain `i32` subtraction (debug overflow panic / release wrap) feeding unbounded `vec!` at 552 (mirrored at 2659-2662); footer IDs 1-3 reach the controls lookup via `saturating_sub(100)` at 2407 and 2466, which yields index 0 and works only because `controls[0]` (Accent: Ice) currently has `action == None`. **Fix:** null-check `lParam`/userdata before deref; `saturating_sub(...).clamp(0, 8192)` for rasters; `id >= 100` guard before the controls lookup. **Task:** T4.

### F16 — Native checkbox state desync; silent `reflow`; `zip` truncation `[G2]`

**Severity:** Should. Clicking toggles the native `BS_CHECKBOX` before `WM_COMMAND`; `update_controls` only emits `BM_SETCHECK` on model change (847, 857, 1522-1524), so a rejected/no-op command (re-clicked pill, failed autostart, lost post) leaves UIA/native check state diverged from the model raster until the next real change. `reflow` errors are swallowed at 2331, 2368, 2053-2055 (old painter + new logical size, no log). `update_controls` zips by index (834-860) and silently truncates on shape mismatch; action controls are skipped and only refreshed via the separate `refresh_local` call every prod caller happens to make. **Fix:** resync choice controls from the model after applying updates; log `reflow` errors (`eprintln!`); `debug_assert_eq!` on control-list lengths. **Task:** T8.

### G2 Consider batch

- Dead/premature: `client_outer_size` (1957-1961; `unsafe fn` with no unsafe ops, ignored `dpi`), `SettingsLayout::text_scale` (87-89) — delete both, inline `(width_px, height_px)`.
- Dead clip save/restore in `WM_PAINT` (2598-2610): assigned and restored with nothing drawn between; scrollbar drawn unclipped.
- Unchecked indexing `SettingsSection::ALL[index]` (96) and `state.controls[index]` (387, in `reveal_control`): change `section_rect(usize)` to take `SettingsSection`.
- Glob imports at 15, 22 (`windows_sys` surfaces): explicit lists or one scoped allow with reason.
- Three hand-maintained `TrayCommand` classification matches (257-276, 277-301, 538-547) already drifting (test fixture at 3373-3396 diverges): one `classification()` consumed everywhere.
- Row-position patchwork in `controls_with_autostart` (1084-1153, debug-only guard 1262-1266); `proc`/`show` also exceed `too_many_lines`: write final `y` at each `add`, extract `proc` arms.
- Magic `0x0d` at 1438 is `SS_OWNERDRAW`; section bottom 1312 vs card end 1304 leaves unexplained trailing scroll range.
- `bool` params at `show` (1309-1313): `ShortcutAvailability` enum (lenient call; named-option only).
- G2 `unsafe`/SAFETY: zero production `SAFETY:` comments (only test 3768); 23 production `unsafe` sites listed in F01 group (304…2277) plus `# Safety` needed on `unsafe fn`s at 1612, 1677, 1700, 1884, 1913, 1963, 2007, 2038, 2078. Load-bearing invariants verified real (UI-thread affinity, `WM_NCDESTROY` clears `WINDOW` at 2288-2294 before `Box::from_raw` at 2284).
- Test gaps: empty-order Tab (F13), failed-post Apply, null-`lParam` messages, rejected-command resync, close-reopen singleton cycle; brittle magic test indices `controls[43]`, raster IDs 126/143.

### G2 already-good (keep)

Borrow discipline around synchronous re-entry (`refresh_local` collect-then-call 1612-1674; region cache take-out in `position_controls` 2173-2175/2250); GDI region ownership exact (scratch retained, copy transferred, delete only on failure 2229-2239); raster cache key completeness + per-ID bound with `Arc::ptr_eq` reuse test; geometry clamps tested at synthetic DPI/negative origins. G2 clean categories: no `HashMap`, no `#[allow]`, no `&String`/`&Vec`, no runtime `+` concat, no `transmute`, no `unsafe impl Send/Sync`. AUDIT.md's "every FFI call checks status / no leaks" claim is stale for this file (see F14).

### F17 — Player artwork crossfade pops on rapid A→B→C `[verified]`

**Severity:** Should (visible defect). `player.rs:728-768`: on A→B, outgoing A is drawn opaque (761) while B fades in; if C arrives mid-fade, `artwork_outgoing` becomes B (738-739) drawn opaque again and the fade restarts — A vanishes instantly and the composite jumps. **Fix:** small layer stack (snapshot current composite like `compact::Presentation::layers`) or blend B at its current alpha on interruption. **Task:** T9 (test: A→B→C mid-fade composite continuity).

### F18 — Optimistic toggle grace leaks across a track change `[verified]`

**Severity:** Should. `player.rs:183-206` applies the pending toggle (mutating `next.playing` at 190 and the timeline from the *old* snapshot at 193-201) before the key-change reset at 215-217 clears it. One snapshot shows the new track paused/playing wrongly with a foreign timeline position. **Fix:** at top of `refresh`, `if next.key != self.key { self.pending_toggle = None; }` before applying grace. **Task:** T9.

### F19 — Compact crossfade/pulse ignore reduced motion `[verified]`

**Severity:** Should (accessibility inconsistency). `compact.rs:109-117` (`mix`) and `:10-16` (`wait_pulse`) never consult `animation::reduced_motion()`, unlike the shape spring, artwork fade (`player.rs:735`), glow sweep, and player scroll. **Fix:** clear `previous` in `update` when reduced; `wait_pulse` returns 1.0 when reduced. **Task:** T9.

### F20 — Latent non-finite/invalid-input hardening batch (player/glow/animation/render) `[G4]`

**Severity:** Should (latent; upstream validators hold today). Items: seek clamps panic on NaN/negative `Timeline.duration` (`player.rs:463,426-432` — add the `position_at`-style finite/`>0` guard at `set_seek_preview`); `LyricEdgeFade` assumes exact buffer length (`player.rs:1339-1360,1375` — `get()` rows or early-return); glow phase poisoned to NaN by huge finite `elapsed` and never reset (`compact_glow.rs:15-33` — clamp elapsed like `animation::advance`); glow/render non-finite `scale`/shape/`compact_mix` guards (`compact_glow.rs:71-98`, `render.rs:49-94`); unvalidated `SpringTuning` (response 0 → ω=∞, NaN → never settles, `animation.rs:176-193,250,340-341` — sanitize in `new_with_tuning`/`set_tuning`); static overshoot minimum can prevent settling for targets below COMPACT (`animation.rs:301-326` — per-axis `min` follows target like `max` does). **Task:** T9.

### F21 — Dead production helper `render::render_frame` `[G4]`

**Severity:** Consider→small Should. `render.rs:32-47` is `#[allow(dead_code)]` (with reason comment) but is `pub(crate)`, not a public API; only `render.rs` tests call it (728, 738, 749, 762, 971). Same class as `native_ui` dead primitives (see F51). **Fix:** `#[cfg(test)]` and drop the allow, or delete and call `render_frame_with_margin` from tests. **Task:** T9/T15 (decide once for both helpers).

### G4 Consider batch

Countdown reservation pops at digit-width boundaries (`compact.rs:207-225`); `wait_pulse` discontinuity at expiry (`compact.rs:10-16`); duplicated crossfade composition (`compact.rs:119-143` vs `145-182`); per-frame allocations (`player.rs:1540,1117-1124,1551-1554`); reduced-motion snap skipped for non-positive dt (`animation.rs:213-228`); wildcard axis arm (`animation.rs:301-326`); bool params (app-internal, named — no action except where F19/F20 touch); `blend_pixel` destination-length contract (`render.rs:271-283` — `debug_assert`); test-only glob `player.rs:1934`. G4 clean: no prod `unwrap`/`expect`, no GDI/`unsafe` except `animation.rs:38-45` (F01), no `HashMap`, Arc-cache claim in AUDIT.md re-verified true at `player.rs:901-913` (lines moved from 801).

### F22 — Lyric-search row-cache key omits painted fields `[verified]`

**Severity:** Should (latent stale-row risk). `lyric_search.rs:238-248,271-281`: `RowKey` has index/size/DPI/source/duration/timing/selected/focused/accent but not title/artist/album, which `result_row` paints (1677-1685). Today every results replacement also clears `row_cache` (`clear_results` before paint at 1174), so no stale row is reachable; the key's completeness is illusory and the test at 4706 passes via the clear, not the key. Key construction also clones source/timing strings per paint. **Fix:** add title/artist/album to the key, or a `results_epoch: u64` bumped at every replacement (preferred — no clones). **Task:** T10 (test: mutate only title → must miss cache).

### F23 — Spawn failure destroys the live search it promises to preserve `[verified]`

**Severity:** Should. `lyric_search.rs:146-153` (contract), `:1244-1268`: `begin_search` closes the old generation and `results.clear()` runs at 1249 *before* `spawn` at 1250; on spawn error the previous results are gone (error arm 1280-1288) despite the documented preservation. `fetch()` has the same shape (`select()` advances revision at 1312 before spawn at 1323). **Fix:** peek revision → build job → spawn → commit (`close` + clear) only on `Ok(true)`. Needs a spawn seam for testing (`WorkerHandle` is concrete). **Task:** T10.

### F24 — Cosmetic accessibility failure is fatal to dialog creation `[verified]`

**Severity:** Should. `lyric_search.rs:2350-2358`: `!install_results_viewport(hwnd) || !name_results(...)` destroys the dialog when `name_results` fails (COM annotation, 411-421), even though the plain-text name was already set (403) and `refresh_language_in` (2461) treats the same failure as non-fatal. **Fix:** `install_results_viewport` failure stays fatal; `name_results` failure only logs. **Task:** T10.

### F25 — Silent failure paths in lyric search `[verified in part]`

**Severity:** Should. (a) `catch_unwind` payloads discarded at 1253-1266 and 1324-1329 — log `downcast_ref::<&str/String>()`. (b) `LB_ADDSTRING` returns ignored at 1407-1410 — count/listbox desync on `LB_ERR`. (c) `Painter::new` fallback silent at 1838-1840. (d) **Worst:** `create()` returns `None` silently on painter failure (2221-2224) and `WindowSurface::new()` failure (2234-2239) `[verified]` — `show()` then does nothing, no window, no notice, unlike sibling failures at 2214/2270/2334/2352/2369. **Fix:** log payloads, assert/log listbox adds, route 2221/2234 through `native_ui::notice`. **Task:** T10.

### G3 Consider batch

- Unchecked arithmetic on pixel/scroll paths (`lyric_search.rs:291,494,568,1136,1712,1943-1944,1958`): monitor/provider-bounded today (provider caps 24 results); `checked_mul`/`saturating_mul` opportunistically. Same fix shape as F15 raster clamp — apply once per site list in T10.
- Brittle invariant panics: `expect` at 286/364 (verified unreachable today — convert to `if let` while touching); `borrow_mut()` reentry panic at 979-986 (no current closure dispatches synchronously — verified; `try_borrow_mut` hardening). Panics inside `extern "system"` procs (773, 852, 1851) abort — keep closures dispatch-free, documented.
- Glob imports 157/167/170/178 (Win32 idiom; explicit list or scoped allow with reason).
- Test-only `transmute` at 4555-4557 (uxtheme ordinal 137): add one-line `// SAFETY:` naming the private contract.
- Defense-in-depth at UI boundary: cap `Session::poll` results (127), join warnings uncapped (1260), `SELECTIONS` drain contract undocumented (201/2407), `\0` not sanitized in titles (cosmetic mismatch owner-draw vs listbox). Provider caps (24 aggregate, `take(8)` per provider) mitigate today.
- `EM_SETLIMITTEXT` (160 units, 2359-2363) vs `SetWindowTextW` snapshot fill (995): invariant that snapshot text respects the limit is unverified — truncate in `reset()`/`target()` or pin with a native test.
- Status text at 1422-1429 promises Apply with no media target while `apply_enabled` (1148) disables it — branch the string on `has_target`.
- AUDIT.md poison claim re-verified: all three production mailbox locks use `poisoned.into_inner()` (now at 47, 109, 119; cited 43/105/115 stale by the +4 comment at 40-42). Test-only `lock().unwrap()` at 5698/5791 remains. **No poison-recovery regression test exists** — add one (panic a holder, then deliver/poll/close) in T10.
- Test gaps: concurrent generation stress (all sequential except one gated worker); malformed metadata for `candidate_label_in`/`result_row` (NaN/Inf duration, NUL/control chars, MB strings — handled, unpinned); provider-panic path into `catch_unwind`; spawn-failure preservation (no seam — F23 fix adds one); row-cache eviction bounds.

### G3 already-good (keep)

Generation gating airtight (check-under-lock, snapshot-filter, close-before-swap, session-before-workers drop order — each with sequential tests); provider panics contained via `catch_unwind` with terminal completions; bounded caches (48 entries/12 MiB rows, single-entry background); `RefCell` discipline verified (no synchronous dispatch while borrowed). No Must-fix in this file.

### F26 — Update-ready flag consumed before the restart succeeds `[verified]`

**Severity:** Must. **Rule:** do not discard retryable state before the fallible commit succeeds. **Evidence:** `window.rs:1197-1207` and the duplicated site at `1332-1343` run `update::take_ready()` (swap-to-false, `update.rs:1290-1292`) *before* `restart_for_update()`, which returns `false` on channel mismatch, dev-build path, `current_exe` failure, and spawn failure (`update.rs:1305-1337`). The comment at `window.rs:1195-1196` promises the ready flag stays set for the next tick to retry; after a failed restart it does not, and the deferred update waits for the next 30-minute check. **Fix:** extract one `try_update_restart(deferred_conditions) -> bool` used by both sites: gate on `update_ready()` peek + interaction conditions → `restart_for_update()` → only then `take_ready()`. **Task:** T13 (extraction also fixes the duplication root cause, F30).

### F27 — Display refresh applies new scale before resize succeeds `[verified]`

**Severity:** Must. **Evidence:** `window.rs:1277-1280` assigns `scale = window_scale(hwnd)` unconditionally, then merely `tolerate`s `surface.resize(...)`; on failure the retained `Surface` keeps old size/`painter.scale`, but `draw(..., scale /* new */, ...)` at 1299 renders with the new scale into the old DIB until the next successful refresh. **Fix:** resize first, assign `scale` only on `Ok`; longer term drop `draw`'s `scale` parameter in favor of `surface.painter.scale` (as `hover_contains` already does). **Task:** T13.

### F28 — State-changing Win32 calls ignore failures in `window.rs` `[G1]`

**Severity:** Should. Unchecked: menu watchdog `SetTimer` (2484), hover recheck `SetTimer` (2431), `SetCapture` (756, can lose a seek drag), `SelectObject` restore in `Surface::resize` (2112, can leak the old DC/bitmap), `PostMessageW(WM_CLOSE)` on Restart (3058, latches `ExitAction::Restart` without closing), `SetProcessDpiAwarenessContext` (125). Also `update_input_style` (1715-1716) reads the error code *after* a second `GetWindowLongPtrW` — capture `GetLastError()` immediately. The AUDIT.md media-`SetTimer` fix is verified present (`window.rs:1265-1267`); its "every FFI call checks status" summary is not accurate for this file. **Fix:** check + `eprintln!` with `last_error(...)` per site (same pattern as the existing media re-arm). **Task:** T13.

### F29 — `present()` publishes bounds/origin before presenting `[verified]`

**Severity:** Should. `window.rs:2124-2136` updates `remember_bounds` and `access.origin` before `UpdateLayeredWindow` (2150-2165); on failure, fullscreen/hit-test logic uses bounds for a frame never shown. **Fix:** move publishing after the `== 0` early return. **Task:** T13.

### F30 — `run_loop_inner` monolith: duplicated sequences, dead parameters `[G1]`

**Severity:** Should (maintainability with a correctness root-cause link to F26). `run_loop_inner` spans 222-1366; the update-restart sequence is copy-pasted twice (1197-1207 ≡ 1332-1343) and the `set_hover` + `apply_hover_command` tolerate-pair repeats six times (815-832, 842-859, 1064-1081, 1087-1104, 1135-1152, 1175-1192). Seven `#[allow(clippy::too_many_arguments)]` without reasons (2466, 2501, 2520, 2545, 2912, 2927, 2983); `show_settings_menu` (2912-2925) ignores six of nine parameters. **Fix (scoped, no behavior change beyond F26):** extract `try_update_restart`, one `on_hover(inside)` helper, `open_settings(hwnd, &mut settings, shortcut_available)` wrapper, and a loop-state bundle for `apply_tray_command`/`apply_quick_action`. **Task:** T13.

### G1 Consider batch

- Glob import `window.rs:29` (`WindowsAndMessaging::*`); split settings `use` at 40-41.
- All errors are `String` (119, 202, throughout); `AnimationTimer::start` (2822) conflates two failure sources in one log line.
- Magic numbers (279, 388, 581, 641, 646, 1010, 1019, 1265) and triplicated gear rect (531-537 ≡ 718-719 ≡ 2013-2018), duplicated seek geometry (773-774 ≡ 809-810), repeated `top_gap <= 0.0` at 804/839/1132/1170/1898: named constants / one `settings_gear_rect` fn.
- `bool` params (1628, 1683, 1689, 1706, 2538, 2769, 2904): `InputStyle` enum for the `set_*` trio.
- Misleading contracts: `refresh_message_for` returns a constant the caller ignores (2317-2320 + 1414-1419); `keyboard_focused_from_access` tests a focus-rect proxy, not OS focus (2173-2182); `hover_contains` mutates `hover_entry` despite predicate name (1574-1624) — split pure query from recording.
- Per-frame `MonitorFromWindow`/`GetMonitorInfoW` via `primary_position` (914-924) and repeated `player_shape` queries (504, 569, 628, 657, 674, 690, 911, 1254, 1281, 2948): cache monitor rect, refresh on `WM_APP_REFRESH_DISPLAY`.
- Hardcoded English bypassing `tr()`: tray statuses/notices at 237, 358, 3177-3179 and About template 3079-3084 — Vietnamese users get mixed-language notifications. Wrap in `crate::i18n::tr`.
- Silent restart spawn failure at 193; `pages[0]`/`pages[1]` indexing at 2034-2035 (safe today — `player::page_nodes` always returns 2 — match on slice instead).
- `SAFETY:` gaps: ~45 production blocks (97…3191, listed in G1 report) + undocumented `unsafe extern` fns at 1406, 2699 → F01/T2. Test-code gaps at 3586…5480: same task if time-boxed, else explicitly deferred.
- Test gaps: `run()` startup failure paths; `HotkeyGuard` (both native tests `#[ignore]`d); real `AnimationTimer` start/stop period balancing; resize-failure consistency (F27) — no failure-injection seam; pending-wheel and update-deferral state machines; scales >2×; weak restating tests at 5419-5426, 5527-5574; timing-sensitive live scheduling test (3276, 3290) may flake.

### G1 already-good (keep)

RAII everywhere (`InstanceGuard`/`HotkeyGuard`, `Surface::drop` restore-then-delete 2201-2210, `AnimationTimer` period balance + `TIME_KILL_SYNCHRONOUS`); create-before-free `resize`; `tolerate` separating fatal startup from logged degradation; verified transactional hotkey rebinding (3015-3031) and settings saved only after successful draw/present (3167-3171). Exactly one production `expect` (229, justified invariant) — cleared, no change needed beyond optional restructure.

### F31 — Unbounded allocation from registry-reported size `[verified]`

**Severity:** Must (robustness class: needs a corrupt/oversized HKCU value — same-user write access — so practical exploitability is low, but the failure mode is an abort loop on every startup check). `autostart.rs:93-99`: on `ERROR_MORE_DATA`, `needed = size/2 + 1` trusts the registry-reported byte count; a corrupt/oversized HKCU value (≈`u32::MAX`) makes `vec![0; needed]` attempt a multi-GB allocation and abort on every `is_enabled()`/`toggle()`. **Fix:** cap before allocating (`needed > 64*1024+1 → None`) or `try_reserve`. **Task:** T14.

### F32 — Hotkey `registration` return value is ownership-ambiguous `[verified; downgraded Must→Should]`

`hotkey.rs:78-94`: the unchanged-binding path returns `current` in the same `Option<(i32, Shortcut)>` shape as a fresh registration. A caller that stores the result in a drop-guarded registration and replaces the old guard would unregister the live binding; `window.rs:84-87` documents an equality workaround. Downgraded because every current caller does guard (no reachable harm today) — but the enum fix is cheap and deletes the workaround. **Fix:** `enum Registration { Existing(..), Created(..) }`, also distinguishing invalid vs register-failed (both `None` today). **Task:** T14.

### F33 — `tray_icon` unchecked size arithmetic in safe wrappers `[verified; downgraded Must→Should]`

`create` (`tray_icon.rs:23,37-38,55,57-59`) and `render_tray_pixels` (`:115-116,147-148`) compute `size*size*4` and per-pixel indices with no bound; huge `size` aborts on allocation (and `pixels.len()` at 55 is trusted as the copy length against a `size as i32` DIB). Latent only — the sole caller passes 32 (`tray.rs:50,68`). **Fix:** reject `size` outside `1..=256` at both entry points; `usize` pixel indices. **Task:** T14.

### F34 — Safe getters expose destroyable raw handles `[verified for tray_icon]`

`TrayIcon::handle()` (`tray_icon.rs:101-103`) and `Menu::handle()` (`quick_menu.rs:42-44`): copyable `HICON`/`HMENU` from safe code can be destroyed by the caller, after which the owner's `Drop` destroys it again (handle-reuse hazard). **Fix:** make both `pub(crate) unsafe fn handle` with `# Safety: caller must not destroy`, or drop the getters. **Task:** T14.

### F35 — Autostart registry read conflates all errors with "absent" `[G8]`

`autostart.rs:76-122` (esp. 113-115): access-denied, wrong type (`REG_EXPAND_SZ` under `RRF_RT_REG_SZ`), and second `ERROR_MORE_DATA` all return `None`; `is_enabled()` reports off while a value exists and `toggle()` (31-35) then overwrites it. **Fix:** `Result<Option<String>, String>` — `0 → Some`, `ERROR_FILE_NOT_FOUND → None`, other → `Err(status)`; also note `toggle`'s read-modify-write is safe only under UI-thread serialization (document). **Task:** T14.

### F36 — Tray icon swap destroys the old icon before the shell accepts the new one `[verified]`

**Severity:** Should. `tray.rs:67-75`: `self._icon = icon` (70) drops/destroys the old `HICON` while the shell still references it, *before* `NIM_MODIFY` (72); if MODIFY fails, `data.hIcon` points at an icon the shell never accepted. Also: `NIM_ADD` failure carries no `GetLastError` (62-64), `NIM_MODIFY` results discarded in `set_accent`/`notify` (71-73, 82-84), `NIM_DELETE` in `Drop` ignored (90-92). **Fix:** keep old icon in a local, MODIFY first, commit assignment on success (restore both on failure); capture/log errors. **Task:** T14.

### F37 — Stale thread-local HWND caches `[G8]`

`island_surface.rs:11-17,84-99`: `BODY` caches `(HWND, RECT)` by raw handle value, never invalidated — HWND reuse after destroy makes `place` use the previous window's bounds; `GetWindowRect` failure leaves a zero rect (84-85) and `GetCursorPos` failure leaves origin (0,0), both silent. `quick_menu.rs:48-62,247`: cached `#32768` popup HWND used forever for `is_open`/`contains`/`dismiss` (dismiss posts `VK_ESCAPE` — possibly to a reused handle). **Fix:** validate with `IsWindow` and re-resolve on failure (or don't cache); check rect/cursor calls and fall back explicitly. **Task:** T14.

### F38 — Small-file latent hardening + glob imports `[G8]`

Placement overflow (`island_surface.rs:47-64,101-109`: saturating `as i32` then plain `+` in debug-panicking geometry — clamp to work area or `saturating_add`); production globs (`fullscreen.rs:55`, `island_surface.rs:9`, `quick_menu.rs:6` — explicit lists, same T15 pattern as F30/glob batch). **Task:** T14/T15.

### F39 — Lint gate holes: production `expect` escapes `-D warnings`; dead bool-lint config `[verified]`

**Severity:** Should (process). `Cargo.toml:51` sets `expect_used = "allow"` while `unwrap_used = "warn"` (50) — the 11 production `expect` sites verified in this audit pass the project's own gate undetected (`allow-expect-in-tests` already covers tests). `clippy.toml:1` sets `max-fn-params-bools = 0` but `fn_params_excessive_bools` is never enabled (absent from `[lints.clippy]` 49-60 and not in clippy's default set) — the config is dead, which is why the many bool parameters pass. Blanket allows at `Cargo.toml:57-60` carry no reasons. Manifest otherwise cleared: version `0.0.1` untouched per AGENTS.md, all four windows crates pinned to the same 40-char git rev with matching `0.101.0`, `Cargo.lock` present. **Fix:** after the per-file expect tasks land, flip `expect_used = "warn"`; enable `fn_params_excessive_bools` with `max-fn-params-bools = 1` and fix only the >1-bool signatures (`quick_menu` create/show family); add reason comments or drop the 57-60 allows; consider `undocumented_unsafe_blocks = "warn"` once T2 lands (mechanizes F01). **Task:** T15 (gate flips last, after T2/T4/T10/T11/T13 expect fixes).

### G8 Consider batch

- Bool params throughout (`autostart.rs:38`, `geometry.rs:20,45`, `hover.rs:13,44,63`, `presentation.rs:12,22`, `quick_menu.rs:136,158,168-173,220-225` three bools — misordering-prone, state struct, `tray.rs:77`): internal and named; fix only where F39's threshold bites.
- Invariant-free public fields: `clock.rs:35-42` (`hour: 99` constructible; formatters clamp inconsistently — `time_text` prints raw), `hotkey.rs:2-5` (invalid `Shortcut` serializes fine). Clamp in formatters or validate at construction; display inconsistency only.
- `theme.rs:2` file-wide `#![allow(dead_code)]` masks genuinely dead palette entries (reason at line 1); `mix` (27-31) lets NaNamount through `clamp` → `[0,0,0]` via `NaN as u8` — guard NaN→0.0. COLORREF/BGR packing verified correct and consistent.
- `autostart.rs:13-24`: `normalize_path` ASCII-only lowercase; quote-stripping only when quotes wrap the entire value (`"path" --arg`, `\\?\` prefixes, 8.3 names mismatch → false "disabled", self-heals on toggle-write).
- `dark_scrollbar.rs`: transient load failure cached forever (`OnceLock<Option<_>>`, 23/89-99 — no retry); `set_app`/`allow_app` returns (65, 71) and failure-path `FreeLibrary` (79) ignored → half-applied dark mode reports success. Ordinal research at lines 1-5 verified; retaining uxtheme on success is deliberate (81-83), not a leak. **SAFETY gaps at 30-31, 39, 61-70, 91, 102-103 → F01/T2** (includes every `transmute`; `apply` needs `# Safety`).
- `display.rs:91-93,102-104`: rational rate truncated (60000/1001→59; pacing-neutral); `DwmFlush` HRESULT discarded silently. Per-monitor re-query claim re-verified (49, 69-76 — no caching in file).
- `fullscreen.rs:19-27`: reduced-motion snap sits *after* the `dt` validity guard (`dt==0`/NaN never snaps; callers pass positive dt). `GetClassNameW` slice safe by contract (≤63). `DwmGetWindowAttribute` failure fallback includes shadow borders (~8px) → possible false-positive cover; failing visible (`false`) is safer. Reduced-motion claim re-verified (23-27).
- `geometry.rs:3-13,44-101,130-160`: non-finite dims propagate (inf dims → inf/NaN distances; harmless for internal inputs); `IslandDistance` accepts axes from other instances. `hover.rs:15,35-37`: `canvas_size.1` accepted and ignored; `new()` duplicates `Default`. `island_surface.rs:19-24,48`: `radius()` negative for negative dims; `(w-size)/2` truncates toward zero (1px off-center) — `.max(0.0)`/`div_euclid`.
- `quick_menu.rs:81-89,158-250`: all create/show failures collapse to `None` (no `GetLastError`); `dismiss` ignores `PostMessageW` failure. `tray.rs:60-61`: tip copy by raw slice indexing safe only because the literal is 9 chars — use existing `copy_wide`; `copy_wide` can split surrogate pairs at truncation.
- `main.rs:83`: `process::exit(1)` bypasses destructors (harmless here — no live locals with destructors); `ExitCode` cleaner. `clock.rs` indexing panic-proof by construction (modulo+clamp) — the model to copy.
- `presentation.rs`: **no logic finding** — strongest test suite of the set (monotonic `Instant`, saturating arithmetic).
- Test gaps: `autostart` registry round-trip + oversized value (F31) + quote/Unicode cases; `dark_scrollbar` has **no tests in file** (apply coverage lives in `lyric_search` tests); `tray.rs` has **no tests at all** (`copy_wide` truncation/surrogate, failure paths); `hover` shoulder hit-test with `attached=true` (all tests use `false`); `quick_menu` `is_open` grace untestable (hardwired `Instant::now()` — inject a clock); `geometry`/`clock` invalid-input cases.

### G8 already-good (keep)

Pure state machines (`geometry`/`presentation`/`hover`) with bit-exact/transition-matrix tests; `autostart`/`tray_icon`/`quick_menu` FFI discipline (SAFETY comments present in autostart, `ERROR_MORE_DATA` retry concept, owned-vs-shared icon distinction, cleanup on every partial-failure path); `theme` BGR consistency pinned by tests; `clock` panic-proof indexing by construction.

### F40 — Hostile date overflows `parse_rfc3339`; auto-check wedges `[verified]`

**Severity:** Must (robustness class: real feed dates are GitHub-generated, so a hostile year needs repo compromise or corrupt local `install.json`/state — but any malformed value wedges auto-update until restart, and the fix is a range check). **Rule:** CWE-190; reachable panic on untrusted input. **Evidence:** `update.rs:652-686` — `number()` accepts any i64 digit string (year `999999999999` parses), so `days * 86_400` at 685 overflows (debug panic; release wraps to a bogus epoch corrupting downgrade comparisons). The `published` string comes verbatim from the atom feed/latest JSON (478-509) and from `install.json`/manifest/state. In the auto-check worker the panic unwinds `perform_check` (1241) without resetting `CHECK_STATE.in_flight` (reset only at 1260-1262), wedging all future auto-checks until restart; the manual worker survives only via its `BusyGuard`. **Fix:** validate year range/digit-length (RFC 3339 four digits, `0..=9999`) and use `checked_mul`/`checked_add` in `days_from_civil` (863-888); reset `in_flight` via drop guard in the worker loop (mirroring `BusyGuard` at 219-225). **Task:** T11 (tests: huge year, month 13, Feb 29 leap/century, `+24:00`, second 61).

### F41 — No authenticity anywhere in the update path; staged pair is forgeable `[verified]`

**Severity:** Must. **Rule:** CWE-347/345. **Evidence:** the SHA-256 is fetched from the same tag base as the exe and proves only "exe matches the hash beside it" (download/stage at 1124-1167); the staged manifest is plain text (`write_manifest` 362-371) trusted because the hash matches (`apply_staged_update_with_rename` 913-914) — any local process with install-dir write access forges `HiyoDyna.update.exe` + a matching `HiyoDyna.update.txt` and gets code execution at next restart. There is no Authenticode/WinTrust check and no detached signature (imports 11-20). A compromised release asset (or HTTPS→HTTPS redirect to any host, `net.rs:32-52`) replaces exe+hash as a pair and the helper installs+launches it. The hash→rename→launch TOCTOU (no re-hash, no open handle) is moot beside this and closes with the same fix. **Fix (decided 2026-12-11, see Decisions):** detached ECDSA P-256 signature over the exe SHA-256 digest. Release workflow signs the digest with a private key held in Actions secrets and publishes a `.sig` asset (64-byte raw R||S); the app embeds the CNG `ECCPUBLICBLOB` public key and verifies with `BCryptVerifySignature` — `Win32_Security_Cryptography` is already enabled (`Cargo.toml:37`), so no new dependency and no `Cargo.toml` change. Verify at staging (over the in-memory digest, before the manifest is trusted) and again at apply time over the recomputed digest of the staged file, before rename/launch; missing/invalid signature records `failed_tag` and discards. Red-green seam: a staged exe with a forged manifest but no valid signature must be rejected. Bootstrap: pre-change apps keep old behavior; the first signed release is the first one new apps accept. Residual risk (key inside CI) documented in `update.rs` module docs. **Task:** T11 (largest task; may split into verify-at-stage and verify-at-launch commits).

### F42 — "Applied" means only "spawn succeeded"; rollback backup deleted at next startup `[verified]`

**Severity:** Must. **Evidence:** launch success is `Command::spawn().map(|_| ())` (1426-1431); the update is then marked applied (978-985), the manifest removed (986), and `cleanup_old_binary` unconditionally deletes `installed.exe.old` at next startup (1482) before any health evidence exists. A truncated-but-valid-PE or init-crashing build becomes permanent with no in-app recovery, despite the `.old` fallback in `launch_installed` (1733). **Fix:** keep `.old` until the new version confirms health (e.g. writes a `confirmed` state after its first successful idle tick); `cleanup_old_binary` deletes `.old` only when confirmation exists or a newer update applied cleanly. Minimum viable: remove the unconditional delete at 1482. **Task:** T11.

### F43 — Manifest/state parsing unvalidated; unbounded reads; non-atomic writes `[verified in part]`

**Severity:** Should. `parse_manifest` (`update.rs:336-360`) accepts any tag (not `is_valid_tag`), any sha256 content/length, any `published` (never RFC3339-checked), duplicate keys last-win, and control/newline characters in values (exploitation currently needs a field reorder — luck, not validation). `read_manifest`/`read_state_from`/`installed_time_near` use unbounded `read_to_string` while `BuildIdentity::current` caps at 64 KiB (89) — inconsistent; a giant `install.json` is an OOM/stall vector on the `pending_action` path. `write_manifest`/`write_state` truncate in place via `fs::write` (no `.part`+rename) — a crash mid-write silently drops `failed_tag` (re-download loop). **Fix:** validate in `parse_manifest` (`is_valid_tag`, 64-hex sha, `parse_rfc3339(published).is_some()`, reject duplicates/control chars), cap every read (`take(64*1024)`), write via `.part`+rename like `stage_bytes` (1072-1078). **Task:** T11.

### F44 — Stable selection aborts on atom failure; malformed feed reads as "no releases" `[verified]`

**Severity:** Should. `update.rs:795` `let atom = fetch_atom()?;` discards a successfully probed `/latest` release; symmetrically `parse_atom` returns `Vec::new()` on XML/namespace errors (445-452, wrapped at 807), which `perform_check` reports as `NoReleases` ("up to date") instead of `Failed`. **Fix:** `parse_atom` returns `Result`; Stable logs the atom error and continues with latest-only candidates (`allow_pre_fallback=false`); propagate the error for Build. **Task:** T11.

### F45 — Named mutex covers only the helper; dev-build guard missing in helper; silent refusals `[verified]`

**Severity:** Should. Only `run_apply_helper` acquires `Local\HiyoDynaUpdate` (1365 — the sole production acquire site); `download_and_stage`, post-download `discard_stage` (1608/1613), and `discard_staged_for` mutate the same pair unlocked — interleavings are fail-closed for execution but can discard valid stages, force re-download loops, or double-launch (second queued helper finds no manifest and calls `launch_installed` again, 1418-1424). `Local\` also scopes to one logon session. `is_dev_build_path` guards exist at 1320/1450/1543 but **not** in `run_apply_helper` (1357ff.) — reachable by launching any exe copy with `--apply-update <pid>`; conversely a legit install under `C:\target\release\` is refused forever, silently (`perform_check` returns `UpToDate` at 1544 with no log). **Fix:** try-acquire the same mutex around stage/discard sites (abort the check otherwise) or enforce a process-start single-instance mutex; check `is_dev_build_path` in the helper after resolving the exe (1368), prefer embedded `BUILD_TAG` as the primary official/dev signal, `log()` every refusal. **Task:** T11.

### F46 — `classify` and `should_apply` disagree on unparseable `published` `[verified]`

**Severity:** Should. `should_apply` (688-720) applies a numerically newer comparable tag without parsing `published`; `classify` (115) requires `identity.published.is_some() && parse_rfc3339(&release.published).is_some()` or returns `LatestPublished`. A garbage-date/newer-tag release is auto-applied yet displayed as merely "latest published". **Fix:** one comparable definition (`identity.published.is_some() || tag_is_newer(...).is_some()`), or call `should_apply` directly once identity is known. **Task:** T11.

### F47 — Process-identity comparison uses lossy strings `[G6]`

**Severity:** Should. `same_executable_path` (1655-1695) builds `&str` via `to_string_lossy()` on both sides (1399) and returns `true` on normalized-string equality (1688-1690) *before* the `canonicalize` fallback (1691-1694); distinct paths whose invalid UTF-16 collapses to the same U+FFFD compare equal. Everything else about the helper check is sound (pinned handle across the wait, compare before wait, timeout refusal). **Fix:** `(&Path, &Path)` signature; compare `OsStr` wide units after `\\?\` normalization, canonicalize as fallback. **Task:** T11.

### F48 — `window_chrome::install` is non-transactional; double-install leaks `[verified]`

**Severity:** Should. `window_chrome.rs:101-171`: on button-creation failure (154-156) it returns `Err` with the subclass installed (118), styles rewritten (122-135), and earlier buttons created. Today's three callers all `DestroyWindow` on `Err` (verified: `lyric_search.rs:2267-2276`, `preferences.rs:1412-1415`, `native_ui.rs:1363-1366`) and `WM_NCDESTROY` reclaims the `Chrome` — but that contract is unstated. Double-install re-subclasses with the same ID (118) over a fresh `Box::into_raw` (117); the first `Chrome` is overwritten and leaked. **Fix:** on the failure path destroy created buttons, `RemoveWindowSubclass`, reclaim+drop the box, restore original styles, then `Err`; guard double-install with a window-property marker checked at entry. **Task:** T12.

### F49 — Thread affinity is conventional, not enforced (native_ui/window_chrome/update) `[G6]`

**Severity:** Should, same class as F02. `WindowSurface` (raw pointers), `FramePump` (`Box<FrameWakeup>` + `HWND`), `Chrome`, and `UpdateMutex` are auto `Send + Sync`. Concrete hazards: `FramePump::set_scrolling` manipulates a *thread-local* counter (native_ui.rs:214-220) — using a started pump from another thread decrements the wrong counter (debug underflow panic; release wraps and pins `scroll_animating()` true) and leaks the original; `UpdateMutex::drop` calls `ReleaseMutex` (update.rs:1767), which silently fails off-thread, then `CloseHandle` abandons the mutex. `borrow_mut()` sites in `frame_proc`/notices proc (window_chrome 393/514; native_ui 1198/1223/1247) would panic-abort across the extern boundary if a reentrant message arrived mid-borrow (none found today — latent). **Fix:** make the three types `!Send` (`PhantomData<*mut ()>`), document UI-thread requirements, consider `try_borrow_mut` skip-paint fallbacks in the two procs. **Task:** T12 (types) with T3 (the `Host` instance of the same pattern).

### F50 — `window_chrome::toggle`: brittle `expect` + ignored `SetWindowPos` `[verified]`

**Severity:** Should. `.expect("expanded chrome retains its restore rectangle")` (521) sits inside `frame_proc` (panic across extern boundary = abort). The invariant currently holds — `expanded` is set true only in the branch ensuring `restore.is_some()` (524-529), and collapse is the only `take()` (518-522) — so this is brittle, not live. Live issue: `motion.expanded`/window property are flipped (515-534) *before* `SetWindowPos` (540-548), whose return is ignored; on failure the property says expanded while the window never moved. **Fix:** `unwrap_or(current)` (rect already fetched at 510-511); check `SetWindowPos` and roll back state on 0. Also `frame_proc` forms `&*(data as *const Chrome)` with no null check (297) — creating a reference from null is UB even for fall-through arms; guard `data == 0 → DefSubclassProc`. **Task:** T12.

### F51 — Stale `#[allow(dead_code)]` suppressions hide the one genuinely dead helper `[verified]`

**Severity:** Should. `native_ui.rs:510-624`: four of five allows cover functions used in production — `card` (510; called at `preferences.rs:752`, `lyric_search.rs:1630`), `chip` (562; `lyric_search.rs:1617`), `switch` (583; `preferences.rs:607`), `focus_ring` (624; `preferences.rs:678`) — with a stale future-tense reason. The fifth, `section_header` (528, no reason), is the only genuinely dead one (test callers 1892/1894/1912) — exactly what the allow exists to surface. Same class as F21 (`render_frame`). **Fix:** delete allows at 510/562/583/624; move `section_header` (+tests) to `#[cfg(test)]` or delete. **Task:** T15 (with F21).

### F52 — Paint/proc arithmetic and null-deref asymmetry `[G6]`

**Severity:** Should→Consider (OS rects are screen-bounded today; pattern is accidental). `(size.0 * size.1 * 4) as usize` at `window_chrome.rs:390`, `native_ui.rs:1196,1221`; `rcItem.right - left` i32 overflow potential (387-389, 1216-1219); `blit` (945-980) casts sizes to `i32` unbounded and never validates `pixels.len()`; `window_chrome` null-checks `lparam` before `DRAWITEMSTRUCT` deref (382) but `native_ui` notices proc does not (1215), nor `WM_GETMINMAXINFO` (486) / `WM_DPICHANGED` (1250). **Fix:** cast to `usize` before multiplying (or `checked_mul` + early default-proc return), `saturating_sub` extents, null-guard the three arms, state `pixels.len()` contract in `blit` docs + `debug_assert`. Same fix shape as F15 — one pattern applied per site. **Task:** T12.

### F53 — Silent Win32 returns across native_ui/window_chrome `[G6]`

**Severity:** Should. `style_window` never checks `GetWindowLongPtrW` failure (436), DWM failures only traced (448-450); `hover_proc` ignores `TrackMouseEvent` (862/866 — persistent failure invalidates on every `WM_MOUSEMOVE`); notices: `RegisterClassW` (1321), `GetMonitorInfoW` in `WM_DPICHANGED` (1255-1258; zeroed `rcWork` feeds clamps), `CreateSolidBrush` null returned to `WM_CTLCOLOR*` (1360→1188), `SetWindowLongPtrW(GWLP_USERDATA)` unchecked (1351 — on failure the `Box<Notice>` leaks; practically unreachable); `arrange` ignores `GetClientRect` (217) and button `SetWindowPos` (228), never checks `CreateRoundRectRgn` null before `SetWindowRgn` (245-260 — null leaves previous region after resize); `install` ignores style get/set returns (123-135). **Fix:** check state-changing calls; route the rest through the existing trace path. **Task:** T12.

### G6 Consider batch

- Positional bools: `hit_test(…, true, false, false)` (window_chrome 17-25), `install(hwnd, true, true)` (101-105) — options struct/bitflags for those two only; `request_check(manual)`/`switch(on)` clear in context, leave.
- Wildcard imports (`window_chrome.rs:59,62`; `native_ui.rs:42,142,435,950,989-993`): explicit lists or recorded exception (house Win32 idiom).
- Tag validators accept unbounded digit runs (`update.rs:537-541,815-841`): cap tag length ≤32 bytes; metadata tags only checked non-empty (66-79) — validate with `is_valid_tag` (warn-only) and funnel `BUILD_TAG` through one filtered accessor (raw uses at 1026/1549/1569 vs filtered 78/1500-1502; harmless today).
- Per-byte/per-draw allocations: `encode_tag` builds via `(byte as char).to_string()` per byte (140-150) — byte buffer; `button` does `label.replace('&', "")` every paint (native_ui 730) — `Cow`.
- `composite_rects` (native_ui 455-466): `shapes[0]` panics on empty slice; contract "first shape bounds all" implicit — early-return + document (or compute union).
- `should_draw` is `unsafe fn` with no unsafe ops (native_ui 282) — make safe.
- `CheckSession::start` returns `true` even when spawn failed and status was set to `Error` (update.rs:200-242) — return `false` or document "true = attempted"; `store_status(isize)` truncates via `i32` with `-1` sentinel (1294-1303) — type as the enum (`UpdateResult` 0..2 callers today).
- `log_path()` round-trips through lossy `display().to_string()` (1506-1533) and `log()` interpolates network-error text verbatim (log-line forgery); rotation is check-then-rename unlocked — `PathBuf`, strip `\r\n`.
- `UpdateMutex.owned` always `true` (1759-1794) — drop the field (with F49's affinity fix).
- `SmoothScroll` NaN propagation (native_ui 370-414): guard `is_finite` at `scroll_to` if ever externalized (internal callers finite today).
- Dead `MAXIMIZE` arm in inner match (window_chrome 362-380, unreachable after 363) — delete.
- Error-info-loss group (update.rs: spawn error discarded at 1275-1276, rename error without paths at 1078, launch error flattened at 1430→959, `from_metadata` silent defaults at 52-54, both `PostMessageW` ignored at 1246/1250, mutex timeout conflates `WAIT_FAILED` at 1786-1789) — interpolate `{error}`/`{path:?}` at each site in T11.
- AUDIT.md claims re-verified: `is_valid_tag` production fix **holds** (843-845, filter at 477); `encode_tag` in download URL **holds** (1136-1140); poison `into_inner` at 1227/1257/1279 **holds**; build-tag env normalization **holds** (constants at 41-42, all sites consistent; residual: substring-only workflow test at 1882-1893, `published-at` = run start time — disclosed, low impact); `section_header` still present exactly as AUDIT_FINDINGS described (now 528) — F51 revisits it.
- Test gaps: `parse_rfc3339` invalid matrix (F40's regression set); no network seam for `download_and_stage`/`encode_tag` URL; `parse_atom` malformed XML/namespaces/duplicate tags; Stable-with-atom-failure (F44); manifest/state duplicates/CRLF/oversized (F43); `cleanup_old_binary` currently untested (F42); helper pid parsing/refusal cases; `wrapped_text` has **no direct test**; notices surface beyond one color test; `window_chrome` boundaries/arrange/DPI arms; env-mutating test at update.rs:2209-2219 races in-process tests (needs serial or injected path).

### G6 already-good (keep)

Apply-pipeline failure bookkeeping (`failed_tag` recorded before discard 915-922; rollback errors aggregated with both paths 943-976; combination failures genuinely tested 2002-2087); helper identity check design (full-path query, compare-before-wait, pinned handle 1398-1413/1668-1681 — only the string comparison in F47 is weak); `WindowSurface::resize` checked sizing + preserve-on-failure (43-99, tested incl. oversized case); `frame_proc` `WM_NCDESTROY` reclamation sequencing (274-296) is exemplary; feed parsing strictness (namespace/rel/type/prefix discipline in `parse_atom`, `is_valid_tag` filter). No production `unwrap`/`expect` in `update.rs` or `native_ui.rs`; no `transmute`; no `unsafe impl`.

### F54 — `LyricMailbox::close` can miss the wakeup; lyric-thread hang on shutdown `[verified]`

**Severity:** Must. **Rule:** condvar discipline — the predicate must change under the associated mutex. **Evidence:** `media.rs:608-618` `take()` checks `slot.is_none() && !stop` (atomic) while holding the `request` lock, then `wait`s; `close()` at 620-623 stores `stop=true` and `notify_all()` **without acquiring the lock**. If `close()` runs between the check and the wait's internal enqueue, the notification is lost and the lyric thread waits forever; `LyricWorker::drop` then blocks in `join()` (643-647) forever, and `unpark()` does not wake a condvar. The existing test (2408-2429) synchronizes past the window (takes the lock at 2424 before `close()`), so it cannot catch this. `replace()` (598-606) and `WorkerReaper::retain` (73-80) already follow the safe protocol. **Fix:** acquire the lock in `close()`, store `stop` under it, drop the guard, then `notify_all()` — using the decided recover-on-poison policy (F59), never `unwrap()`: `close()` runs from `Drop`, where a panic would abort. **Task:** T16 (stress test: loop take/close racing without test-side lock sync).

### F55 — YAML alias expansion bypasses every size bound in `parse_lyricsfile` `[verified]`

**Severity:** Must. **Rule:** bound untrusted parse work *before* materialization. **Evidence:** `lyrics.rs:482-549` — input capped at 2 MB (483), then `serde_yaml::from_str` (486) resolves anchors/aliases into the owned tree with no cumulative expanded-size/line/word budget during construction; `MAX_LINES` in `finish()` (107-109) and the substantive filter (487-491, 548) run only after the tree exists. A ≤2 MB document anchoring an 8 KiB scalar and aliasing it ~10⁵ times forces gigabytes of allocation inside the lyric worker (allocation failure = process abort); serde_yaml's recursion limit bounds depth, not breadth. Reachable from the untrusted provider field (`lyric_provider.rs:564`). The LRC path (344-358) shows the intended pattern. **Fix:** budgeted deserialization — counting visitor (lines/words/scalar bytes ≤ the `MAX_*` budgets, abort early) and reject YAML aliases outright via a low-level event pre-scan where the API permits (legit LRCLIB lyricsfiles need no anchors); the counting visitor is the floor either way. **Task:** T16 (adversarial test: anchor-bomb document returns `None` promptly).

### F56 — Quadratic `<` scanning in enhanced-LRC parsing `[verified]`

**Severity:** Must. **Rule:** parsers of untrusted input must be linear-time or budgeted. **Evidence:** `lyrics.rs:423-460` — for each `<`, `after.find('>')` (433) rescans the remainder; on failure `rest = after` (448) advances one char, so `"<"×1_000_000` (no `>` at all) rescans the shrinking suffix per iteration: O(n²/2), no cancellation checkpoints, pinning the lyric worker for minutes on a single 2 MB line. **Fix:** single-pass scan remembering the next `>` index; only rescan for `>` after the scan position passes it. **Task:** T16 (tests: `"<"×10⁶` and `"<a"×5×10⁵ + ">"` complete promptly).

### F57 — Thread-spawn `expect()`s panic on startup/shutdown paths `[verified]`

**Severity:** Should. `WorkerHandle::spawn` returns `io::Result` (media.rs:123-135) but production callers expect at 636-638 (lyric worker), 688-691 (media worker), 711-714 (shutdown joiner — on failure the closure owning the taken `JoinHandle` is dropped, detaching the worker, and the caller panics during teardown). A spawn failure inside `worker_body`'s `LyricWorker::new` kills the media thread silently (reaper swallows the join result). The `retire()` expect at 175 is verified unreachable through the safe API today (`spawn` gates on reaper `Ok` at 128, and `thread` is module-private) — still an `expect` inside `Drop`; harden to `debug_assert` + detach fallback. **Fix:** `shutdown()` falls back to `worker_reaper().retain(thread)` on spawn error; `LyricWorker::new`/`spawn_worker` return `io::Result`, fatality decided once at the top level. **Task:** T16.

### F58 — `wait()` never observes stop; `ErrorCode` failure becomes `S_OK` `[verified]`

**Severity:** Should. `media.rs:340-363`: no stop parameter; `Cancel()` only at deadline (357); worst-case shutdown chains 15 s manager + sequential artwork waits (765, 769, 781) + lyric join — far beyond AUDIT.md's "15 s" (already stale, see G5 verification). Line 349: `ErrorCode().unwrap_or_default()` turns a failed query into HRESULT 0 (`S_OK`) inside an error. `Instant::now() + timeout` (344) panics on overflow (unreachable with internal constants; `checked_add` removes the class). **Fix:** pass `&AtomicBool` stop into `wait`, cancel+return distinct error when set, check stop between artwork waits, fall back to the operation's own error (never `S_OK`), `checked_add` deadline. **Task:** T16.

### F59 — Three incompatible lock-poison policies in media/provider `[verified]`

**Severity:** Should. Silent-drop sites: `media.rs:438,443,602,609,611,650,722,737,1023,1028,1039,1052,1079,1090,1171,1277,1326,1342` (verified subset: 602 `replace` drops the request, 609 `take().ok()?` exits the lyric worker permanently, 722 every command dropped, 1171 empty-queue-forever); `into_inner` recovery at 77, 90, 94, 98, 733; error-return at `lyric_provider.rs:170,173,181` (poisoned statics fail that provider for the process lifetime). AUDIT.md's "all sites now recover with `into_inner()`" is true only for `snapshot()` (727-735). **Fix (decided 2026-12-11): recover + log once** — `into_inner()` recovery for these simple-data locks (consistent with the existing comment at 727-730), one log line per process on first poison sighting, shared shape with F09/T3; fail-fast was rejected because `close()` (F54) must acquire this lock from `Drop` without ever panicking. Delete silent-drop sites; document the one lock-order edge (`output` → mailbox `request`, 1326-1331, currently acyclic). **Task:** T16.

### F60 — Provider HTTP client follows HTTPS→HTTP downgrade redirects `[verified]`

**Severity:** Should. `lyric_provider.rs:101-112` sets timeouts/UA but no redirect `Policy`; all provider bases are HTTPS (341, 358, 362, 719, 789), so a compromised endpoint can 302 to plaintext, leaking query strings (title/artist/album) and letting a network attacker substitute lyric JSON (harm bounded by parser limits — see F55/F56 — but integrity loss is real). `net.rs:32-44` already encodes the house rule (refuse https→http per step, cap 10). **Fix:** apply the same custom policy in `client()`. **Task:** T16.

### F61 — Provider identity as bare `usize` with slice indexing `[G5]`

**Severity:** Should. `lyric_provider.rs:150-199` (indexing at 168, 173, 181 into `[Mutex<()>; 3]`/`[Option<SystemTime>; 3]`), literals `0`/`1` at 726, 757, 789, comparison at 707. Cannot panic today (callers pass `Provider as usize` 0–2), but a future caller or enum reorder silently picks the wrong lock/cooldown or panics. **Fix:** take `Provider` by value; single `as usize` conversion inside `request_optional`; replace literals with variants. **Task:** T16.

### F62 — `hash_file` reads unbounded before any cap `[verified]`

**Severity:** Should. `sha256.rs:45-48`: `std::fs::read` materializes the whole file; the `u32::MAX` guard in `hash_bytes` (14-16) then protects against truncation, not memory exhaustion. Callers pass a download-capped staged path, but a swapped-in huge/sparse file OOMs the updater first. **Fix:** `max_bytes` parameter (reuse the download cap): `metadata().len()` check, then `take(max_bytes + 1)` and error if the sentinel appears. Streaming BCrypt is the thorough form but adds unsafe surface; capped read preserves the one-shot call. **Task:** T16, consumed by T11.

### F63 — Track-identity key is delimiter-joined without length prefixes `[verified]`

**Severity:** Should. `media.rs:811`: `format!("{source}\n{title}\n{artist}\n{album}")` — player metadata containing `\n` can alias two distinct tracks (title `"A\nB"`+artist `"C"` ≡ title `"A"`+artist `"B\nC"`), missing a track change and serving the previous track's manual lyrics/artwork. The length-prefixed fix already exists for the lyric cache key (`lyric_provider.rs:644-652`) and was not applied here. **Fix:** length-prefix each field the same way (drop-in; `String` form is presumably UI-facing). **Task:** T16.

### F64 — `TransportGate` never releases a session whose `Status()` persistently errors `[G5]`

**Severity:** Should. `media.rs:385-390` maps `Err(_)` to non-terminal; such a session is neither resynchronized (requires terminal, 330) nor removed (311) — pending entry and COM references leak until worker exit, and that session's transport stays blocked. **Fix:** treat `Status()` error as terminal (the operation is provably not normally completable); existing resync/remove paths decide. **Task:** T16.

### F65 — Error information destroyed at FFI/parse boundaries `[verified in part]`

**Severity:** Should. `media.rs:349` (see F58); no logging at all in `media.rs` — every WinRT failure in `artwork`/`read_session`/`refresh_playback`/enumeration is `.ok()?`-discarded (761-800, 802-821, 915-955), so "player died" ≡ "no sessions" in the field; `read_json` discards the serde error at `lyric_provider.rs:137,127,111`; BCrypt close status discarded (`sha256.rs:38`) and NTSTATUS formatted `{:x}` on a negative `i32` (21-23, 40) prints `-0xc000…` instead of the unsigned value `[verified]`. **Fix:** log HRESULT + operation kind once at the `wait()` boundary (app log hook), format serde errors with line/col, `status as u32` for NTSTATUS, check/log BCrypt close. **Task:** T16.

### F66 — Cache read trusts a metadata pre-check, then reads unbounded `[G5]`

**Severity:** Should. `lyric_provider.rs:680-690`: `meta.len() <= 2_000_000` checked at 682, then `fs::read` at 688 reads whatever the file became (replaced/grown/symlink-swapped). Prune/write edges (863-888): orphaned `*.json.tmp` from crashed writes invisible to prune (869 filter) and `clear_cache` (33), accumulating forever; prune `read_dir`+sorts the whole cache on every miss (866-875). **Fix:** open + `take(2_000_001)` read, reject on sentinel; prune `*.tmp` in the same pass. **Task:** T16.

### F67 — Ranking/matching recomputes normalization per comparison `[G5]`

**Severity:** Should (bounded waste on untrusted-length strings). `rank_results`' comparator calls `rank()` twice per comparison (323-325); `rank()` normalizes query title/artist plus candidate on every call (312-314); `matches_recording` (20) repeats per candidate. A 100 KB title × ~700 comparisons × 3 normalizations ≈ 200 MB of scanning in the lyric worker (2 MB body cap bounds it). **Fix:** normalize the query once; precompute per-result keys before sorting. **Task:** T16.

### G5 Consider batch

- Bool mode params on private helpers (`media.rs:451,467-470,931,957-960`): derive `changed` inside `publish_snapshot` or `enum TrackChange`; `&String` closure param at 828 → `&str` (only nonconforming signature in scope).
- Repeated magic bound `2_000_000` (lyric_provider 131, 196, 682, 879 vs lyrics.rs:26 `MAX_BYTES`): one shared const.
- `HttpError` has `Display` but no `Debug`/`std::error::Error` (`net.rs:14-17,110-114`): derive + implement `Error`; error-response body discarded (60-65) — comment as accepted.
- New `reqwest::Client` per `net::get` (`net.rs:28-46`): no pooling/TLS reuse; lazy static clients or per-request timeout would allow reuse (correctness unaffected).
- BCrypt polish (`sha256.rs:19,33,35,38`): `&raw mut`, `u32::try_from` fused into the length guard, close-status check (with F65).
- `Timeline` invariant is convention, not type (`media.rs:3-9,488`): NaN duration treated as "known" in `publish_media_snapshot` (unreachable via `authoritative_timeline`); add `!duration.is_finite()` guard; validate/clamp `Seek(f64)` at queue push (544-562, silently dropped at 1282 today). Interlocks with F20's player-side seek guard — one validation shape, applied at both ends.
- Dead-ish state: `generation_revision` written/compared only to itself (`media.rs:873,1245-1254`) — delete or document; `#[cfg(test)] load_artwork` (431-449) duplicates production publication with a different stop check — extract one shared helper so tests exercise real code.
- Post-construction bounds in TTML (lines/words counted in `finish()`, lyrics.rs:107-109,268-301) vs LRC's pre-expansion budgeting (344-358, the model): count during construction where cheap.
- Lenient timestamps (`lyrics.rs:125-140,316-340`): `"1:-30"` accepted as 30.0; `[offset:1e15]` flattens all lines to 0.0 instead of rejecting — reject negative segments, clamp offset to ±86400 s. Safety intact (`finish()` filters; nonfinite offsets skipped, tested 833-842).
- `acquire_manager` can return a manager acquired after stop was set (`media.rs:210-225`) → spawns lyric worker before loop head exits; recheck stop after successful `request()` (interacts with F57).
- Long-lived snapshot deep-clone per poll (`media.rs:727-735`): acceptable at current rates; `Arc<MediaSnapshot>` swap only if poll frequency grows.
- Pedantic residue in scope: unreadable literals (lyric_provider 42-43, 1064, 1247-1253, 1568, 1574), `clone_from` (media 454, lyric_provider 511), two long functions (`worker_body` 246 lines, `resolve_with` 207 lines) — mechanical items fold into T15; splits only along natural seams.
- Test gaps: parser fuzzing absent everywhere (YAML bomb F55, TTML 10⁵-span nesting, 80 001-node doc, enhanced-LRC quadratics F56, `timestamp` edges); `wait()` untestable against concrete `IAsyncOperation` (needs trait seam); mailbox race stress (F54); poison behavior (F59); corrupt/oversized artwork bytes; `Seek(NaN)`; `Status`-error gate (F64); wrong-shape JSON for provider (safe by shared-indexing semantics but unpinned); redirect-limit integration (`net.rs` >10 not tested end-to-end); chunked/gzip oversize and lying `Content-Length`; slow-drip cancellation; `hash_file` missing-file/bound tests.

### G5 already-good (keep)

Lyrics validation discipline (finite/ordered/contained timings, word-timing fallback preserving text, substantive-line equality making partial publishes impossible — each adversarially tested); media race gating (revision-validated cache, per-session transport uncertainty, generation-gated publication, 350 ms park floor verified on every path — no spin anywhere); provider completeness/cancellation (transient-vs-authoritative miss distinction, 300 s negative vs 7-day positive cache, serialization through the body, temp+rename writes); bounded edge I/O (`net.rs` streaming cap independent of `Content-Length`, redirect downgrade refusal, BCrypt length guard). Unsafe inventory verdict: all 7 production blocks (media 991/1000, sha256 19/27/38 + 2 test blocks) are individually sound — the defect is purely the missing `SAFETY:` text (F01). No unsound safe API found in the five files.

### G5 AUDIT.md verification

| Claim | Verdict |
|---|---|
| "`wait()` … shutdown may linger up to 15 s" (AUDIT.md:55-58) | **Stale + understated.** `wait()` now `media.rs:340-363`; shutdown chains 15 s manager + metadata + artwork waits + lyric join (F58). |
| "all sites now recover with `into_inner()`" (AUDIT.md:45-51) | **True only for `snapshot()`.** F59 lists the silent-drop sites in the same file. |
| "`SAFETY:` comments state the invariant (e.g. `net.rs:34-69`, `sha256.rs:17-42`)" (AUDIT.md:16-17) | **False.** `net.rs` has zero `unsafe` (safe reqwest throughout); `sha256.rs` has three blocks and zero `SAFETY:` comments. Verified: `SAFETY:` count is 0 in all five G5 files. |
| "Lyrics parsing is bounded … refuses partial publishes" (AUDIT.md:79-82) | **Mostly true, two material gaps:** F55 (YAML aliases), F56 (quadratic scan); TTML bounds are post-construction (Consider). |
| "No memory-safety defects, no unbounded panics, no resource leaks" (AUDIT.md:13-14) | **Not sustained for these files:** F54 hang, F55/F56 unbounded memory/CPU on provider input, F57 spawn panics. No memory-safety (UB) defect was found by this audit either. |

All 8 groups complete. Coverage: 44,832 lines across 36 files + `Cargo.toml`/`clippy.toml`.

## Tasks

Execution order: T1 → T2 → T3 → T4 → T5 → T6 → T7 → T8 → T9 → T10 → T14 → T13 → T11 → T16 → T12 → T15 → T17. (T14 precedes T13 for the `Registration` enum call site; T16 precedes T12 only in that both are independent — numeric order otherwise. T15's gate flips must run after every expect-removal task: T9, T10, T12, T13, T16.)

### Task 1: Baseline re-verification

**Files:** none (read-only).
**Interfaces:** Consumes — clean tree at HEAD `4650efc` + this plan. Produces — recorded baseline.

- [ ] **Step 1: Re-run the mechanical baseline**
  Run: `cargo fmt --check`; `cargo clippy --locked --all-targets -- -D warnings`; `cargo test --locked`
  Expected: fmt/clippy exit 0; tests 606 passed / 45 ignored / 0 failed.
- [ ] **Step 2: Re-run the cross-checks**
  Run: production `expect(` sites = 11 (`media.rs:175,638,691,714`, `compact_glow.rs:146,152`, `lyric_search.rs:286,364`, `lyric_provider.rs:203`, `window.rs:229`, `window_chrome.rs:521`); production `unsafe {` without `SAFETY:` in previous 4 lines = 143.
  Expected: counts match; any drift means the tree moved — re-verify affected findings before proceeding.

### Task 2: `SAFETY:` comments for every production `unsafe` block (F01)

**Files:** Modify — all `src/*.rs` with production `unsafe` (per-file site lists in F01 and the G1/G2/G7/G8 group notes).
**Interfaces:** Produces — `// SAFETY:` invariant line per block; `# Safety` sections on `unsafe fn`s (`dark_scrollbar::load/apply`, `island_surface::place`, `create_scratch_bitmap`, `WindowSurface::resize` contract sites, `blit`, `frame_proc` callees, preferences `unsafe fn`s at 1612…2078, `text::create_scratch_bitmap`). No signature or behavior change.

- [ ] **Step 1: Inventory**
  Run the per-file lists from F01/G1#3/G2#2/G7#1/G8#4/G6#13 plus `media.rs:991,1000`, `sha256.rs:19,27,38`.
  Expected: the full site list for this task (143 blocks by the 4-line heuristic, plus blocks whose `SAFETY:` sits further away get upgraded wording, not duplicates).
- [ ] **Step 2: Add one invariant line per block**
  Pattern: `// SAFETY: <owned resource + lifetime + why the call is valid here>` — e.g. `text.rs:387`: `bits is the owned DIB of scratch_size pixels, flushed above`; `animation.rs:38`: BOOL-sized initialized `i32`, synchronous call (fix sketch in G4 report); `accessibility.rs:340`: subclass ref-data `Arc` outlives removal on the UI thread (see F02 for the enforcement half in T3).
- [ ] **Step 3: Verify coverage + no behavior change**
  Run: cross-check script from T1 Step 2.
  Expected: 0 production blocks without `SAFETY:` within 4 preceding lines; `cargo test --locked` still 606/45.
- [ ] **Step 4: Full check + commit**
  Run: `.\scripts\check.ps1` — Expected: exit 0.
  `git commit -m "docs: state the safety invariant at every unsafe block"`

### Task 3: Accessibility `Host` thread-affinity + poison visibility + `BoundingRectangle` guard (F02, F09, F10)

**Files:** Modify — `src/accessibility.rs` (Host struct 187-190, `new` 192-206, `Drop` 314-324), tests in same file.
**Interfaces:** Consumes — existing `Host::new/update/set_hidden/focus_next/activate` signatures (unchanged). Produces — `Host` is `!Send + !Sync` via `PhantomData<*mut ()>` field `_ui_thread`.

- [ ] **Step 1: Write failing tests**
  Compile-fail intent documented as a test-side comment plus runtime tests: `bounding_rectangle_hidden_element_is_unavailable` (hidden node → `Err(UNAVAILABLE)`); poison test: panic while holding `Data` lock on a test thread, then assert first poison sighting logs (capture via the `AtomicBool` flag state, not stderr).
- [ ] **Step 2: Run to verify failure**
  Run: `cargo test --locked accessibility`
  Expected: FAIL — `BoundingRectangle` returns `Ok` rect for hidden element today.
- [ ] **Step 3: Implement**
  Add `_ui_thread: std::marker::PhantomData<*mut ()>`; check `SetWindowSubclass` (200) and `RemoveWindowSubclass` (321) returns, `eprintln!` on failure; apply `!alive || hidden → UIA_E_ELEMENTNOTAVAILABLE` guard in `BoundingRectangle` (541-557) matching `node()`; one-time poison log (`static POISON_LOGGED: AtomicBool`) at the `lock()` sites (208…656) via a small `lock_data()` helper.
- [ ] **Step 4: Run targeted tests**
  Run: `cargo test --locked accessibility`
  Expected: PASS (compile proves `!Send` only structurally — `Host` is constructed/dropped on the UI thread at `window.rs:240`, verify by `cargo build --locked`).
- [ ] **Step 5: Full check + commit**
  Run: `.\scripts\check.ps1` — Expected: exit 0.
  `git commit -m "fix: pin accessibility Host to the UI thread and surface poisoned state"`

### Task 4: Preferences dialog — Tab divide-by-zero, FFI status checks, crafted-message guards (F13, F14, F15)

**Files:** Modify — `src/preferences.rs` (`translate_message` Tab arm 1813-1835, `show` 1309-1498, `proc` 2277-2695, `button_raster` 506-552, action dispatch 2404-2467).
**Interfaces:** Consumes — `show(hwnd, &Settings, shortcut_available: bool) -> Result<(), String>` (signature unchanged). Produces — checked creation paths; `Err(String)` now includes the Win32 error (`format!("…: {error}")` with `io::Error::last_os_error()` captured before cleanup).

- [ ] **Step 1: Write failing tests**
  `tab_with_empty_order_returns_unhandled` (all controls disabled/null → `translate_message` returns `false`, no panic); `footer_ids_do_not_reach_controls_lookup` (id 1 in About mode and id 2/3 with first control action-bearing → no control action fires); `raster_extent_is_clamped` (synthetic `rcItem` with `right = i32::MAX, left = i32::MIN` → size clamped ≤8192, no alloc attempt).
- [ ] **Step 2: Run to verify failure**
  Run: `cargo test --locked preferences::tests::tab_with_empty_order_returns_unhandled` (and the other two)
  Expected: FAIL/panic on current code (divide-by-zero; footer misroute is unit-level via extracted dispatch predicate if needed — extract `control_action_for_id(id, controls) -> Option<LocalAction>` as the testable seam).
- [ ] **Step 3: Implement**
  Empty-order early return after `retain` (1813); check `CreateWindowExW`/`SetWindowSubclass`/`SetTimer`/`PostMessageW`/`CombineRgn` results with symmetric `DestroyWindow`+`UnregisterClassW` on every failure arm (add the missing one at 1373-1376); free the `Popup` box + destroy + unregister if `SetWindowLongPtrW` fails (1410); set `"Applying shortcut..."` only after `PostMessageW(...) != 0` (2455); null-check `lParam` at 2021/2325 and userdata at 2656; `saturating_sub(...).clamp(0, 8192)` raster extents (509-510, 2659-2662); `id >= 100` guard at 2407/2466.
- [ ] **Step 4: Run targeted tests**
  Run: `cargo test --locked preferences`
  Expected: PASS.
- [ ] **Step 5: Full check + commit**
  Run: `.\scripts\check.ps1` — Expected: exit 0.
  `git commit -m "fix: guard preferences tab order, creation failures, and crafted messages"`

### Task 5: Text GDI discipline (F03, F04, F05, F06)

**Files:** Modify — `src/text.rs` (337-433, 740-858, 1011-1039, 1115-1196), `src/canvas.rs` only if F08's sanitize moves (no — F08 is T6).
**Interfaces:** Consumes — `label_advance(&self, text: &str, px: f32, bold: bool) -> f32`, `label_mask(...) -> Option<Mask>` (signatures unchanged). Produces — RAII `FontSelectionGuard` restoring the previous font (+ `SetTextCharacterExtra(0)` for `draw_date`) on drop, including panic unwind.

- [ ] **Step 1: Write failing tests**
  `draw_time_failure_restores_previous_font` (force scratch failure via oversized label; assert selected font afterwards is the pre-call font — use existing native fixture seams; if GDI-state assertion is impractical in unit tests, pin via the guard type: a test that drops the guard mid-scope restores); `create_fonts_names_the_failed_face` (error string contains the face name).
- [ ] **Step 2: Run to verify failure**
  Run: `cargo test --locked text`
  Expected: FAIL on current code.
- [ ] **Step 3: Implement**
  Check `SelectObject` previous at 337/357/369/431/1115/475 (null/`HGDI_ERROR` → miss: skip candidate / `0.0` / `None`); RAII guard in `draw_time`/`draw_date`/`draw_seconds`/`label_mask`; log/`debug_assert!` at 1014/1039/1176/1185/1194 and name the failed font in `create_fonts` errors; `install_fonts` via temp-file + rename (house pattern `settings.rs:311-316`).
- [ ] **Step 4: Run targeted tests**
  Run: `cargo test --locked text`
  Expected: PASS.
- [ ] **Step 5: Full check + commit**
  Run: `.\scripts\check.ps1` — Expected: exit 0.
  `git commit -m "fix: restore GDI font selection on every text path"`

### Task 6: Canvas cache bounds + scale sanitization (F07, F08)

**Files:** Modify — `src/canvas.rs` (42-73), `src/text.rs:502-542` (key-advance-on-failure item from G7 Consider, fold in here).
**Interfaces:** Consumes — `Painter::mask(&mut self, text:&str, px:f32, bold:bool) -> Option<Mask>`, `width(...) -> f32`, `Painter::new(scale:f32, layer:TextLayer)`. Produces — sanitized scale (`finite && > 0.5 else 1.0`) shared by `Painter` and `TextLayer`; caches never store zero-width failures.

- [ ] **Step 1: Write failing tests**
  `painter_sanitizes_scale_below_half_and_nonfinite` (`Painter::new(0.25).scale == 1.0`, NaN → 1.0); `width_failure_is_not_cached` (failing label font → second call retries, observed via call count seam or by font-recovery); `update_in_failure_does_not_advance_key` (failed draw → next call retries same key).
- [ ] **Step 2: Run to verify failure**
  Run: `cargo test --locked canvas`
  Expected: FAIL today.
- [ ] **Step 3: Implement**
  Sanitize once in `Painter::new`, pass the same value to `TextLayer::new`; skip caching `0.0` width failures (mirror `mask()`); byte-budget eviction: track Σ(key.len() + coverage.len()) with a 32 MiB ceiling alongside the count caps (keep 800/4000 clear-all as backstop); `update_in` advances the key portion only on `Some`.
- [ ] **Step 4: Run targeted tests**
  Run: `cargo test --locked canvas`
  Expected: PASS.
- [ ] **Step 5: Full check + commit**
  Run: `.\scripts\check.ps1` — Expected: exit 0.
  `git commit -m "fix: bound canvas caches by bytes and sanitize painter scale"`

### Task 7: Settings path + durability (F11, F12)

**Files:** Modify — `src/settings.rs` (305-318, 443-446).
**Interfaces:** Consumes — `config_path() -> Option<PathBuf>`, `Settings::save_to(&self, path:&Path) -> Result<(),io::Error>` (signatures unchanged). Produces — empty `APPDATA` → `None` (caller already handles `None` how? verify: `load()`/`save()` callers must tolerate `None` — if any unwraps, fix that caller in this task).

- [ ] **Step 1: Write failing tests**
  `empty_appdata_yields_no_config_path` (settings tests already mutate env under `APP_DATA_LOCK` at 558; follow that pattern); `concurrent_saves_do_not_collide_on_temp_name` (two saves, distinct temp names via pid+counter — assert no `NotFound`).
- [ ] **Step 2: Run to verify failure**
  Run: `cargo test --locked settings`
  Expected: FAIL today (relative path produced).
- [ ] **Step 3: Implement**
  `.filter(|v| !v.is_empty())` in `config_path` (443-446); unique temp name (`settings.ini.tmp-{pid}-{counter}`); `sync_all()` the temp file before rename (power-loss durability).
- [ ] **Step 4: Run targeted tests**
  Run: `cargo test --locked settings`
  Expected: PASS.
- [ ] **Step 5: Full check + commit**
  Run: `.\scripts\check.ps1` — Expected: exit 0.
  `git commit -m "fix: reject empty APPDATA and make settings saves durable and unique"`

### Task 8: Preferences control resync + reflow logging (F16)

**Files:** Modify — `src/preferences.rs` (834-869, 1522-1524, 2053-2055, 2331, 2368).
**Interfaces:** Consumes — `update_controls(...)`, `update(...)` (signatures unchanged). Produces — native check state always re-derived from the model after command application.

- [ ] **Step 1: Write failing test**
  `rejected_command_resyncs_native_check_state` (simulate no-change command; assert `BM_SETCHECK` re-emitted from model — use existing native fixture patterns from `update_controls` tests 4637-4697).
- [ ] **Step 2: Run to verify failure**
  Run: `cargo test --locked preferences::tests::rejected_command_resyncs_native_check_state`
  Expected: FAIL today.
- [ ] **Step 3: Implement**
  After applying `updates` in `update()`, resync all choice controls via `SendMessageW(hwnd, BM_SETCHECK, usize::from(selected), 0)`; log `reflow` errors (`eprintln!("settings reflow failed: {error}")`); `debug_assert_eq!` on control-list lengths in `update_controls` (834).
- [ ] **Step 4: Run targeted tests**
  Run: `cargo test --locked preferences`
  Expected: PASS.
- [ ] **Step 5: Full check + commit**
  Run: `.\scripts\check.ps1` — Expected: exit 0.
  `git commit -m "fix: resync native checkbox state after rejected settings commands"`

### Task 9: Player/compact/animation/glow/render correctness + hardening (F17, F18, F19, F20, F21-half)

**Files:** Modify — `src/player.rs` (183-217, 426-463, 728-768, 1339-1375), `src/compact.rs` (10-16, 45-143, 324), `src/compact_glow.rs` (15-33, 71-98, 142-153), `src/animation.rs` (176-193, 213-228, 301-326), `src/render.rs` (49-94).
**Interfaces:** Consumes — `Presentation::update/draw`, `Player::refresh/draw_at`, `SpringTuning { expand_response_seconds, expand_damping }` (fields unchanged). Produces — sanitized tuning (finite-or-default, response ∈ [0.05, 2.0], damping ∈ [0.0, 3.0]); artwork layer stack on interruption; `render_frame` decision deferred to T15 (do not touch here except the two `expect`s in compact_glow → `pixel[0].max(pixel[1]).max(pixel[2])`).

- [ ] **Step 1: Write failing tests**
  `artwork_rapid_change_keeps_composite` (A→B→C mid-fade: at interruption frame, A still contributes >0 — assert via pixel sampling seam already used in player tests); `toggle_grace_does_not_cross_track_change`; `compact_reduced_motion_snaps_and_holds_pulse` (`force_reduced_motion(true)`: `mix == 1.0` immediately, `wait_pulse == 1.0`); `spring_tuning_sanitizes_nonfinite` (0/negative/NaN/inf → finite defaults, settles); `below_compact_target_settles`.
- [ ] **Step 2: Run to verify failure**
  Run: `cargo test --locked player compact animation`
  Expected: FAIL today (pop, cross-track pause, pulse oscillation, NaN tuning).
- [ ] **Step 3: Implement**
  Track-change clears `pending_toggle` before grace application (top of `refresh`); artwork interruption snapshots current composite layers (reuse `compact::Presentation::layers` shape: Vec of (image, alpha)); `reduced_motion()` checks in `Presentation::update` (clear `previous`) and `wait_pulse` (return 1.0); seek-duration guard mirroring `position_at` (`if !(t.duration.is_finite() && t.duration > 0.0) { return; }`); `LyricEdgeFade` length guard via `.get(start..start+row_bytes)`; glow `elapsed.min(0.1)` clamp + finite guards at `draw_with_compact_mix` entry; tuning sanitize in `new_with_tuning`/`set_tuning`; per-axis overshoot `min` follows target (`animation.rs:301-326`); render early-return on non-finite `scale`/`top_margin`/state fields (after `pixels.fill(0)`); compact `(word.end-word.start).max(0.001)` + fill clamp at 324.
- [ ] **Step 4: Run targeted tests**
  Run: `cargo test --locked player compact animation render compact_glow`
  Expected: PASS.
- [ ] **Step 5: Full check + commit**
  Run: `.\scripts\check.ps1` — Expected: exit 0.
  `git commit -m "fix: player crossfade and toggle state, compact reduced motion, spring sanitization"`

### Task 10: Lyric search dialog — cache key, spawn-commit ordering, fatal-vs-cosmetic failures (F22, F23, F24, F25)

**Files:** Modify — `src/lyric_search.rs` (238-321 RowKey, 1169-1333 search/fetch/clear, 1838-1840, 2221-2239, 2350-2358), tests in same file.
**Interfaces:** Consumes — `Session`/`Mailbox` core (unchanged semantics). Produces — `results_epoch: u64` in dialog `State`, bumped in `clear_results` (single choke point) and included in `RowKey`; commit-on-spawn-success ordering in `search()`/`fetch()`; a spawn seam for tests: `search_worker`/`fetch_worker` remain `WorkerHandle` but the commit decision moves to `begin_search` returning a `Job` built from a peeked revision (no close), with `session.close()`+clear only on `Ok(true)`.

- [ ] **Step 1: Write failing tests**
  `title_only_mutation_misses_row_cache` (mutate only `title` in stored result, bump epoch via the same replacement path production uses, assert re-raster); `spawn_failure_preserves_previous_results` (inject failing spawn via seam — fake `WorkerHandle` behavior behind a `#[cfg(test)]` flag or trait object chosen during implementation, keeping production concrete); `name_results_failure_keeps_dialog` (native fixture: dialog still created); `poisoned_mailbox_still_delivers` (panic a holder thread, then `deliver`/`poll`/`close` recover — the missing AUDIT regression test).
- [ ] **Step 2: Run to verify failure**
  Run: `cargo test --locked lyric_search`
  Expected: FAIL today (title-only mutation hits cache; spawn-fail clears results; poison test has no recovery path exercised).
- [ ] **Step 3: Implement**
  Epoch in `RowKey` (+ bump audit: every `session.results` replacement path — `poll` Results arm, `edited`, `reset`, `search` — must pass through `clear_results` or bump; fix any that don't); search/fetch commit-after-spawn; `name_results` failure → `eprintln!` only (2350 split); `create()` painter/surface failures route through `native_ui::notice` (2221, 2234); log `catch_unwind` payloads (`downcast_ref::<&str/String>()`, 1253/1324); `LB_ADDSTRING` return checked (1409); `eprintln!` painter fallback (1838); convert expects at 286/364 to `if let`/`Err` propagation (364: return `Err` from `update`); `try_borrow_mut` guard in `access` (979-986).
- [ ] **Step 4: Run targeted tests**
  Run: `cargo test --locked lyric_search`
  Expected: PASS.
- [ ] **Step 5: Full check + commit**
  Run: `.\scripts\check.ps1` — Expected: exit 0.
  `git commit -m "fix: lyric search cache epoch, spawn-failure preservation, non-fatal naming"`

### Task 11: Updater security + correctness (F40, F41, F42, F43, F44, F45, F46, F47)

**Files:** Modify — `src/update.rs` (41-150, 330-371, 652-748, 784-808, 906-1167, 1237-1282, 1305-1476, 1478-1544, 1598-1695), `.github/workflows/release.yml` (signing step, Step 0); `src/sha256.rs` only via T16's `hash_file` signature (consume, don't redefine). No `Cargo.toml` change (CNG ECDSA uses the already-enabled `Win32_Security_Cryptography` feature).
**Interfaces:** Consumes — `update_ready() -> bool`, `take_ready() -> bool`, `restart_for_update() -> bool` (1286-1337, unchanged); `crate::sha256::hash_file(path, max_bytes) -> Result<[u8;32], String>` (T16 produces; this task updates the call site at 913 to pass the download cap const). Produces — `verify_detached_signature(digest: &[u8; 32], signature: &[u8], public_blob: &[u8]) -> Result<(), String>` (CNG `BCryptImportKeyPair`/`BCryptVerifySignature`; internal fn takes the blob so tests use a fixture keypair, production passes `SIGNING_PUBLIC_KEY_BLOB: [u8; 72]` — `BCRYPT_ECCKEY_BLOB` header + P-256 x||y); `UpdateState.confirmed_tag: Option<String>` (additive, tolerant parse); `parse_rfc3339` total over all inputs.

- [ ] **Step 0: Signing prerequisite (decided: ECDSA detached, see Decisions)**
  Generate an ECDSA P-256 keypair outside the repo. Store the private key as the GitHub Actions secret `HIYODYNA_SIGNING_KEY` (raw 32-byte scalar, hex); embed only the public `ECCPUBLICBLOB` (72 bytes) as `SIGNING_PUBLIC_KEY_BLOB`. Add a release-workflow step after the `.sha256` asset is produced: sign the 32-byte digest, emit `HiyoDyna.exe.sig` (64-byte raw R||S, hex), fail the release if the secret is absent. **Gate rule:** app-side enforcement lands in this task only together with that workflow step — never ship an app that rejects every existing (unsigned) release asset it might fetch; pre-change apps are unaffected (bootstrap). Document key custody + the residual CI-compromise limit in `update.rs` module docs.
- [ ] **Step 1: Write failing tests**
  `parse_rfc3339_rejects_huge_year` (`"999999999999-01-01T00:00:00Z"`, month 13, Feb 29 non-leap/1900 leap edge, `+24:00`, second 61 → all `None`); `unsigned_staged_exe_is_rejected` (stage the unsigned test exe with matching forged manifest → apply returns `Err`, `failed_tag` recorded, installed untouched); `old_binary_survives_until_confirmed` (cleanup with no `confirmed_tag` keeps `.old`; with confirmation deletes it); `manifest_validation_rejects_bad_tag_and_sha`; `stable_uses_latest_when_atom_fails` (fetcher seam).
- [ ] **Step 2: Run to verify failure**
  Run: `cargo test --locked update`
  Expected: FAIL today (overflow panic in debug on huge year; forged pair applies; `.old` deleted).
- [ ] **Step 3: Implement (security core)**
  `parse_rfc3339`: 4-digit year `0..=9999` + `checked_mul/checked_add` in `days_from_civil`; drop-guard reset of `CHECK_STATE.in_flight` in the worker loop (1240-1273); `verify_detached_signature` via CNG (`BCryptOpenAlgorithmProvider(BCRYPT_ECDSA_P256_ALGORITHM)` → `BCryptImportKeyPair(ECCPUBLICBLOB)` → `BCryptVerifySignature`, destroy/close on every path, `// SAFETY:` per T2 pattern): fetch the `.sig` asset beside `.sha256` in `download_and_stage`, verify over the in-memory digest before writing the manifest and stage the signature as `HiyoDyna.update.sig`; at apply time recompute the digest (`hash_file` capped, T16) and re-verify from the staged `.sig` before rename/launch (958 area) — missing `.sig` fails closed (`failed_tag` + discard, same shape as the hash-mismatch path at 914-922); harden `parse_manifest` (tag/sha/published validation, duplicate + control-char rejection), cap all reads at 64 KiB, `.part`+rename writes for manifest/state; `parse_atom` → `Result`, Stable continues latest-only on atom error; mutex try-acquire around `download_and_stage` + discard sites (or process-start single-instance — pick try-acquire, abort check otherwise); `is_dev_build_path` check inside `run_apply_helper` after exe resolution (1368) + `log()` every refusal; one comparable definition shared by `classify`/`should_apply` (115 vs 701-712); `same_executable_path(&Path, &Path)` wide-unit compare.
- [ ] **Step 4: Implement (rollback health)**
  `confirm_running_version()` writes `confirmed_tag` (called once from `run_loop_inner` after first successful present — coordinate with T13's loop; if T13 hasn't landed, call from `window.rs` clock-tick arm minimally); `cleanup_old_binary` deletes `.old` only when `confirmed_tag == applied_tag` (or no `.old` provenance); keep `.old` otherwise.
- [ ] **Step 5: Run targeted tests**
  Run: `cargo test --locked update sha256`
  Expected: PASS.
- [ ] **Step 6: Full check + commit(s)**
  Run: `.\scripts\check.ps1` — Expected: exit 0.
  `git commit -m "fix: validate update dates and manifests, verify detached ECDSA signature, keep rollback until confirmed"` (split into two commits if Step 3/4 are large: dates+manifests first, signature+rollback second; the release-workflow signing step commits separately as `ci: sign release digests with ECDSA P-256`).

### Task 12: native_ui + window_chrome ownership and guards (F48, F49, F50, F52, F53)

**Files:** Modify — `src/native_ui.rs` (210-322, 432-452, 839-876, 945-980, 1188-1360), `src/window_chrome.rs` (94-171, 217-260, 297, 362-551).
**Interfaces:** Consumes — `WindowSurface`, `FramePump`, `Chrome` (internal). Produces — `!Send` markers on `WindowSurface`/`FramePump`/`Chrome`; transactional `install` (failure = no subclass, original styles restored, created buttons destroyed, box reclaimed); double-install rejected via window property marker.

- [ ] **Step 1: Write failing tests**
  `toggle_failure_rolls_back_expanded_state` (force `SetWindowPos` failure seam or assert state only flips after success by construction — extract the decision into a pure helper if FFI failure can't be injected); `frame_proc_with_null_data_is_safe` (call with data 0 → `DefSubclassProc`, no deref); `install_failure_leaves_no_subclass` (native fixture: failing button creation → `GetWindowSubclass` absent afterwards).
- [ ] **Step 2: Run to verify failure**
  Run: `cargo test --locked window_chrome native_ui`
  Expected: FAIL today.
- [ ] **Step 3: Implement**
  Transactional `install` + double-install marker (`HiyoDynaChromeInstalled` prop, checked at entry, cleared in `WM_NCDESTROY`); `toggle`: `unwrap_or(current)` for restore rect, `SetWindowPos` checked with rollback of `motion.expanded` + property; null-data guard at `frame_proc` entry (297); `!Send` via `PhantomData<*mut ()>` on the three types (+ `UpdateMutex` affinity documented in T11); cast-before-multiply / `saturating_sub` / null-`lparam` guards per F52 site list; state-changing return checks per F53 (region null → skip `SetWindowRgn`, brush null fallback, `TrackMouseEvent` results, USERDATA failure frees the `Notice` box); delete dead `MAXIMIZE` arm (362-380); `composite_rects` empty-slice early return (455-466).
- [ ] **Step 4: Run targeted tests**
  Run: `cargo test --locked window_chrome native_ui`
  Expected: PASS.
- [ ] **Step 5: Full check + commit**
  Run: `.\scripts\check.ps1` — Expected: exit 0.
  `git commit -m "fix: transactional window chrome install and native UI guards"`

### Task 13: Window loop — update-restart ordering, resize/scale consistency, extraction (F26, F27, F28, F29, F30)

**Files:** Modify — `src/window.rs` (125, 193, 756, 1194-1208, 1276-1301, 1331-1344, 1715-1718, 2112-2136, 2431, 2484, 2912-3173), `src/update.rs` only if `confirm_running_version` hook lands here (T11 owns it).
**Interfaces:** Consumes — `update::update_ready() -> bool` (peek), `update::restart_for_update() -> bool`, `update::take_ready() -> bool` (1286-1337). Produces — private `fn try_update_restart(deferred: bool) -> bool` (peek+conditions → restart → take on success only); `fn open_settings(hwnd: HWND, settings: &mut Settings, shortcut_available: bool) -> Result<(), String>`; `surface.draw` keeps its signature (scale-consistency fixed at the call site, not by parameter removal — smaller diff).

- [ ] **Step 1: Write failing tests**
  `failed_restart_keeps_ready_flag` (extract the decision: with `restart` forced false, `update_ready()` still true afterwards — test `try_update_restart` against injected seams or atomic state directly); `display_refresh_keeps_old_scale_on_resize_failure` (resize-failure seam: after `WM_APP_REFRESH_DISPLAY` handling with failing resize, loop `scale` unchanged).
- [ ] **Step 2: Run to verify failure**
  Run: `cargo test --locked window`
  Expected: FAIL today (flag consumed; scale overwritten).
- [ ] **Step 3: Implement**
  `try_update_restart` used by both sites (1197-1207, 1332-1343), deleting the duplication; call `update::confirm_running_version()` once after the first successful `present` (local `confirmed: bool` guard in `run_loop_inner` — consumed by T11 Step 4); refresh arm: resize first, assign `scale` only on `Ok` (1277-1300); `present()` publishes bounds/origin only after `UpdateLayeredWindow` success (2124-2136 → after 2162 check); check/log `SetTimer` (2431, 2484), `SetCapture` (756), `SelectObject` restore in `resize` (2112), `PostMessageW(WM_CLOSE)` (3058 — only latch `ExitAction::Restart` after successful post), `SetProcessDpiAwarenessContext` (125); capture `GetLastError` immediately in `update_input_style` (1715-1716); log restart-helper spawn failure (193); extract `on_hover(inside)` tolerate-pair helper (six sites) and `open_settings` wrapper (2912-2975; bundle loop state for `apply_tray_command`/`apply_quick_action` only if extraction stays mechanical); monitor-rect cache refreshed on `WM_APP_REFRESH_DISPLAY` (914-924, 911); wrap hardcoded tray strings (237, 358, 3177-3179, About 3079-3084) in `crate::i18n::tr` + catalog entries EN/VI; `window.rs:229` expect → `#[expect(clippy::expect_used, reason = "assigned two lines above")]` in preparation for T15.
- [ ] **Step 4: Run targeted tests**
  Run: `cargo test --locked window`
  Expected: PASS.
- [ ] **Step 5: Full check + commit**
  Run: `.\scripts\check.ps1` — Expected: exit 0.
  `git commit -m "fix: retry-safe update restart, scale-consistent display refresh, loop extraction"`

### Task 14: Small native files — registry bound, hotkey ownership, tray ordering, stale caches (F31, F32, F33, F34, F35, F36, F37, F38)

**Files:** Modify — `src/autostart.rs` (76-122), `src/hotkey.rs` (78-94), `src/tray_icon.rs` (23-116), `src/tray.rs` (49-93), `src/quick_menu.rs` (42-62, 247), `src/island_surface.rs` (11-109), `src/window.rs` hotkey call site (3015-3031 region, minimal).
**Interfaces:** Consumes — `TrayIcon::create(size: u32, accent: [u8;3]) -> Option<Self>`. Produces — `enum Registration { Existing((i32, Shortcut)), Created((i32, Shortcut)), Invalid, RegisterFailed }` returned by `hotkey::registration(...) -> Registration` (replaces `Option<(i32, Shortcut)>`); `read_value() -> Result<Option<String>, String>` in autostart; `Menu::handle`/`TrayIcon::handle` become `pub(crate) unsafe fn` with `# Safety` docs (call sites in tray.rs gain `// SAFETY:` lines).

- [ ] **Step 1: Write failing tests**
  `read_value_caps_oversized_registry_value` (pure seam: factor the retry-size computation into a testable `retry_needed(size_bytes: u32) -> Option<usize>` returning `None` above 64 KiB+1); `registration_existing_is_distinguishable` (unchanged binding → `Existing`, fresh → `Created`); `tray_icon_rejects_absurd_size` (`create(0)` exists; add `create(u32::MAX)` → `None` without allocation attempt — assert via early return); `set_accent_keeps_old_icon_until_modify_succeeds` (ordering by construction; if shell interaction can't be faked, pin by extracting `swap_icon` helper with injected modify result).
- [ ] **Step 2: Run to verify failure**
  Run: `cargo test --locked autostart hotkey tray_icon tray`
  Expected: FAIL today.
- [ ] **Step 3: Implement**
  Cap `needed` at 64 KiB+1 (autostart 97-98) + `Result` error mapping (F35); `Registration` enum + update `window.rs` rebinding call site to drop the equality workaround (3015-3031, 3107); size range `1..=256` guards in `TrayIcon::create`/`render_tray_pixels` + `usize` indices; unsafe handle getters with Safety docs; tray `set_accent` commit-on-success (keep old in local, MODIFY, then assign; restore `data.hIcon` on failure) + `GetLastError` on `NIM_ADD` + log MODIFY/DELETE failures; `BODY` cache validated via `IsWindow` before use + checked `GetWindowRect`/`GetCursorPos` with explicit fallback; quick_menu popup re-resolved when `IsWindow` fails; `saturating_add` in `adjacent_rect`/`fit_rect` (42-43, 49, 60).
- [ ] **Step 4: Run targeted tests**
  Run: `cargo test --locked autostart hotkey tray_icon tray quick_menu island_surface`
  Expected: PASS.
- [ ] **Step 5: Full check + commit**
  Run: `.\scripts\check.ps1` — Expected: exit 0.
  `git commit -m "fix: bound registry reads, hotkey registration ownership, tray icon swap ordering"`

### Task 15: Lint gate completion + global mechanical batch (F39, F51, F21, globs/allows/casts)

**Files:** Modify — `Cargo.toml` (`[lints.clippy]`), `clippy.toml`, plus scoped edits: `src/native_ui.rs` (510-624 allows), `src/render.rs` (32-47), glob imports (`window.rs:29`, `preferences.rs:15,22`, `lyric_search.rs:170,178`, `accessibility.rs:11`, `fullscreen.rs:55`, `island_surface.rs:9`, `quick_menu.rs:6`, `window_chrome.rs:59,62`, `native_ui.rs:42,142,435,950,989-993`), `#[allow]` reasons (11× `too_many_arguments` sites: text 1206/1223/1328/1357, window 2466…2983 minus those removed in T13; 5× `non_snake_case` accessibility).
**Interfaces:** Consumes — all module tasks landed (expects removed/converted). Produces — gate: `expect_used = "warn"`, `fn_params_excessive_bools = "warn"` with `max-fn-params-bools = 1` (fix >1-bool signatures: quick_menu create/show family), crate-level cast allows with reasons, `undocumented_unsafe_blocks = "warn"` (mechanizes F01).

- [ ] **Step 1: Remove stale allows + decide dead helpers**
  Delete allows at `native_ui.rs:510,562,583,624` (verified production-used); `section_header` (528) and `render_frame` (render.rs:32) → `#[cfg(test)]` (drop allows) or delete with tests adjusted — pick `#[cfg(test)]` to preserve the reference implementations.
- [ ] **Step 2: Convert remaining bare allows**
  `too_many_arguments` → `#[expect(clippy::too_many_arguments, reason = "…")]` per site (or bundle params where T13 already extracted helpers); `non_snake_case` → expect with reason `trait-dictated COM names` (accessibility 417…654).
- [ ] **Step 3: Enumerate glob imports**
  Replace each external-crate glob with the explicit symbol list actually used (compile-driven); keep `use super::*` in tests (accepted exception).
- [ ] **Step 4: Flip the gates**
  `Cargo.toml`: `expect_used = "warn"`; add `fn_params_excessive_bools = "warn"`; `clippy.toml`: `max-fn-params-bools = 1`; add reason comments to blanket allows 57-60 or drop entries that are no longer needed; add cast-family allows (`cast_possible_truncation`, `cast_sign_loss`, `cast_precision_loss`, `cast_possible_wrap`, `borrow_as_ptr`) with a `Cargo.toml` comment citing Win32/DPI idiom (targeted cast fixes already landed in T4/T12/T14 — this is the residual deliberate idiom, not a blanket excuse); add `undocumented_unsafe_blocks = "warn"`.
  Run: `cargo clippy --locked --all-targets -- -D warnings`
  Expected: exit 0. Fix any newly-surfaced sites in this task (bool-param signatures get options structs only where >1 bool; internal named bools at ≤1 stay).
- [ ] **Step 5: Full check + commit**
  Run: `.\scripts\check.ps1` — Expected: exit 0, tests still 606+new / 45 ignored (test count grows from added tests; record the new number in the commit body).
  `git commit -m "chore: complete lint gate (expect, bool params, unsafe docs) and remove stale allows"`

### Task 16: Media/lyrics/provider/net/sha256 — condvar race, parser bombs, spawn/poison/redirect policy (F54, F55, F56, F57, F58, F59, F60, F61, F62, F63, F64, F65, F66, F67)

**Files:** Modify — `src/media.rs` (340-363, 385-390, 438-502, 584-654, 688-759, 761-838, 1023-1353), `src/lyrics.rs` (26, 125-140, 316-358, 416-549), `src/lyric_provider.rs` (101-200, 311-331, 644-690, 863-888), `src/net.rs` (14-17 — `Debug`/`Error` only), `src/sha256.rs` (14-48).
**Interfaces:** Consumes — `crate::net::get_with_timeout` redirect policy shape (32-44) to mirror. Produces — `hash_file(path: &Path, max_bytes: u64) -> Result<[u8; 32], String>` (T11 consumes); `wait(operation, timeout, stop: &AtomicBool) -> Result<T>` (callers at 765, 769, 781, 805, 1077 updated); length-prefixed track key via existing `length_prefix()` pattern (`lyric_provider.rs:894-896`); `Provider` passed by value into `request_optional`.

- [ ] **Step 1: Write failing tests**
  `mailbox_close_never_loses_wakeup` (stress: N iterations racing `take` vs `close` without test-side lock sync, assert `take` returns within deadline — use a bounded join with timeout so failure is a test failure, not a hang); `yaml_alias_bomb_is_rejected` (anchored 8 KiB scalar aliased 100k× in flow sequence → `parse_lyricsfile` returns `None`); `enhanced_lrc_degenerate_input_is_linear` (`"<"×10⁶` and `"<a"×5×10⁵+">"` complete — assert result, keep runtime sane by construction speed, no timing assert); `track_key_distinguishes_newline_fields`; `provider_client_refuses_downgrade_redirect` (loopback server via existing net test patterns adapted to provider client builder seam — if client is private, factor `client_with_policy` for test); `hash_file_rejects_oversized` (sparse/temp file > cap via small test cap parameter).
- [ ] **Step 2: Run to verify failure**
  Run: `cargo test --locked media lyrics lyric_provider sha256`
  Expected: FAIL/timeout on current code (mailbox test may hang — run it with the test harness timeout discipline: bounded worker join in the test itself).
- [ ] **Step 3: Implement**
  `close()` predicate-under-lock (F54 fix sketch); single-pass `enhanced_words` (remember next `>`); budgeted lyricsfile deserialization (counting visitor over lines/words/scalar-bytes + alias rejection pre-scan; LRC stays as-is); spawn `Result` propagation (`shutdown` reaper fallback per F57, `retire` expect → `debug_assert` + detach); `wait` stop-param + `ErrorCode` fallback (never `S_OK`) + `checked_add` deadline; one poison policy — `into_inner()` recovery for `state`/`commands`/mailbox/provider-statics with the existing comment style (727-730), deleting silent-drop sites (602, 609, 722, 1171…), log-once via shared helper if trivial; provider `Provider`-by-value + redirect policy mirroring `net.rs:32-44`; `hash_file` cap; length-prefixed `read_session` key (811); `transport_terminal` error→terminal (385-390); rank-key precomputation (311-331); cache-read `take(2_000_001)` + `*.tmp` prune (680-690, 863-888); NTSTATUS `as u32` formatting + BCrypt close check (sha256 21-40); serde error formatting in `read_json` (137); reject negative timestamp segments + clamp LRC offset ±86400 (lyrics 125-140, 340); delete or document `generation_revision` (873).
- [ ] **Step 4: Run targeted tests**
  Run: `cargo test --locked media lyrics lyric_provider net sha256`
  Expected: PASS.
- [ ] **Step 5: Full check + commit**
  Run: `.\scripts\check.ps1` — Expected: exit 0.
  `git commit -m "fix: mailbox wakeup race, parser input bounds, spawn and poison policies, redirect downgrade"`

### Task 17: Final verification, docs sync decision, audit supersession

**Files:** Modify — `README.md`/`README_vn.md` only if behavior text changed (tray status localization in T13 is a bugfix toward documented behavior — check both READMEs' accessibility/i18n claims; update together if text changes); `AUDIT.md` (untracked root file — leave untouched unless the user asks to commit it; instead this plan is the durable record).
**Interfaces:** Consumes — T1–T16 landed. Produces — verification record appended to this plan.

- [ ] **Step 1: Full suite**
  Run: `.\scripts\check.ps1`
  Expected: exit 0; record final passed/ignored counts here (baseline was 606/45 — new tests increase passed).
- [ ] **Step 2: Cross-check sweep**
  Run: production `unwrap()` = 0, `expect(` = 0 outside `#[expect(..., reason)]` sites (window.rs:229), blocks without `SAFETY:` = 0, `TODO/FIXME` = 0, `cargo clippy … -W clippy::pedantic` cast-family count recorded (residual deliberate idiom under T15 allows).
  Expected: all zero except documented `#[expect]` sites.
- [ ] **Step 3: Docs decision**
  If any user-facing behavior changed (update verification rejecting unsigned builds, tray localization), update `README.md` + `README_vn.md` together per AGENTS.md; otherwise record "no user-facing text change" here.
- [ ] **Step 4: Append the validation record to this plan** (commands, outputs, counts, commit hashes per task) and commit:
  `git commit -m "docs: record native audit remediation validation"`

## Self-review

Self-review run against the full findings list (F01–F67) and the 2026-12-11 request (read every line, fix plan for all defects, self-check each):

1. **Spec coverage** — every finding maps to a task: F01→T2; F02,F09,F10→T3; F13,F14,F15→T4; F03–F06→T5; F07,F08→T6; F11,F12→T7; F16→T8; F17–F20→T9; F22–F25→T10; F40–F47→T11; F48–F50,F52,F53→T12; F26–F30→T13; F31–F38→T14; F39,F51→T15; F54–F67→T16; F21→T15 (decided in T15 Step 1). Consider-batch items are folded into their module tasks where mechanical (csrf guards, allows, globs) or explicitly deferred with reasons: bool-parameter enums on internal helpers (named call sites; only >1-bool signatures are forced by T15's threshold), per-frame allocation micro-optimizations without profiling evidence, `SmoothScroll` NaN ingress (no external callers), countdown digit-boundary pop (cosmetic). No finding is left taskless.
2. **Step scan** — each step is one checkable action with its verification command and expected output. Two steps carry an explicit fork, both decided by the implementer with recorded rationale rather than left vague: T11 Step 0 (signing prerequisite — gate flip forbidden without it) and T14/T15 test-seam choices (extraction vs native fixture, following existing test patterns in each file).
3. **Type consistency** — `hash_file(path, max_bytes)` (T16 produces, T11 consumes at `update.rs:913`); `Registration` enum variants `Existing/Created/Invalid/RegisterFailed` (T14; `window.rs` rebinding site migrated in T14, T13 runs after and keeps the migrated call); `try_update_restart(deferred: bool) -> bool` (T13, consumes `update_ready`/`restart_for_update`/`take_ready` at `update.rs:1286-1337` unchanged); `verify_detached_signature(digest: &[u8; 32], signature: &[u8], public_blob: &[u8]) -> Result<(), String>` + `SIGNING_PUBLIC_KEY_BLOB` (T11; no `Cargo.toml` change); `confirmed_tag` additive `UpdateState` field (T11, tolerant parse — old state files still parse); `wait(operation, timeout, stop)` (T16, five call sites updated in the same task); `RowKey` gains `results_epoch: u64` (T10 — replaces the title/artist/album field option; bump choke point is `clear_results`, with an audit of the four replacement paths listed in F22). No task changes a signature another task depends on without naming the consumer.
4. **Review Focus coverage** — hostile input (T4 null-`lParam`/raster clamps, T10 cache epoch, T11 date/manifest validation, T14 registry cap, T16 YAML/LRC bounds — each with a failing-test step naming the malformed input); spawn/timer failure degrades (T4 timer/post checks, T10 spawn preservation, T13 `SetTimer`/`SetCapture` checks, T16 spawn-`Result` propagation); ordinal FFI invariants (T2 SAFETY comments including every `transmute` in `dark_scrollbar.rs`, T14 handle-getter `unsafe` marking); GDI/COM ownership on error paths (T5 RAII guard, T12 transactional `install`, T3 subclass checks); one poison policy (T16 `into_inner` recovery for media/provider + T3 log-once for accessibility, deleting silent-drop sites).
5. **Proportion** — findings carry the evidence (file:line, rule, consequence) once; tasks reference finding IDs and add only the test names, signatures, and verification commands an implementer cannot derive alone. No task body restates a finding's fix sketch verbatim beyond the decisive code shape.

Known risks and decisions recorded for the reviewer: (a) F41's ECDSA gate (decided 2026-12-11) is only shippable tied to the release-workflow signing step — T11 Step 0 sequences key generation, CI secret, and bootstrap order so the app never rejects every existing unsigned asset; residual CI-compromise exposure is documented, not hidden; (b) F55's counting-visitor floor works regardless of `serde_yaml` event-API availability; (c) T15's cast-family allows are a deliberate, scoped idiom decision for Win32/DPI casts (2,291 pedantic hits are mostly this), with targeted truncation fixes already assigned to T4/T12/T14 — the reviewer should challenge any cast site the module tasks missed; (d) test-count expectations will drift upward as T1–T16 add tests — T17 records the actuals rather than the baseline 606.


## Validation record (2026-12-12)

Final verification on branch `native-audit-remediation` (base `4650efc`):

- `scripts/check.ps1` (fmt, clippy `-D warnings`, tests, build): exit 0.
  Tests: **658 passed, 0 failed, 46 ignored** (baseline 606/45 at audit start).
- Cross-check sweep: production `unwrap`/`expect` = 0 (enforced by the
  T15 clippy gates with test allowances); production unsafe blocks all
  carry `SAFETY:` notes (enforced by `undocumented_unsafe_blocks`);
  `TODO`/`FIXME` in `src/` = 0. Pedantic clippy: 2259 warnings, of which
  ~2167 are cast-family mentions - the residual deliberate Win32/DPI cast
  idiom covered by the scoped allows added in T15.
- Release build (`cargo build --release --locked`): succeeds; stripped
  LTO `opt-level = "s"` executable is 4,903,424 bytes.
- Commits (20): bcce1b0 (T2), 2e30554 (T3), 0bcdf1e (T4), 38132be (T5),
  0e229dd (T6), 4d27303 (T7), d76e888 (T8), 584bfc5 (T9), a6413bd (T10),
  f31366b (T14), 00e6c63 (T13), 6d9168a + dd297c8 (T11 + CI signing),
  384d28a (T16), 6659e62 / a156bac / 4b7cda6 / 2d7d152 (stability
  follow-up batch: lyric/artwork retry, hover dwell + second-instance
  activation, update download retry + release profile, failure ring),
  7f4cd56 (T12), e544125 (T15).
- User-facing text updated in `README.md` and `README_vn.md` together:
  hover now describes resting briefly before expanding; update
  verification now mentions the release signature rejecting unsigned
  downloads.
- Task 1 (baseline) closed at the base commit; tasks 2-16 and this
  validation are recorded in the execution ledger.
