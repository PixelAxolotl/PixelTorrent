# Stage 8 — Intermediate Zoom Out Review

*   Target: `docs/designs/pixeltorrent.md` (full file, 187 lines)
*   Prior context: `zoom_out_report.md`, `comprehension_report.md`, `critic_report.md`
*   GoldfishContext: prior reports
*   Date: 2026-12-14

Reuse check: listed working dir — only `docs/`, `design_draft.md`, three reports. No Rust or TS files. Greenfield confirmed. No internal reuse possible. Ecosystem choice (Tauri plus torrent core plus rss crate) stands.

Verdict: No high-altitude drift on root problem. Drift risk is in how Stages 6-7 get applied: taken literally, 4 of their asks push file-level and hardening detail back into design range lines 1..85 that Stage 5 told to move out. Apply split: interfaces in design, schemas and hardening in build plan.

Carryover still binding: Stage 5 Majors 1-3 hold. "Many connections" still unnumbered (Goals line 25, Limits lines 70-71, Engine line 64 vs Q1 line 44). File-by-file plan lines 86-178 still in design doc. libtorrent C++ link (`build.rs` lines 104-107, line 88) still collides with open Q2 line 45.

## 1. Major — Full schema asks belong in build plan

*   Scope: Comprehension disk schema, command flag types, crate name and version, Cargo features, Tauri allowlist names.
*   Why: Design needs interface-level only: which store holds what, job identity key, queue order rule. Exact JSON fields, resume naming, flag types, crate version, lookup path, feature names, and capability strings are premature detail. Adding them to lines 1..85 repeats Stage 5 weeds finding. Keep one line each in design, move full schemas to Detailed Plan lines 86 and later.

## 2. Major — Hardening suite is speculative for v1

*   Scope: Critic kill-switch and bind-interface, path traversal suite, RSS host guard, fetch caps, filter load guard.
*   Why: v1 scopes privacy out (Non-Goals lines 29-34: user handles VPN outside app). Noting IP exposure in Risks as known limit is correct and free. Building kill-switch, allowlist, fetch policy, and regex guards now is speculative hardening with no threat model. Small v1: substring filter only, single save-path check, note external VPN. More is a second feature as mitigation.

## 3. Major — Payload bound and reload work is early

*   Scope: Critic bound `list_jobs` payload, 100-plus jobs, hot-reload vs restart.
*   Why: View polls once per second with download and RSS lists. No proof of 100-job lists or poll cost issue. Bounding and paging plus reload machinery now is speculation before a measured slowdown. Design needs one line: settings need restart or apply live. Leave paging out until a slow poll is measured.

## 4. Major — Backoff policy is early detail

*   Scope: Critic default poll time plus backoff, concurrent polls.
*   Why: One default poll interval per feed is architecture and needed to close the open question. Backoff schedule and concurrent-poll limits are tuning without failure data. Ship the one number, add backoff after real RSS failures.

## 5. Nit — Queue and dedupe asks are real interfaces, keep to one line each

*   Scope: Comprehension dedupe key, queue order, job vs download.
*   Why: Without job identity (info-hash) and dedupe key plus queue order, Engine and RSS match cannot connect. Risk is only bloat. Three one-liners do it: job identity is info-hash, dedupe key is set, queue is FIFO with paused out and RSS in same queue. No new complexity if held to that.

## 6. Nit — Risks section shape, keep mitigations to stated limits

*   Scope: Critic missing Risks section, bottleneck model.
*   Why: Adding Risks and Mitigations rows (disk-full, resume corruption, tracker and DHT outage, RSS fetch failure, malformed torrent, IP exposure to user VPN) adds no code and closes the standard gap. Drift only if each row grows a mechanism. Keep each fix to noted, rejected, or deferred for v1. Bottleneck one-liner (seeds plus bandwidth bound, not peer count) is calibration, keep it.

No drift in: structural fixes (unclosed fence lines 52-60, Future Improvements mis-parented line 36, Open Questions placement line 42, header aliases), style calibrations ("move data fast" line 11, single-cause claim line 17, "guard CPU and routers" line 70, "one job shape" line 60, "(author choice)" line 64), Q2 and Q3 closure to Windows-only v1 plus one app-data path plus one poll default. All cut ambiguity with no new code paths. Apply as-is.
