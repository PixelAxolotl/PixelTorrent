# Plan: file picker dialog

Choose which files to download, at add time and later per job.

## API facts (verified in librqbit 9.1 / librqbit-core 9.1 sources)

- `librqbit::torrent_from_bytes(&bytes)` -> `TorrentMetaV1`, `.info.data.validate()` ->
  `ValidatedTorrentMetaV1Info::iter_file_details()` (index, path, len).
- `AddTorrentOptions { only_files: Option<Vec<usize>>, .. }`; `Session::update_only_files(&handle, &HashSet<usize>)`.
- `ManagedTorrent::with_metadata(f)` gives `TorrentMetadata { info, .. }`; `ManagedTorrent::only_files()` returns current selection.

## Tasks

1. `peersession::ListedFile { index, path, len }` + `list_files_from_bytes` (tests/file_picker.rs).
2. `Backend::{file_list, current_only, set_only_files}`; `Engine::{file_list, selected_files, set_only_files}` with `pending_only` map applied at admit (tests/engine_caps.rs).
3. `commands::{StagedAdd, stage_torrent_bytes, commit_torrent_bytes, check_magnet_new, list_files, set_only_files}` (tests/commands_validate.rs). Session-specific `remember_source` stays in main glue.
4. Slint files dialog (checkbox rows, all/none, selected size, fetching state) + per-row Files button; worker fills magnet lists when metadata lands (no UI test harness; verified by launch).
5. Gates: `cargo test`, `cargo clippy --all-targets -- -D warnings`, `cargo fmt --check`.

## Out of scope

Per-file priority, rename, RSS auto-intake file choice (takes all files).

## Fix: dialog width blowout

Long magnet links rendered as one unbreakable line, sizing the dialog to the link
length. Both dialogs now cap at `min(600px, root.width - 64px)`; source text wraps,
file paths and job rows elide.
