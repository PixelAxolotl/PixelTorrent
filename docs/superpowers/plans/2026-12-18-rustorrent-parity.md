# Rustorrent parity plan

Goal: the rustorrent features PixelTorrent lacked, except web UI, terminal UI and remote CLI. Branch `feat/rustorrent-parity`, built in a separate worktree.

1. Automation model (`automation.rs`), completion actions (`autorun.rs`), create-torrent (`create.rs`), engine hooks for completions, relocation and per-torrent limits.
2. Settings sections: Automation, Schedule, Transfers, Create torrent.
3. Fork: per-torrent rate limit accessor, session sequential toggle, private flag on create.
4. Fork: super-seeding (BEP 16) state machine and hooks.
5. Fork: message stream encryption with four policies.
6. Fork: web seeds (BEP 19) fetcher.
7. BitTorrent v2 / hybrid: assessed and left out (needs SHA-256 merkle hashing in the piece layer).

Verification: unit tests in the fork for super-seed, MSE and web-seed URL planning; app integration tests `automation_model`, `completion_actions`, `create_torrent`, `web_seed` (a torrent downloaded only from a local HTTP server). The GUI was not driven by hand.
