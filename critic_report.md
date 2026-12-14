# Stage 7 — Critic Review, Round 2 (re-audit, FeatureRange 1..88)

*   Target: `docs/designs/pixeltorrent.md` lines 1..88
*   GoldfishContext: none
*   Date: 2026-12-14 (re-audit after Stage 7 fixes)

## Closed since Round 1

*   Alternatives Rule: two rejected options with concrete reasons, no maintainer attribution. Pass.
*   Risks & Mitigations: H2 present with 6 bullets (disk-full, resume corruption, tracker/DHT outage, RSS fail, bad input, IP exposure). Pass.
*   Future Improvements: H2 sibling, no mis-parenting. Pass.
*   Fence: diagram block closed. No violation.
*   Open Questions: removed, all answered inline. No dangling refs.
*   Style Round 1 majors: speed claim, single-cause, uncalibrated limits fixed.

## Design (still open)

### design-r2-1 Major — Cap numbers unbacked

*   Scope: Engine peer caps, Limits line 62.
*   Gap: 50 per-torrent and 200 total with no CPU or memory budget, socket count, or NAT-table note. 200 parallel links can still strain home routers.
*   Fix: one line — memory per-connection estimate and how caps were chosen, or mark as starting defaults pending load test.

### design-r2-2 Major — Retry and dedup detail

*   Scope: RSS and tracker lines 54, 84-85.
*   Gap: Risks admit no backoff (RSS) and assert no retry storm (tracker/DHT) with no mechanism — one-sided. "Skips items already added" names no dedup key and no seen-set bound.
*   Fix: tracker/DHT retry ceiling, explicit accept of 300s poll as the RSS backoff, dedup key plus retention.

### design-r2-3 Nit — State durability line

*   Scope: state lines 60, 82-83.
*   Gap: tmp plus rename covers content, but settings/rss/resume atomicity and locking open. Backup location, rotation, and recovery step open.
*   Fix: one line — atomic write for all three, single writer, backup path.

## Structural

PASS. Zero open Blockers, Majors, or Nits in lines 1..88.

## Style (still open)

### style-r2-1 Major — Trackers carry no pieces

*   Scope: line 17.
*   Gap: "pull pieces over many peer and tracker connections" is wrong; trackers do discovery only. Contradicts correct line 56.
*   Fix: discovery via trackers/DHT, piece fetch over peer links only.

### style-r2-2 Major — "often slow" uncalibrated

*   Scope: line 15.
*   Gap: No scope or condition.
*   Fix: name the bottleneck or drop "often slow", keep manual-steps half.

### style-r2-3 Major — Certain failure unproven

*   Scope: line 78.
*   Gap: "Fails ... under load" stated certain with no test.
*   Fix: "risks failing" to match unproven ~100 threshold.

### Nits

*   Line 11: "parallel" and "at once" repeat. Drop "at once".
*   Line 17: "by: accept" breaks grammar. Use "by accepting".
*   Line 76: "simple install, fast to change" unmeasured. Keep "One language", drop adjectives or name the property.
*   Line 77: "Slower", "less proven" lack baseline. Scope them or leave as qualitative trade-off.
*   Line 32: "phone app" informal. Use "mobile app".
