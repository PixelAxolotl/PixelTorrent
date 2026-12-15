# RSS Smart Feeds Plan

Date: 2026-12-15
Status: Done

## Goal

Turn the Feeds tab into a three-pane workspace (providers left, parsed releases middle, item details right) and add smart RSS parsing with structured auto-download rules.

## Tasks

- [x] Add `release.rs` parser for resolution/quality bucket, source, video codec, audio codec/channels, version, release group, service, container, episodes, batch, year.
- [x] Add unit tests for Crunchyroll-style titles, scene-style titles, bracketed groups/versions, legacy forms, batch detection, and rule matching.
- [x] Extend `Feed` with smart-rule fields (`min_quality`, `source`, `video_codec`, `audio_codec`, `version`, `group`) with serde defaults and old-file migration coverage.
- [x] Integrate smart parsing into RSS matching so smart-only feeds work with an empty legacy name filter and download only matching new items.
- [x] Add `SmartRule` command API (`add_feed_with_rule`, `update_feed`) and cached feed-entry query (`feed_entries`).
- [x] Build Feeds tab UI: toolbar, providers list (Edit/Remove), release list with badges, details pane with rule-match banner and fixed Download button, add/edit modal with smart-rule chips and fixed footer.
- [x] Wire worker refresh, feed selection, entry selection, item filter, add/edit/remove rule callbacks in `main.rs`.
- [x] Update product design doc and verify with `cargo test`, `cargo fmt --check`, `cargo clippy --all-targets`.
- [x] Manual visual check with seeded app data: 3-pane layout, parsed badges, rule match banner, modal scrolling/footer, save rule round-trip.
