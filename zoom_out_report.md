# Stage 5 — Initial Zoom Out Review

*   Target: `docs/designs/pixeltorrent.md` (full file)
*   FeatureRange: 1..85, DetailedRange: 86..End
*   GoldfishContext: none
*   Date: 2026-12-14

## Reviewer 1 — Skeptical Architect (Zoom Out)

Reuse check: listed `C:\Users\thorz\OneDrive\Desktop\PixelTorrent` — only `docs/` plus `design_draft.md`. Greenfield, no internal utilities to reuse. Ecosystem reuse assessed from doc text only.

Verdict: Pass on root problem and simplicity direction. Fail on altitude control plus one undefined core metric. Fix before build.

### 1. Major — Undefined "many connections"

*   Affected scope: Goals line 25, Limits lines 70-71, Open Questions Q1 line 44 vs Engine line 64.
*   Why: The main claim "many parallel peer connections" has no number. Per-torrent cap, total cap, queue cap, and both tests in `engine_caps.rs` cannot be sized or verified without it. Define one pair now, for example 50 per torrent and 200 total, or drop the "many" claim. Unbounded parallelism risks CPU and home router load, and undefined caps cannot be tested.

### 2. Major — Implementation detail in design doc

*   Affected scope: Detailed Implementation Plan lines 86-178 (all 17 Target Files) plus Verification Plan lines 179-185.
*   Why: The doc states it covers why and what, then drops to file-level detail: `Cargo.toml` features for test caps, `tauri.conf.json` window size and bundle targets, `build.rs` link error message, `styles.css` system font, `package.json` scripts, HTML with no logic, byte formatting. None of this decides architecture. Keep Architecture lines 48-71 in the design. Move the file-by-file plan plus verification to a build plan. The design should stop at Intake, RSS, Engine, and View interfaces, data flow, disk state, and caps.

### 3. Major — Heavy core link vs unanswered platform question

*   Affected scope: Technical Plan line 64, Detailed Plan line 88, `build.rs` lines 104-107, Alternatives lines 72-84, Open Question Q2 line 45.
*   Why: `libtorrent core` via C++ link in Tauri and Rust is the heaviest reuse option: custom `build.rs` native lookup, Windows-first manual install step, README install burden. This conflicts with open Q2 (Windows vs cross-platform) — a native C++ link is a cross-platform dead end if Mac and Linux come later. Rejection of Transmission ("hard to tune peer caps") is asserted without proof that caps and queue cannot be done on top. Either give one measured tuning limit or pick a fully managed Rust crate or Transmission binding with no C++ toolchain step. The current path trades v1 setup ease for tuning control that is still unproven.

### 4. Nit — Future items stay one line each

*   Affected scope: Non-Goals lines 29-34 vs Future Improvements lines 36-40.
*   Why: Scoped right as non-goals for v1. Keep as one-line exclusions only. Any design for built-in search, player, or anonymizer now is speculative — do not expand beyond the three bullets.

### 5. Nit — Command list belongs in build plan

*   Affected scope: Tauri commands line 90 plus View line 66 and line 90 (`list_jobs` once per second).
*   Why: The command list is implementation-level API in a design doc — move to the build plan with item 2. The polling rate itself is fine, no early optimization flagged.

What passes:

*   Root problem focus: manual add plus slow few-connection clients maps to intake plus RSS auto-match plus parallel engine. Direct match, no symptom patch.
*   Small data flow: 4 parts plus ASCII diagram, JSON files over DB, substring filter over regex engine, no cache, shard, or queue speculation. Good speculative-feature discipline.
*   Reuse direction: Tauri plus existing torrent core plus rss crate over pure TypeScript stack. Alternative B rejection for 100-plus peer CPU and DHT risk holds at high altitude.

## Reviewer 2 — Inventive Catalyst (TRIZ)

No false compromise detected
