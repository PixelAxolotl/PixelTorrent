//! PT-07 reusable quality profiles ("Quality presets").

mod common;

use common::fresh_dir;
use pixeltorrent::following::{edit_series, SeriesEdit};
use pixeltorrent::quality_presets as qp;
use pixeltorrent::series::{evaluate_candidate, JobAction, QualityProfile, Series};
use pixeltorrent::store::{series_id_for, Store};

fn profile() -> QualityProfile {
    QualityProfile {
        min_quality: "HD".into(),
        max_resolution: "1080p".into(),
        preferred_codec: "HEVC".into(),
        audio_codec: "AAC".into(),
        batch: pixeltorrent::series::BatchPolicy::Prefer,
        ..Default::default()
    }
}

fn series_with(store: &Store, title: &str) -> Series {
    let mut s = Series::new(&series_id_for(title), title);
    s.folder = format!("C:/shows/{title}");
    store.upsert_series(&s).unwrap();
    s
}

fn edit_matching(s: &Series) -> SeriesEdit {
    let p = &s.profile;
    let (video, strict) = if p.video_codec.trim().is_empty() {
        (p.preferred_codec.clone(), false)
    } else {
        (p.video_codec.clone(), true)
    };
    SeriesEdit {
        max_resolution: p.max_resolution.clone(),
        min_quality: p.min_quality.clone(),
        source: p.source.clone(),
        video_codec: video,
        codec_strict: strict,
        preferred_codec: if strict {
            p.preferred_codec.clone()
        } else {
            p.video_codec.clone()
        },
        audio_codec: p.audio_codec.clone(),
        audio_channels: p.preferred_channels.clone(),
        version: p.version.clone(),
        group: p.required_group.clone(),
        folder: s.folder.clone(),
        feed_urls: s.feed_urls.clone(),
    }
}

fn load_one(store: &Store, id: &str) -> Series {
    store
        .load_series()
        .unwrap()
        .into_iter()
        .find(|s| s.id == id)
        .unwrap()
}

#[test]
fn edited_preset_form_stays_dirty_until_saved() {
    let store = Store::open(fresh_dir("qp-form-dirty")).unwrap();
    let created = qp::create_preset(&store, "Base", &profile()).unwrap();
    assert!(!qp::form_changed("Base", &profile(), Some(&created), 0));
    let mut edited = profile();
    edited.audio_codec = "FLAC".into();
    assert!(qp::form_changed("Base", &edited, Some(&created), 0));
    let saved = qp::update_preset(&store, &created.id, "Base", &edited).unwrap();
    assert!(!qp::form_changed("Base", &saved.profile, Some(&saved), 0));
}

#[test]
fn preset_form_flags_unsaved_name_profile_and_staged_tick_changes() {
    let preset = qp::QualityPreset {
        id: "p".into(),
        name: "Base".into(),
        profile: profile(),
    };
    assert!(!qp::form_changed("Base", &profile(), Some(&preset), 0));
    assert!(qp::form_changed(" Renamed ", &profile(), Some(&preset), 0));
    let mut edited = profile();
    edited.audio_codec = "FLAC".into();
    assert!(qp::form_changed("Base", &edited, Some(&preset), 0));
    assert!(qp::form_changed("Base", &profile(), Some(&preset), 1));
    assert!(!qp::form_changed("", &QualityProfile::default(), None, 0));
    assert!(qp::form_changed("New", &QualityProfile::default(), None, 0));
    assert!(qp::form_changed("", &edited, None, 0));
}

#[test]
fn round_trip_and_assign_to_several() {
    let dir = fresh_dir("qp-roundtrip");
    let store = Store::open(&dir).unwrap();
    let a = series_with(&store, "Show A");
    let b = series_with(&store, "Show B");
    let c = series_with(&store, "Show C");

    let preset = qp::create_preset(&store, "Anime 1080p", &profile()).unwrap();
    assert!(!preset.id.is_empty());
    // Creating alone links nothing and changes no show.
    for s in store.load_series().unwrap() {
        assert_eq!(s.preset_id, None);
    }

    let affected = qp::assign_preset(&store, &preset.id, &[a.id.clone(), b.id.clone()]).unwrap();
    assert_eq!(affected, vec!["Show A".to_owned(), "Show B".to_owned()]);

    // Reopen: preset and links survive, C is untouched.
    let store = Store::open(&dir).unwrap();
    let presets = store.load_quality_presets().unwrap();
    assert_eq!(presets.len(), 1);
    assert_eq!(presets[0].id, preset.id);
    assert_eq!(presets[0].name, "Anime 1080p");
    assert_eq!(presets[0].profile, profile());
    assert_eq!(load_one(&store, &a.id).profile, profile());
    assert_eq!(load_one(&store, &a.id).preset_id, Some(preset.id.clone()));
    assert_eq!(load_one(&store, &b.id).preset_id, Some(preset.id.clone()));
    assert_eq!(load_one(&store, &c.id).preset_id, None);
    assert_eq!(load_one(&store, &c.id).profile, QualityProfile::default());
    assert_eq!(
        qp::linked_titles(&store.load_series().unwrap(), &preset.id),
        vec!["Show A".to_owned(), "Show B".to_owned()]
    );
}

#[test]
fn name_validation() {
    let store = Store::open(fresh_dir("qp-names")).unwrap();
    assert!(matches!(
        qp::create_preset(&store, "  ", &profile()),
        Err(qp::PresetError::EmptyName)
    ));
    let p = qp::create_preset(&store, "HEVC Preferred", &profile()).unwrap();
    assert!(matches!(
        qp::create_preset(&store, "hevc preferred", &profile()),
        Err(qp::PresetError::DuplicateName(_))
    ));
    // Rename keeps the id and links; renaming onto another name fails.
    let other = qp::create_preset(&store, "Other", &profile()).unwrap();
    assert!(matches!(
        qp::rename_preset(&store, &other.id, "hevc PREFERRED"),
        Err(qp::PresetError::DuplicateName(_))
    ));
    let renamed = qp::rename_preset(&store, &p.id, "  HEVC preferred ").unwrap();
    assert_eq!(renamed.id, p.id);
    assert_eq!(renamed.name, "HEVC preferred");
}

#[test]
fn edit_preview_names_exactly_linked_and_changes_nothing() {
    let store = Store::open(fresh_dir("qp-preview")).unwrap();
    let a = series_with(&store, "Alpha Show");
    let b = series_with(&store, "Beta Show");
    let preset = qp::create_preset(&store, "P", &profile()).unwrap();
    qp::assign_preset(&store, &preset.id, std::slice::from_ref(&a.id)).unwrap();

    let mut changed = profile();
    changed.max_resolution = "720p".into();
    let preview = qp::preview_edit(&store, &preset.id, &changed).unwrap();
    assert_eq!(preview, vec!["Alpha Show".to_owned()]);
    assert_eq!(qp::preview_delete(&store, &preset.id).unwrap(), preview);

    // Nothing was saved by the preview.
    assert_eq!(store.load_quality_presets().unwrap()[0].profile, profile());
    assert_eq!(load_one(&store, &a.id).profile, profile());
    assert_eq!(load_one(&store, &b.id).profile, QualityProfile::default());
}

#[test]
fn confirmed_edit_updates_only_linked_shows() {
    let store = Store::open(fresh_dir("qp-edit")).unwrap();
    let a = series_with(&store, "Alpha Show");
    let b = series_with(&store, "Beta Show");
    let preset = qp::create_preset(&store, "P", &profile()).unwrap();
    qp::assign_preset(&store, &preset.id, std::slice::from_ref(&a.id)).unwrap();

    let mut changed = profile();
    changed.max_resolution = "720p".into();
    changed.preferred_codec = "AV1".into();
    let updated = qp::update_preset(&store, &preset.id, "P", &changed).unwrap();
    assert_eq!(updated.profile, changed);
    assert_eq!(load_one(&store, &a.id).profile, changed);
    assert_eq!(load_one(&store, &a.id).preset_id, Some(preset.id.clone()));
    assert_eq!(load_one(&store, &b.id).profile, QualityProfile::default());
    assert_eq!(load_one(&store, &b.id).preset_id, None);
}

#[test]
fn direct_quality_edit_unlinks_but_folder_edit_does_not() {
    let store = Store::open(fresh_dir("qp-unlink")).unwrap();
    let a = series_with(&store, "Alpha Show");
    let preset = qp::create_preset(&store, "P", &profile()).unwrap();
    qp::assign_preset(&store, &preset.id, std::slice::from_ref(&a.id)).unwrap();

    // Folder-only edit: link and values stay.
    let mut edit = edit_matching(&load_one(&store, &a.id));
    edit.folder = "D:/elsewhere".into();
    edit_series(&store, &a.id, &edit).unwrap();
    let s = load_one(&store, &a.id);
    assert_eq!(s.folder, "D:/elsewhere");
    assert_eq!(s.profile, profile());
    assert_eq!(s.preset_id, Some(preset.id.clone()));

    // Quality edit: values kept, link dropped.
    let mut edit = edit_matching(&s);
    edit.max_resolution = "720p".into();
    edit_series(&store, &a.id, &edit).unwrap();
    let s = load_one(&store, &a.id);
    assert_eq!(s.profile.max_resolution, "720p");
    assert_eq!(s.preset_id, None);
}

#[test]
fn command_quality_edit_unlinks_but_folder_edit_does_not() {
    use pixeltorrent::commands::{update_series, SeriesInput};
    let store = Store::open(fresh_dir("qp-cmd-unlink")).unwrap();
    let a = series_with(&store, "Alpha Show");
    let preset = qp::create_preset(&store, "P", &profile()).unwrap();
    qp::assign_preset(&store, &preset.id, std::slice::from_ref(&a.id)).unwrap();

    let input = |folder: &str, min_quality: &str| SeriesInput {
        title: "Alpha Show".into(),
        aliases: String::new(),
        feed_urls: String::new(),
        folder: folder.into(),
        monitored: true,
        min_quality: min_quality.into(),
        source: String::new(),
        video_codec: String::new(),
        audio_codec: "AAC".into(),
        version: String::new(),
        required_group: String::new(),
        preferred_groups: String::new(),
        avoided_groups: String::new(),
        wait_hours: "0".into(),
        batch: "prefer".into(),
    };

    // Folder-only edit through the command path: link and values stay.
    update_series(&store, &a.id, &input("D:/elsewhere", "HD")).unwrap();
    let s = load_one(&store, &a.id);
    assert_eq!(s.folder, "D:/elsewhere");
    assert_eq!(s.profile, profile());
    assert_eq!(s.preset_id, Some(preset.id.clone()));

    // Quality edit through the command path: values kept, link dropped.
    update_series(&store, &a.id, &input("D:/elsewhere", "UHD")).unwrap();
    let s = load_one(&store, &a.id);
    assert_eq!(s.profile.min_quality, "UHD");
    assert_eq!(s.preset_id, None);
}

#[test]
fn delete_keeps_values_and_unlinks() {
    let store = Store::open(fresh_dir("qp-delete")).unwrap();
    let a = series_with(&store, "Alpha Show");
    let preset = qp::create_preset(&store, "P", &profile()).unwrap();
    qp::assign_preset(&store, &preset.id, std::slice::from_ref(&a.id)).unwrap();

    let affected = qp::delete_preset(&store, &preset.id).unwrap();
    assert_eq!(affected, vec!["Alpha Show".to_owned()]);
    assert!(store.load_quality_presets().unwrap().is_empty());
    let s = load_one(&store, &a.id);
    assert_eq!(s.profile, profile());
    assert_eq!(s.preset_id, None);
}

#[test]
fn missing_preset_is_unlinked_and_divergent_link_is_repaired_on_load() {
    let dir = fresh_dir("qp-missing");
    let store = Store::open(&dir).unwrap();
    let a = series_with(&store, "Alpha Show");

    // Hand-edited file: link to a preset that does not exist.
    let mut s = load_one(&store, &a.id);
    s.profile = profile();
    s.preset_id = Some("no-such-preset".into());
    store.save_series(&[s]).unwrap();
    let s = load_one(&store, &a.id);
    assert_eq!(s.preset_id, None);
    assert_eq!(s.profile, profile());

    // Partial save: preset file has the new values, series still has the old.
    let preset = qp::create_preset(&store, "P", &profile()).unwrap();
    qp::assign_preset(&store, &preset.id, std::slice::from_ref(&a.id)).unwrap();
    let mut presets = store.load_quality_presets().unwrap();
    presets[0].profile.max_resolution = "720p".into();
    store.save_quality_presets(&presets).unwrap();
    let s = load_one(&store, &a.id);
    assert_eq!(s.preset_id, Some(preset.id.clone()));
    assert_eq!(s.profile.max_resolution, "720p");
}

#[test]
fn matching_matches_hand_set_values() {
    let store = Store::open(fresh_dir("qp-match")).unwrap();
    let a = series_with(&store, "My Show");
    let preset = qp::create_preset(&store, "P", &profile()).unwrap();
    qp::assign_preset(&store, &preset.id, std::slice::from_ref(&a.id)).unwrap();
    let assigned = load_one(&store, &a.id);
    let mut manual = Series::new(&a.id, "My Show");
    manual.profile = profile();

    for title in [
        "[Group] My Show - 01 [1080p][HEVC][AAC]",
        "[Group] My Show - 02 [2160p][HEVC][AAC]",
        "[Group] My Show - 03 [720p][H.264][AAC]",
        "[Group] My Show - 04 [1080p][HEVC][EAC3]",
        "My Show - 05 [480p]",
        "[Group] My Show - 06 [1080p][HEVC][AAC] batch",
    ] {
        let x = evaluate_candidate(&assigned, title, 1000);
        let y = evaluate_candidate(&manual, title, 1000);
        assert_eq!(
            (x.action, &x.reason, &x.keys, &x.episodes),
            (y.action, &y.reason, &y.keys, &y.episodes),
            "title: {title}"
        );
    }
    assert_eq!(
        evaluate_candidate(&assigned, "[Group] My Show - 01 [1080p][HEVC][AAC]", 1000).action,
        JobAction::Add
    );
}

#[test]
fn assignment_during_a_poll_is_not_lost() {
    let store = Store::open(fresh_dir("qp-poll")).unwrap();
    let a = series_with(&store, "My Show");
    let preset = qp::create_preset(&store, "P", &profile()).unwrap();

    // Poll snapshot taken before the user assigns the preset.
    let snapshot = load_one(&store, &a.id);
    qp::assign_preset(&store, &preset.id, std::slice::from_ref(&a.id)).unwrap();

    // The poll then records an episode on its stale working copy.
    let mut working = snapshot.clone();
    let decision = evaluate_candidate(&working, "[Group] My Show - 01 [1080p][HEVC][AAC]", 1000);
    assert_eq!(decision.action, JobAction::Add);
    pixeltorrent::series::record_episode(&mut working, &decision, "job1", "t", "l", 1000);

    // Saving the dirty working copy merges the stored profile/link back in.
    let stored = load_one(&store, &a.id);
    pixeltorrent::series_poll::merge_user_profile(&snapshot, &stored, &mut working);
    store.upsert_series(&working).unwrap();

    let s = load_one(&store, &a.id);
    assert_eq!(s.preset_id, Some(preset.id));
    assert_eq!(s.profile, profile());
    assert_eq!(s.episodes.len(), 1);
}

#[test]
fn backup_round_trip_and_older_backup() {
    use pixeltorrent::backup;
    let dir = fresh_dir("qp-backup");
    let store = Store::open(&dir).unwrap();
    let a = series_with(&store, "Alpha Show");
    let preset = qp::create_preset(&store, "P", &profile()).unwrap();
    qp::assign_preset(&store, &preset.id, std::slice::from_ref(&a.id)).unwrap();
    let json = backup::to_json(&backup::create(&store, 7).unwrap()).unwrap();

    let dst = Store::open(fresh_dir("qp-backup-dst")).unwrap();
    let parsed = backup::parse(&json).unwrap();
    backup::restore(&dst, &parsed).unwrap();
    assert_eq!(dst.load_quality_presets().unwrap()[0].name, "P");
    let s = dst.load_series().unwrap()[0].clone();
    assert_eq!(s.profile, profile());
    assert_eq!(s.preset_id, Some(preset.id.clone()));

    // Older backup: no quality_presets key, series without the link field.
    let mut value: serde_json::Value = serde_json::from_str(&json).unwrap();
    value.as_object_mut().unwrap().remove("quality_presets");
    for s in value["series"].as_array_mut().unwrap() {
        s.as_object_mut().unwrap().remove("preset_id");
    }
    let older = value.to_string();
    let dst2 = Store::open(fresh_dir("qp-backup-old")).unwrap();
    qp::create_preset(&dst2, "Keep me", &profile()).unwrap();
    let parsed = backup::parse(&older).unwrap();
    assert_eq!(parsed.quality_presets, None);
    backup::restore(&dst2, &parsed).unwrap();
    // The older backup's exact show settings load; current presets are kept.
    assert_eq!(dst2.load_series().unwrap()[0].profile, profile());
    assert_eq!(dst2.load_series().unwrap()[0].preset_id, None);
    assert_eq!(dst2.load_quality_presets().unwrap()[0].name, "Keep me");
}

// --- Fix round 1 ---

fn damaged_copies(dir: &std::path::Path, stem: &str) -> Vec<(std::path::PathBuf, Vec<u8>)> {
    let mut out = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if name.starts_with(&format!("{stem}.unreadable")) && name.ends_with(".json") {
            out.push((path.clone(), std::fs::read(&path).unwrap()));
        }
    }
    out.sort();
    out
}

#[test]
fn damaged_preset_copies_never_overwrite_each_other() {
    // Item 1: three incidents keep three distinct copies; a fourth with
    // bytes identical to the first reuses that copy instead of writing one.
    use pixeltorrent::backup;
    let dir = fresh_dir("qp-fix3-copies");
    let store = Store::open(&dir).unwrap();
    let (_sdir, sstore) = Store::open(fresh_dir("qp-fix3-copies-src"))
        .map(|s| ((), s))
        .unwrap();
    let mut bk = backup::create(&sstore, 1000).unwrap();
    bk.quality_presets = Some(vec![qp::QualityPreset {
        id: "p1".into(),
        name: "Backup".into(),
        profile: profile(),
    }]);
    bk.series = vec![linked_show("Alpha Show", "p1", &profile())];

    for garbage in [&b"damage-one"[..], b"damage-two", b"damage-three"] {
        std::fs::write(dir.join("quality_presets.json"), garbage).unwrap();
        std::fs::write(dir.join("quality_presets.json.bak"), b"garbage-bak").unwrap();
        backup::restore(&store, &bk).unwrap();
    }
    let copies = damaged_copies(&dir, "quality_presets");
    assert_eq!(copies.len(), 3, "{copies:?}");
    let contents: Vec<&[u8]> = copies.iter().map(|(_, b)| b.as_slice()).collect();
    assert!(contents.contains(&b"damage-one".as_slice()));
    assert!(contents.contains(&b"damage-two".as_slice()));
    assert!(contents.contains(&b"damage-three".as_slice()));

    // Identical bytes again: reuse, no fourth copy.
    std::fs::write(dir.join("quality_presets.json"), b"damage-one").unwrap();
    std::fs::write(dir.join("quality_presets.json.bak"), b"garbage-bak").unwrap();
    backup::restore(&store, &bk).unwrap();
    assert_eq!(damaged_copies(&dir, "quality_presets").len(), 3);
}

fn preset_bytes(dir: &std::path::Path) -> (Option<Vec<u8>>, Option<Vec<u8>>) {
    (
        std::fs::read(dir.join("quality_presets.json")).ok(),
        std::fs::read(dir.join("quality_presets.json.bak")).ok(),
    )
}

fn hist_bytes(dir: &std::path::Path) -> (Option<Vec<u8>>, Option<Vec<u8>>) {
    (
        std::fs::read(dir.join("episode_history.json")).ok(),
        std::fs::read(dir.join("episode_history.json.bak")).ok(),
    )
}

#[test]
fn corrupt_presets_main_recovers_links_kept_and_bak_never_rotated() {
    // C1: corrupt main + good .bak: shows keep profile + link verbatim (no
    // reconcile against the recovered copy), the recovered list loads, and
    // a later save never rotates the corrupt main over the good .bak.
    use pixeltorrent::commands;
    let dir = fresh_dir("qp-c1-recover");
    let store = Store::open(&dir).unwrap();
    let mut a = series_with(&store, "Alpha Show");
    let bak_preset = qp::QualityPreset {
        id: "p1".into(),
        name: "Recovered".into(),
        profile: profile(),
    };
    let bak_bytes = serde_json::to_vec_pretty(std::slice::from_ref(&bak_preset)).unwrap();
    std::fs::write(dir.join("quality_presets.json.bak"), &bak_bytes).unwrap();
    let mut divergent = profile();
    divergent.min_quality = "SD".into();
    a.profile = divergent.clone();
    a.preset_id = Some("p1".into());
    store.upsert_series(&a).unwrap();
    std::fs::write(dir.join("quality_presets.json"), b"garbage-main").unwrap();

    let listed = commands::list_quality_presets(&store).unwrap();
    assert_eq!(listed, vec![bak_preset.clone()]);
    let s = load_one(&store, &a.id);
    assert_eq!(s.profile, divergent, "no reconcile against recovered copy");
    assert_eq!(s.preset_id, Some("p1".to_owned()));
    // An unrelated save round-trip must not make link loss permanent.
    store.save_series(&store.load_series().unwrap()).unwrap();
    let raw = std::fs::read_to_string(dir.join("series.json")).unwrap();
    assert!(raw.contains("\"preset_id\": \"p1\""), "{raw}");
    // Saving presets again rotates only parseable mains: .bak stays good.
    store.save_quality_presets(&listed).unwrap();
    assert_eq!(preset_bytes(&dir).1, Some(bak_bytes));
}

#[test]
fn unreadable_presets_refuse_edits_and_change_nothing() {
    // C1: both copies corrupt: links/profiles kept on load, edits refused,
    // neither file rotated or overwritten.
    let dir = fresh_dir("qp-c1-unreadable");
    let store = Store::open(&dir).unwrap();
    let mut a = series_with(&store, "Alpha Show");
    a.profile = profile();
    a.preset_id = Some("p1".into());
    store.upsert_series(&a).unwrap();
    std::fs::write(dir.join("quality_presets.json"), b"garbage-main").unwrap();
    std::fs::write(dir.join("quality_presets.json.bak"), b"garbage-bak").unwrap();

    let s = load_one(&store, &a.id);
    assert_eq!(s.profile, profile());
    assert_eq!(s.preset_id, Some("p1".to_owned()));
    assert!(qp::create_preset(&store, "New", &profile()).is_err());
    assert!(pixeltorrent::commands::list_quality_presets(&store).is_err());
    assert_eq!(
        preset_bytes(&dir),
        (
            Some(b"garbage-main".to_vec()),
            Some(b"garbage-bak".to_vec())
        )
    );
}

#[test]
fn unicode_names_collide() {
    // M2.
    let store = Store::open(fresh_dir("qp-m2")).unwrap();
    qp::create_preset(&store, "Épisode", &profile()).unwrap();
    let err = qp::create_preset(&store, "épisode", &profile()).unwrap_err();
    assert!(matches!(err, qp::PresetError::DuplicateName(_)), "{err:?}");
}

#[test]
fn restore_refuses_duplicate_preset_ids_and_names() {
    // I7: validation before anything is written.
    use pixeltorrent::backup;
    let dir = fresh_dir("qp-i7");
    let store = Store::open(&dir).unwrap();
    let keep = series_with(&store, "Keep Show");
    let before = (
        std::fs::read(dir.join("series.json")).unwrap(),
        preset_bytes(&dir),
        hist_bytes(&dir),
    );
    let (_sdir, sstore) = Store::open(fresh_dir("qp-i7-src"))
        .map(|s| ((), s))
        .unwrap();
    let mut bk = backup::create(&sstore, 1000).unwrap();
    let mk = |id: &str, name: &str| qp::QualityPreset {
        id: id.into(),
        name: name.into(),
        profile: profile(),
    };
    bk.quality_presets = Some(vec![mk("a", "Same"), mk("b", "same")]);
    assert!(
        backup::restore(&store, &bk).is_err(),
        "duplicate names refused"
    );
    bk.quality_presets = Some(vec![mk("a", "One"), mk("a", "Two")]);
    assert!(
        backup::restore(&store, &bk).is_err(),
        "duplicate ids refused"
    );
    assert_eq!(std::fs::read(dir.join("series.json")).unwrap(), before.0);
    assert_eq!(preset_bytes(&dir), before.1);
    assert_eq!(hist_bytes(&dir), before.2);
    assert_eq!(load_one(&store, &keep.id).title, "Keep Show");
}

#[test]
fn recovered_presets_block_edits_until_repaired() {
    // B: while presets come from the spare copy, every edit path refuses;
    // repair unlinks only shows whose preset is missing or divergent.
    let dir = fresh_dir("qp-b-recovered");
    let store = Store::open(&dir).unwrap();
    let exact = series_with(&store, "Exact Show");
    let divergent = series_with(&store, "Divergent Show");
    let gone = series_with(&store, "Gone Show");
    let p1 = qp::QualityPreset {
        id: "p1".into(),
        name: "Recovered".into(),
        profile: profile(),
    };
    let bak_bytes = serde_json::to_vec_pretty(std::slice::from_ref(&p1)).unwrap();
    std::fs::write(dir.join("quality_presets.json.bak"), &bak_bytes).unwrap();
    let mut divergent_profile = profile();
    divergent_profile.min_quality = "SD".into();
    let mut writes = vec![
        (exact.id.clone(), profile(), "p1"),
        (divergent.id.clone(), divergent_profile.clone(), "p1"),
        (gone.id.clone(), profile(), "pGone"),
    ];
    let mut list = store.load_series().unwrap();
    for (id, p, pid) in writes.drain(..) {
        let s = list.iter_mut().find(|s| s.id == id).unwrap();
        s.profile = p;
        s.preset_id = Some(pid.into());
    }
    store.save_series(&list).unwrap();
    std::fs::write(dir.join("quality_presets.json"), b"garbage-main").unwrap();

    for attempt in [
        qp::create_preset(&store, "New", &profile()).unwrap_err(),
        qp::update_preset(&store, "p1", "Recovered", &profile()).unwrap_err(),
        qp::rename_preset(&store, "p1", "Renamed").unwrap_err(),
        qp::delete_preset(&store, "p1").unwrap_err(),
        qp::assign_preset(&store, "p1", std::slice::from_ref(&exact.id)).unwrap_err(),
    ] {
        assert!(
            matches!(attempt, qp::PresetError::Damaged { recovered: true }),
            "{attempt:?}"
        );
    }
    // Nothing was written by the blocked attempts.
    assert_eq!(
        std::fs::read(dir.join("quality_presets.json")).unwrap(),
        b"garbage-main"
    );

    let preview = qp::repair_preview(&store).unwrap();
    assert_eq!(preview, vec!["Divergent Show", "Gone Show"]);
    let outcome = qp::repair_presets(&store).unwrap();
    assert_eq!(outcome.unlinked_titles, preview);
    assert_eq!(outcome.presets, vec![p1.clone()]);
    assert!(
        damaged_copies(&dir, "quality_presets")
            .iter()
            .any(|(_, b)| b.as_slice() == b"garbage-main"),
        "damaged main kept as a copy"
    );
    let exact_after = load_one(&store, &exact.id);
    assert_eq!(exact_after.preset_id, Some("p1".to_owned()));
    assert_eq!(exact_after.profile, profile());
    let divergent_after = load_one(&store, &divergent.id);
    assert_eq!(divergent_after.preset_id, None);
    assert_eq!(divergent_after.profile, divergent_profile);
    let gone_after = load_one(&store, &gone.id);
    assert_eq!(gone_after.preset_id, None);
    assert_eq!(store.load_quality_presets().unwrap(), vec![p1.clone()]);

    // Next step after repair: editing works again and reaches the
    // still-linked show only.
    let mut changed = profile();
    changed.min_quality = "UHD".into();
    qp::update_preset(&store, "p1", "Recovered", &changed).unwrap();
    assert_eq!(load_one(&store, &exact.id).profile, changed);
    assert_eq!(load_one(&store, &divergent.id).profile, divergent_profile);
}

#[test]
fn unreadable_presets_repair_starts_empty() {
    let dir = fresh_dir("qp-b-unreadable");
    let store = Store::open(&dir).unwrap();
    let a = series_with(&store, "Alpha Show");
    queue_link(&store, &a, &profile(), "p1");
    std::fs::write(dir.join("quality_presets.json"), b"garbage-main").unwrap();
    std::fs::write(dir.join("quality_presets.json.bak"), b"garbage-bak").unwrap();

    let err = qp::create_preset(&store, "New", &profile()).unwrap_err();
    assert!(
        matches!(err, qp::PresetError::Damaged { recovered: false }),
        "{err:?}"
    );

    let outcome = qp::repair_presets(&store).unwrap();
    assert!(outcome.presets.is_empty());
    assert_eq!(outcome.unlinked_titles, vec!["Alpha Show"]);
    let s = load_one(&store, &a.id);
    assert_eq!(s.preset_id, None);
    assert_eq!(s.profile, profile(), "values kept");
    assert!(store.load_quality_presets().unwrap().is_empty());
    // Next step: creating works again.
    qp::create_preset(&store, "Fresh", &profile()).unwrap();
}

fn queue_link(store: &Store, a: &Series, p: &QualityProfile, pid: &str) {
    let mut list = store.load_series().unwrap();
    let s = list.iter_mut().find(|s| s.id == a.id).unwrap();
    s.profile = p.clone();
    s.preset_id = Some(pid.into());
    store.save_series(&list).unwrap();
}

#[test]
fn repair_series_write_failure_leaves_presets_and_links_intact() {
    // Safe order: shows are unlinked on disk first; when that write fails
    // the preset file is never touched and links stay as they were.
    let dir = fresh_dir("qp-b-repairfail");
    let store = Store::open(&dir).unwrap();
    let a = series_with(&store, "Alpha Show");
    queue_link(&store, &a, &profile(), "pGone");
    let p1 = qp::QualityPreset {
        id: "p1".into(),
        name: "Recovered".into(),
        profile: profile(),
    };
    std::fs::write(
        dir.join("quality_presets.json.bak"),
        serde_json::to_vec_pretty(std::slice::from_ref(&p1)).unwrap(),
    )
    .unwrap();
    std::fs::write(dir.join("quality_presets.json"), b"garbage-main").unwrap();
    std::fs::create_dir(dir.join("series.tmp")).unwrap();
    assert!(qp::repair_presets(&store).is_err());
    assert_eq!(
        std::fs::read(dir.join("quality_presets.json")).unwrap(),
        b"garbage-main",
        "preset file untouched when the show write failed"
    );
    let raw = std::fs::read_to_string(dir.join("series.json")).unwrap();
    assert!(raw.contains("\"preset_id\": \"pGone\""), "{raw}");
}

fn linked_show(title: &str, preset_id: &str, p: &QualityProfile) -> Series {
    let mut s = Series::new(&series_id_for(title), title);
    s.profile = p.clone();
    s.preset_id = Some(preset_id.into());
    s
}

#[test]
fn restore_preset_write_failure_changes_nothing() {
    // C2: presets are written before shows; a preset-write failure leaves
    // shows, presets and history exactly as they were.
    use pixeltorrent::backup;
    let dir = fresh_dir("qp-c2-presetfail");
    let store = Store::open(&dir).unwrap();
    let mut local_profile = profile();
    local_profile.min_quality = "SD".into();
    let local = qp::QualityPreset {
        id: "p1".into(),
        name: "Local".into(),
        profile: local_profile.clone(),
    };
    let main_bytes = serde_json::to_vec_pretty(std::slice::from_ref(&local)).unwrap();
    let older = qp::QualityPreset {
        id: "p0".into(),
        name: "Older".into(),
        profile: profile(),
    };
    let bak_bytes = serde_json::to_vec_pretty(std::slice::from_ref(&older)).unwrap();
    std::fs::write(dir.join("quality_presets.json"), &main_bytes).unwrap();
    std::fs::write(dir.join("quality_presets.json.bak"), &bak_bytes).unwrap();
    let show = linked_show("Alpha Show", "p1", &local_profile);
    store.upsert_series(&show).unwrap();
    let series_before = std::fs::read(dir.join("series.json")).unwrap();
    let hist_main = b"\"hist-main\"".to_vec();
    let hist_bak = b"\"hist-bak\"".to_vec();
    std::fs::write(dir.join("episode_history.json"), &hist_main).unwrap();
    std::fs::write(dir.join("episode_history.json.bak"), &hist_bak).unwrap();

    let (_sdir, sstore) = Store::open(fresh_dir("qp-c2-presetfail-src"))
        .map(|s| ((), s))
        .unwrap();
    let mut bk = backup::create(&sstore, 1000).unwrap();
    bk.quality_presets = Some(vec![qp::QualityPreset {
        id: "p1".into(),
        name: "Local".into(),
        profile: profile(),
    }]);
    bk.series = vec![linked_show("Alpha Show", "p1", &profile())];
    bk.episode_history = Some(pixeltorrent::history::EpisodeHistory::default());
    // The preset temp file cannot be created: the preset write fails.
    std::fs::create_dir(dir.join("quality_presets.tmp")).unwrap();
    assert!(backup::restore(&store, &bk).is_err());
    assert_eq!(preset_bytes(&dir), (Some(main_bytes), Some(bak_bytes)));
    assert_eq!(
        std::fs::read(dir.join("series.json")).unwrap(),
        series_before
    );
    assert_eq!(hist_bytes(&dir), (Some(hist_main), Some(hist_bak)));
}

#[test]
fn restore_show_write_failure_rolls_presets_and_history_back() {
    // C2: shows fail after presets were written: presets and history go
    // back byte for byte.
    use pixeltorrent::backup;
    let dir = fresh_dir("qp-c2-showfail");
    let store = Store::open(&dir).unwrap();
    let local = qp::QualityPreset {
        id: "p1".into(),
        name: "Local".into(),
        profile: profile(),
    };
    let main_bytes = serde_json::to_vec_pretty(std::slice::from_ref(&local)).unwrap();
    let older = qp::QualityPreset {
        id: "p0".into(),
        name: "Older".into(),
        profile: profile(),
    };
    let bak_bytes = serde_json::to_vec_pretty(std::slice::from_ref(&older)).unwrap();
    std::fs::write(dir.join("quality_presets.json"), &main_bytes).unwrap();
    std::fs::write(dir.join("quality_presets.json.bak"), &bak_bytes).unwrap();
    let hist_main = b"\"hist-main\"".to_vec();
    let hist_bak = b"\"hist-bak\"".to_vec();
    std::fs::write(dir.join("episode_history.json"), &hist_main).unwrap();
    std::fs::write(dir.join("episode_history.json.bak"), &hist_bak).unwrap();
    std::fs::create_dir(dir.join("series.json")).unwrap();

    let (_sdir, sstore) = Store::open(fresh_dir("qp-c2-showfail-src"))
        .map(|s| ((), s))
        .unwrap();
    let mut bk = backup::create(&sstore, 1000).unwrap();
    bk.quality_presets = Some(vec![qp::QualityPreset {
        id: "p1".into(),
        name: "Backup".into(),
        profile: QualityProfile {
            min_quality: "UHD".into(),
            ..profile()
        },
    }]);
    bk.series = vec![linked_show("Alpha Show", "p1", &profile())];
    bk.episode_history = Some(pixeltorrent::history::EpisodeHistory::default());
    assert!(backup::restore(&store, &bk).is_err());
    assert_eq!(preset_bytes(&dir), (Some(main_bytes), Some(bak_bytes)));
    assert_eq!(hist_bytes(&dir), (Some(hist_main), Some(hist_bak)));
}

#[test]
fn restore_replaces_unreadable_presets_and_keeps_copy() {
    // C2: like history, an unreadable preset file is copied aside first.
    use pixeltorrent::backup;
    let dir = fresh_dir("qp-c2-unreadable");
    let store = Store::open(&dir).unwrap();
    std::fs::write(dir.join("quality_presets.json"), b"garbage-main").unwrap();
    std::fs::write(dir.join("quality_presets.json.bak"), b"garbage-bak").unwrap();
    let (_sdir, sstore) = Store::open(fresh_dir("qp-c2-unreadable-src"))
        .map(|s| ((), s))
        .unwrap();
    let mut bk = backup::create(&sstore, 1000).unwrap();
    bk.quality_presets = Some(vec![qp::QualityPreset {
        id: "p1".into(),
        name: "Backup".into(),
        profile: profile(),
    }]);
    bk.series = vec![linked_show("Alpha Show", "p1", &profile())];
    let summary = backup::restore(&store, &bk).unwrap();
    assert!(summary.presets_replaced);
    assert_eq!(store.load_quality_presets().unwrap()[0].name, "Backup");
    assert!(damaged_copies(&dir, "quality_presets")
        .iter()
        .any(|(_, b)| b.as_slice() == b"garbage-main"));
    let s = store.load_series().unwrap()[0].clone();
    assert_eq!(s.preset_id, Some("p1".to_owned()));

    // Older backup (no presets) leaves an unreadable preset file unchanged.
    let dir2 = fresh_dir("qp-c2-unreadable-old");
    let store2 = Store::open(&dir2).unwrap();
    std::fs::write(dir2.join("quality_presets.json"), b"garbage-main").unwrap();
    std::fs::write(dir2.join("quality_presets.json.bak"), b"garbage-bak").unwrap();
    let mut old = bk.clone();
    old.quality_presets = None;
    let summary2 = backup::restore(&store2, &old).unwrap();
    assert!(!summary2.presets_replaced);
    assert!(summary2.presets_unreadable);
    assert_eq!(
        preset_bytes(&dir2),
        (
            Some(b"garbage-main".to_vec()),
            Some(b"garbage-bak".to_vec())
        )
    );
}

#[test]
fn restore_presets_notice_wording() {
    use pixeltorrent::backup;
    use pixeltorrent::store::{QualityPresetsEntry, StoreError};
    let (_d, sstore) = Store::open(fresh_dir("qp-notice-src"))
        .map(|s| ((), s))
        .unwrap();
    let mut bk = backup::create(&sstore, 1000).unwrap();
    let loaded = QualityPresetsEntry::Loaded(vec![]);
    let unreadable = QualityPresetsEntry::Unreadable(StoreError::Corrupt { path: "x".into() });
    bk.quality_presets = Some(vec![qp::QualityPreset {
        id: "p1".into(),
        name: "P".into(),
        profile: profile(),
    }]);
    let t = backup::restore_presets_notice(&bk, &loaded);
    assert!(t.contains("will replace"), "{t}");
    let t = backup::restore_presets_notice(&bk, &unreadable);
    assert!(t.contains("unreadable") && t.contains("copy"), "{t}");
    bk.quality_presets = None;
    let t = backup::restore_presets_notice(&bk, &loaded);
    assert!(t.contains("will be kept"), "{t}");
    let t = backup::restore_presets_notice(&bk, &unreadable);
    assert!(t.contains("left unchanged"), "{t}");
}

#[test]
fn staged_apply_is_one_transaction() {
    // I5: desired states apply in a single save; an unknown show id changes
    // nothing.
    let store = Store::open(fresh_dir("qp-i5")).unwrap();
    let a = series_with(&store, "Alpha Show");
    let b = series_with(&store, "Beta Show");
    let preset = qp::create_preset(&store, "P", &profile()).unwrap();
    qp::assign_preset(&store, &preset.id, std::slice::from_ref(&a.id)).unwrap();
    let mut keep = profile();
    keep.min_quality = "SD".into();
    let err = qp::apply_preset_shows(
        &store,
        &preset.id,
        &[(b.id.clone(), true), ("missing".into(), true)],
    )
    .unwrap_err();
    assert!(matches!(err, qp::PresetError::SeriesNotFound(_)), "{err:?}");
    assert_eq!(
        load_one(&store, &b.id).preset_id,
        None,
        "nothing applied on error"
    );
    let affected = qp::apply_preset_shows(
        &store,
        &preset.id,
        &[(a.id.clone(), false), (b.id.clone(), true)],
    )
    .unwrap();
    assert_eq!(affected, vec!["Alpha Show", "Beta Show"]);
    let a_after = load_one(&store, &a.id);
    assert_eq!(a_after.preset_id, None);
    assert_eq!(a_after.profile, profile(), "unlinked show keeps its values");
    let b_after = load_one(&store, &b.id);
    assert_eq!(b_after.preset_id, Some(preset.id.clone()));
    assert_eq!(b_after.profile, profile());
    let _ = keep;
}

#[test]
fn confirm_applies_previewed_values_then_next_edit() {
    // I1: confirm applies exactly the previewed values, even if the stored
    // preset moved on meanwhile; a second preview+confirm round works too.
    let store = Store::open(fresh_dir("qp-i1-applies")).unwrap();
    let a = series_with(&store, "Alpha Show");
    let preset = qp::create_preset(&store, "P", &profile()).unwrap();
    qp::assign_preset(&store, &preset.id, std::slice::from_ref(&a.id)).unwrap();
    let mut previewed = profile();
    previewed.min_quality = "UHD".into();
    let pending = qp::preview_preset_change(&store, &preset.id, "Previewed", &previewed).unwrap();
    assert_eq!(pending.affected_titles, vec!["Alpha Show"]);
    let mut other = profile();
    other.min_quality = "SD".into();
    qp::update_preset(&store, &preset.id, "Other", &other).unwrap();
    // Item 4: the preset moved on since preview, so the first confirm only
    // re-asks; confirming the fresh pending applies the previewed values.
    match qp::confirm_preset_change(&store, &pending).unwrap() {
        qp::ConfirmResult::Changed {
            pending: Some(new_pending),
            ..
        } => match qp::confirm_preset_change(&store, &new_pending).unwrap() {
            qp::ConfirmResult::Applied(titles) => assert_eq!(titles, vec!["Alpha Show"]),
            other => panic!("expected Applied, got {other:?}"),
        },
        other => panic!("expected Changed, got {other:?}"),
    }
    let stored = store.load_quality_presets().unwrap()[0].clone();
    assert_eq!(stored.name, "Previewed");
    assert_eq!(stored.profile, previewed);
    assert_eq!(load_one(&store, &a.id).profile, previewed);

    let mut second = previewed.clone();
    second.min_quality = "HD".into();
    let pending2 = qp::preview_preset_change(&store, &preset.id, "Previewed", &second).unwrap();
    assert!(matches!(
        qp::confirm_preset_change(&store, &pending2).unwrap(),
        qp::ConfirmResult::Applied(_)
    ));
    assert_eq!(load_one(&store, &a.id).profile, second);
}

#[test]
fn confirm_changed_affected_reasks_then_applies() {
    // I1: affected set changed since preview -> Changed with the new list,
    // nothing applied; confirming the new pending applies to all.
    let store = Store::open(fresh_dir("qp-i1-changed")).unwrap();
    let a = series_with(&store, "Alpha Show");
    let b = series_with(&store, "Beta Show");
    let preset = qp::create_preset(&store, "P", &profile()).unwrap();
    qp::assign_preset(&store, &preset.id, std::slice::from_ref(&a.id)).unwrap();
    let mut changed = profile();
    changed.min_quality = "UHD".into();
    let pending = qp::preview_preset_change(&store, &preset.id, "P", &changed).unwrap();
    qp::assign_preset(&store, &preset.id, std::slice::from_ref(&b.id)).unwrap();
    match qp::confirm_preset_change(&store, &pending).unwrap() {
        qp::ConfirmResult::Changed {
            pending: Some(new_pending),
            ..
        } => {
            assert_eq!(new_pending.affected_titles, vec!["Alpha Show", "Beta Show"]);
            assert_eq!(store.load_quality_presets().unwrap()[0].profile, profile());
            match qp::confirm_preset_change(&store, &new_pending).unwrap() {
                qp::ConfirmResult::Applied(titles) => {
                    assert_eq!(titles, vec!["Alpha Show", "Beta Show"])
                }
                other => panic!("expected Applied, got {other:?}"),
            }
        }
        other => panic!("expected Changed, got {other:?}"),
    }
    assert_eq!(load_one(&store, &a.id).profile, changed);
    assert_eq!(load_one(&store, &b.id).profile, changed);
}

#[test]
fn confirm_delete_changed_then_applies() {
    let store = Store::open(fresh_dir("qp-i1-delchanged")).unwrap();
    let a = series_with(&store, "Alpha Show");
    let b = series_with(&store, "Beta Show");
    let preset = qp::create_preset(&store, "P", &profile()).unwrap();
    qp::assign_preset(&store, &preset.id, &[a.id.clone(), b.id.clone()]).unwrap();
    let pending = qp::preview_preset_delete(&store, &preset.id).unwrap();
    assert!(pending.is_delete());
    qp::unlink_series(&store, &b.id).unwrap();
    match qp::confirm_preset_change(&store, &pending).unwrap() {
        qp::ConfirmResult::Changed {
            pending: Some(new_pending),
            ..
        } => {
            assert_eq!(new_pending.affected_titles, vec!["Alpha Show"]);
            assert_eq!(store.load_quality_presets().unwrap().len(), 1);
            assert!(matches!(
                qp::confirm_preset_change(&store, &new_pending).unwrap(),
                qp::ConfirmResult::Applied(_)
            ));
        }
        other => panic!("expected Changed, got {other:?}"),
    }
    assert!(store.load_quality_presets().unwrap().is_empty());
    assert_eq!(load_one(&store, &a.id).profile, profile());
    assert_eq!(load_one(&store, &a.id).preset_id, None);
    assert_eq!(load_one(&store, &b.id).profile, profile());
}

#[test]
fn repair_both_failures_reported_and_series_main_restored() {
    // Item 1: preset write fails AND the series .bak put-back fails: the
    // error names both, and the series main file is still put back.
    let (dir, store, exact, _divergent) = damaged_setup("qp-fix4-repair-selfail");
    std::fs::create_dir(dir.join("quality_presets.tmp")).unwrap();
    std::fs::create_dir(dir.join("series.json.tmp")).unwrap();
    let err = qp::repair_presets(&store).unwrap_err().to_string();
    assert!(err.contains("could not be put back"), "{err}");
    assert!(err.contains("series.json.bak"), "names the file: {err}");
    assert!(
        err.contains("io error") || err.contains("os error"),
        "first error kept: {err}"
    );
    assert_eq!(
        load_one(&store, &exact.id).preset_id,
        Some("p1".to_owned()),
        "series main put back"
    );
}

#[test]
fn delete_both_failures_reported_and_series_main_restored() {
    // Item 1 for delete.
    let dir = fresh_dir("qp-fix4-delete-selfail");
    let store = Store::open(&dir).unwrap();
    let a = series_with(&store, "Alpha Show");
    let preset = qp::create_preset(&store, "P", &profile()).unwrap();
    qp::assign_preset(&store, &preset.id, std::slice::from_ref(&a.id)).unwrap();
    std::fs::create_dir(dir.join("quality_presets.tmp")).unwrap();
    std::fs::create_dir(dir.join("series.json.tmp")).unwrap();
    let err = qp::delete_preset(&store, &preset.id)
        .unwrap_err()
        .to_string();
    assert!(err.contains("could not be put back"), "{err}");
    assert!(err.contains("series.json.bak"), "names the file: {err}");
    assert_eq!(load_one(&store, &a.id).preset_id, Some(preset.id.clone()));
    assert_eq!(store.load_quality_presets().unwrap().len(), 1);
}

#[test]
fn restore_preset_write_failure_reports_kept_copy_path() {
    // Item 7: the copy is recorded as soon as it is written, before the
    // preset write that then fails.
    use pixeltorrent::backup;
    let dir = fresh_dir("qp-fix4-copyrecord");
    let store = Store::open(&dir).unwrap();
    let bak_preset = qp::QualityPreset {
        id: "p0".into(),
        name: "Old".into(),
        profile: profile(),
    };
    std::fs::write(dir.join("quality_presets.json"), b"garbage-main").unwrap();
    std::fs::write(
        dir.join("quality_presets.json.bak"),
        serde_json::to_vec_pretty(std::slice::from_ref(&bak_preset)).unwrap(),
    )
    .unwrap();
    let (_sdir, sstore) = Store::open(fresh_dir("qp-fix4-copyrecord-src"))
        .map(|s| ((), s))
        .unwrap();
    let mut bk = backup::create(&sstore, 1000).unwrap();
    bk.quality_presets = Some(vec![qp::QualityPreset {
        id: "p1".into(),
        name: "Backup".into(),
        profile: profile(),
    }]);
    std::fs::create_dir(dir.join("quality_presets.tmp")).unwrap();
    let err = backup::restore(&store, &bk).unwrap_err().to_string();
    let copies = damaged_copies(&dir, "quality_presets");
    assert_eq!(copies.len(), 1, "{copies:?}");
    assert_eq!(copies[0].1, b"garbage-main");
    assert!(
        err.contains(&copies[0].0.display().to_string()),
        "error reports the real copy path: {err}"
    );
}

#[test]
fn restore_success_summary_shows_kept_copy_paths() {
    // Item 7: successful restore summary names the kept copies.
    use pixeltorrent::backup;
    let dir = fresh_dir("qp-fix4-copyok");
    let store = Store::open(&dir).unwrap();
    std::fs::write(dir.join("quality_presets.json"), b"garbage-main").unwrap();
    std::fs::write(dir.join("quality_presets.json.bak"), b"garbage-bak").unwrap();
    std::fs::write(dir.join("episode_history.json"), b"hist-garbage").unwrap();
    std::fs::write(dir.join("episode_history.json.bak"), b"hist-garbage-bak").unwrap();
    let (_sdir, sstore) = Store::open(fresh_dir("qp-fix4-copyok-src"))
        .map(|s| ((), s))
        .unwrap();
    let mut bk = backup::create(&sstore, 1000).unwrap();
    bk.quality_presets = Some(vec![qp::QualityPreset {
        id: "p1".into(),
        name: "Backup".into(),
        profile: profile(),
    }]);
    bk.episode_history = Some(pixeltorrent::history::EpisodeHistory::default());
    let summary = backup::restore(&store, &bk).unwrap();
    let text = summary.to_string();
    let pcopy = damaged_copies(&dir, "quality_presets");
    let hcopy = {
        let mut v = Vec::new();
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            let name = path.file_name().unwrap().to_string_lossy().into_owned();
            if name.starts_with("episode_history.unreadable") && name.ends_with(".json") {
                v.push(path);
            }
        }
        v
    };
    assert_eq!(pcopy.len(), 1, "{pcopy:?}");
    assert_eq!(hcopy.len(), 1, "{hcopy:?}");
    assert!(text.contains(&pcopy[0].0.display().to_string()), "{text}");
    assert!(text.contains(&hcopy[0].display().to_string()), "{text}");
}

fn damaged_setup(tag: &str) -> (std::path::PathBuf, Store, Series, Series) {
    // Recovered state: bak has p1 (profile()), main is garbage. Returns
    // (dir, store, exact-linked show, divergent-linked show).
    let dir = fresh_dir(tag);
    let store = Store::open(&dir).unwrap();
    let exact = series_with(&store, "Exact Show");
    let divergent = series_with(&store, "Divergent Show");
    let p1 = qp::QualityPreset {
        id: "p1".into(),
        name: "Recovered".into(),
        profile: profile(),
    };
    std::fs::write(
        dir.join("quality_presets.json.bak"),
        serde_json::to_vec_pretty(std::slice::from_ref(&p1)).unwrap(),
    )
    .unwrap();
    let mut divergent_profile = profile();
    divergent_profile.min_quality = "SD".into();
    let mut list = store.load_series().unwrap();
    for s in list.iter_mut() {
        s.preset_id = Some("p1".into());
        if s.id == divergent.id {
            s.profile = divergent_profile.clone();
        } else {
            s.profile = profile();
        }
    }
    store.save_series(&list).unwrap();
    std::fs::write(dir.join("quality_presets.json"), b"garbage-main").unwrap();
    (dir, store, exact, divergent)
}

#[test]
fn repair_confirm_rechecks_after_spare_becomes_unreadable() {
    // Item 2: preview, then the spare copy is destroyed -> Changed with the
    // empty preset list, nothing applied; confirming that starts empty.
    let (dir, store, exact, divergent) = damaged_setup("qp-fix3-repair-spare");
    let pending = qp::preview_repair(&store).unwrap();
    assert!(pending.recovered);
    assert_eq!(pending.affected_titles, vec!["Divergent Show"]);
    std::fs::write(dir.join("quality_presets.json.bak"), b"garbage-bak").unwrap();
    match qp::confirm_repair(&store, &pending).unwrap() {
        qp::RepairConfirmResult::Changed(new_pending) => {
            assert!(!new_pending.recovered);
            assert!(new_pending.presets.is_empty());
            assert_eq!(
                new_pending.affected_titles,
                vec!["Divergent Show", "Exact Show"]
            );
            assert_eq!(
                std::fs::read(dir.join("quality_presets.json")).unwrap(),
                b"garbage-main",
                "nothing applied on Changed"
            );
            assert_eq!(load_one(&store, &exact.id).preset_id, Some("p1".to_owned()));
            match qp::confirm_repair(&store, &new_pending).unwrap() {
                qp::RepairConfirmResult::Applied(outcome) => {
                    assert!(outcome.presets.is_empty());
                    assert_eq!(
                        outcome.unlinked_titles,
                        vec!["Divergent Show", "Exact Show"]
                    );
                }
                other => panic!("expected Applied, got {other:?}"),
            }
        }
        other => panic!("expected Changed, got {other:?}"),
    }
    assert!(store.load_quality_presets().unwrap().is_empty());
    assert_eq!(load_one(&store, &exact.id).preset_id, None);
    assert_eq!(load_one(&store, &exact.id).profile, profile());
    assert_eq!(load_one(&store, &divergent.id).preset_id, None);
}

#[test]
fn repair_confirm_rechecks_after_show_changes() {
    // Item 2: a show becoming an exact match meanwhile shrinks the list.
    let (dir, store, exact, divergent) = damaged_setup("qp-fix3-repair-show");
    let _ = divergent;
    let pending = qp::preview_repair(&store).unwrap();
    assert_eq!(pending.affected_titles, vec!["Divergent Show"]);
    let mut list = store.load_series().unwrap();
    let s = list
        .iter_mut()
        .find(|s| s.title == "Divergent Show")
        .unwrap();
    s.profile = profile();
    store.save_series(&list).unwrap();
    match qp::confirm_repair(&store, &pending).unwrap() {
        qp::RepairConfirmResult::Changed(new_pending) => {
            assert!(new_pending.affected_titles.is_empty());
            assert!(matches!(
                qp::confirm_repair(&store, &new_pending).unwrap(),
                qp::RepairConfirmResult::Applied(_)
            ));
        }
        other => panic!("expected Changed, got {other:?}"),
    }
    assert_eq!(load_one(&store, &exact.id).preset_id, Some("p1".to_owned()));
    assert_eq!(
        load_one(&store, &divergent.id).preset_id,
        Some("p1".to_owned()),
        "now-matching show keeps its link"
    );
    let _ = dir;
}

#[test]
fn repair_preset_write_failure_puts_shows_back_then_retry_works() {
    // Item 3: preset write blocked after shows were unlinked on disk ->
    // series files restored byte for byte; retry shows the same plan.
    let (dir, store, exact, _divergent) = damaged_setup("qp-fix3-repair-putback");
    let series_main_before = std::fs::read(dir.join("series.json")).unwrap();
    let series_bak_before = std::fs::read(dir.join("series.json.bak")).ok();
    std::fs::create_dir(dir.join("quality_presets.tmp")).unwrap();
    assert!(qp::repair_presets(&store).is_err());
    assert_eq!(
        std::fs::read(dir.join("series.json")).unwrap(),
        series_main_before
    );
    assert_eq!(
        std::fs::read(dir.join("series.json.bak")).ok(),
        series_bak_before
    );
    assert_eq!(
        std::fs::read(dir.join("quality_presets.json")).unwrap(),
        b"garbage-main"
    );
    assert_eq!(load_one(&store, &exact.id).preset_id, Some("p1".to_owned()));
    // Restart-equivalent retry: same preview, then it applies.
    std::fs::remove_dir(dir.join("quality_presets.tmp")).unwrap();
    let pending = qp::preview_repair(&store).unwrap();
    assert_eq!(pending.affected_titles, vec!["Divergent Show"]);
    let outcome = qp::repair_presets(&store).unwrap();
    assert_eq!(outcome.unlinked_titles, vec!["Divergent Show"]);
    assert_eq!(load_one(&store, &exact.id).preset_id, Some("p1".to_owned()));
}

#[test]
fn delete_preset_write_failure_puts_shows_back_then_retry_works() {
    // Item 3 for delete: same order, same put-back.
    let dir = fresh_dir("qp-fix3-delete-putback");
    let store = Store::open(&dir).unwrap();
    let a = series_with(&store, "Alpha Show");
    let preset = qp::create_preset(&store, "P", &profile()).unwrap();
    qp::assign_preset(&store, &preset.id, std::slice::from_ref(&a.id)).unwrap();
    let series_main_before = std::fs::read(dir.join("series.json")).unwrap();
    let presets_main_before = std::fs::read(dir.join("quality_presets.json")).unwrap();
    std::fs::create_dir(dir.join("quality_presets.tmp")).unwrap();
    assert!(qp::delete_preset(&store, &preset.id).is_err());
    assert_eq!(
        std::fs::read(dir.join("series.json")).unwrap(),
        series_main_before
    );
    assert_eq!(
        std::fs::read(dir.join("quality_presets.json")).unwrap(),
        presets_main_before
    );
    assert_eq!(
        load_one(&store, &a.id).preset_id,
        Some(preset.id.clone()),
        "link restored"
    );
    std::fs::remove_dir(dir.join("quality_presets.tmp")).unwrap();
    qp::delete_preset(&store, &preset.id).unwrap();
    assert!(store.load_quality_presets().unwrap().is_empty());
    assert_eq!(load_one(&store, &a.id).preset_id, None);
    assert_eq!(load_one(&store, &a.id).profile, profile());
}

#[test]
fn confirm_after_rename_reasks_then_applies_previewed() {
    // Item 4: preset renamed meanwhile -> Changed, nothing applied.
    let store = Store::open(fresh_dir("qp-fix3-rename")).unwrap();
    let a = series_with(&store, "Alpha Show");
    let preset = qp::create_preset(&store, "P", &profile()).unwrap();
    qp::assign_preset(&store, &preset.id, std::slice::from_ref(&a.id)).unwrap();
    let mut changed = profile();
    changed.min_quality = "UHD".into();
    let pending = qp::preview_preset_change(&store, &preset.id, "New Name", &changed).unwrap();
    qp::rename_preset(&store, &preset.id, "Other Name").unwrap();
    match qp::confirm_preset_change(&store, &pending).unwrap() {
        qp::ConfirmResult::Changed {
            pending: Some(new_pending),
            ..
        } => {
            let stored = store.load_quality_presets().unwrap()[0].clone();
            assert_eq!(stored.name, "Other Name", "nothing applied");
            assert_eq!(stored.profile, profile());
            assert!(matches!(
                qp::confirm_preset_change(&store, &new_pending).unwrap(),
                qp::ConfirmResult::Applied(_)
            ));
        }
        other => panic!("expected Changed, got {other:?}"),
    }
    let stored = store.load_quality_presets().unwrap()[0].clone();
    assert_eq!(stored.name, "New Name");
    assert_eq!(stored.profile, changed);
}

#[test]
fn confirm_after_delete_and_recreate_reasks() {
    // Item 4: same id recreated with different values meanwhile.
    let store = Store::open(fresh_dir("qp-fix3-recreate")).unwrap();
    let a = series_with(&store, "Alpha Show");
    let preset = qp::create_preset(&store, "P", &profile()).unwrap();
    qp::assign_preset(&store, &preset.id, std::slice::from_ref(&a.id)).unwrap();
    let mut changed = profile();
    changed.min_quality = "UHD".into();
    let pending = qp::preview_preset_change(&store, &preset.id, "P", &changed).unwrap();
    qp::delete_preset(&store, &preset.id).unwrap();
    let mut recreated_profile = profile();
    recreated_profile.min_quality = "SD".into();
    let recreated = qp::create_preset(&store, "P", &recreated_profile).unwrap();
    assert_eq!(recreated.id, preset.id, "same name hashes to same id");
    match qp::confirm_preset_change(&store, &pending).unwrap() {
        qp::ConfirmResult::Changed { .. } => {
            assert_eq!(
                store.load_quality_presets().unwrap()[0].profile,
                recreated_profile
            );
        }
        other => panic!("expected Changed, got {other:?}"),
    }
}

#[test]
fn confirm_after_restore_reasks() {
    // Item 4: a restore replaced the presets meanwhile.
    use pixeltorrent::backup;
    let store = Store::open(fresh_dir("qp-fix3-restore")).unwrap();
    let a = series_with(&store, "Alpha Show");
    let preset = qp::create_preset(&store, "P", &profile()).unwrap();
    qp::assign_preset(&store, &preset.id, std::slice::from_ref(&a.id)).unwrap();
    let mut changed = profile();
    changed.min_quality = "UHD".into();
    let pending = qp::preview_preset_change(&store, &preset.id, "P", &changed).unwrap();

    let (_sdir, sstore) = Store::open(fresh_dir("qp-fix3-restore-src"))
        .map(|s| ((), s))
        .unwrap();
    let mut bk = backup::create(&sstore, 1000).unwrap();
    let mut restored_profile = profile();
    restored_profile.min_quality = "SD".into();
    bk.quality_presets = Some(vec![qp::QualityPreset {
        id: preset.id.clone(),
        name: "P".into(),
        profile: restored_profile.clone(),
    }]);
    backup::restore(&store, &bk).unwrap();
    match qp::confirm_preset_change(&store, &pending).unwrap() {
        qp::ConfirmResult::Changed { .. } => {}
        other => panic!("expected Changed, got {other:?}"),
    }
    assert_eq!(
        store.load_quality_presets().unwrap()[0].profile,
        restored_profile,
        "restored values untouched by the stale confirm"
    );
}

#[test]
fn choosing_any_clears_both_codec_slots() {
    // Item 5: Any chosen after switching strict on clears everything.
    use pixeltorrent::following::edited_profile;
    let mut baseline = profile();
    baseline.video_codec = String::new();
    baseline.preferred_codec = "HEVC".into();
    let mut edit = edit_from_profile_like_main(&baseline, "C:/x");
    edit.codec_strict = true;
    edit.video_codec = String::new();
    let merged = edited_profile(&baseline, &baseline, &edit);
    assert_eq!(merged.video_codec, "");
    assert_eq!(merged.preferred_codec, "", "Any clears the preference too");

    // Any chosen directly (never strict).
    let edit2 = edit_from_profile_like_main(&baseline, "C:/x");
    let mut edit2 = edit2;
    edit2.video_codec = String::new();
    let merged2 = edited_profile(&baseline, &baseline, &edit2);
    assert_eq!(merged2.video_codec, "");
    assert_eq!(merged2.preferred_codec, "");

    // Next step: after Any, choosing a preferred codec sets only that slot.
    let mut edit3 = edit_from_profile_like_main(&merged, "C:/x");
    edit3.video_codec = "AV1".into();
    let merged3 = edited_profile(&merged, &merged, &edit3);
    assert_eq!(merged3.video_codec, "");
    assert_eq!(merged3.preferred_codec, "AV1");
}

#[test]
fn confirm_changed_kind_and_text_for_rename_values_delete_shows() {
    // Item 3: the lib says what changed, with text built from it.
    let store = Store::open(fresh_dir("qp-fix4-kinds")).unwrap();
    let a = series_with(&store, "Alpha Show");
    let preset = qp::create_preset(&store, "P", &profile()).unwrap();
    qp::assign_preset(&store, &preset.id, std::slice::from_ref(&a.id)).unwrap();
    let mut changed = profile();
    changed.min_quality = "UHD".into();
    let pending = qp::preview_preset_change(&store, &preset.id, "New Name", &changed).unwrap();
    qp::rename_preset(&store, &preset.id, "Other Name").unwrap();
    match qp::confirm_preset_change(&store, &pending).unwrap() {
        qp::ConfirmResult::Changed {
            kind,
            pending: Some(new_pending),
        } => {
            assert_eq!(kind, qp::PresetChangeKind::Renamed);
            let text = qp::changed_confirm_text(&kind, &new_pending);
            assert!(text.contains("Other Name"), "{text}");
            assert!(text.contains("New Name"), "{text}");
        }
        other => panic!("expected Changed/Renamed, got {other:?}"),
    }
    // Values changed meanwhile.
    let pending = qp::preview_preset_change(&store, &preset.id, "Other Name", &changed).unwrap();
    let mut other_profile = profile();
    other_profile.min_quality = "SD".into();
    qp::update_preset(&store, &preset.id, "Other Name", &other_profile).unwrap();
    match qp::confirm_preset_change(&store, &pending).unwrap() {
        qp::ConfirmResult::Changed {
            kind,
            pending: Some(new_pending),
        } => {
            assert_eq!(kind, qp::PresetChangeKind::ValuesChanged);
            let text = qp::changed_confirm_text(&kind, &new_pending);
            assert!(text.contains("values changed"), "{text}");
        }
        other => panic!("expected Changed/ValuesChanged, got {other:?}"),
    }
    // Shows changed meanwhile (preset itself untouched since preview).
    let pending = qp::preview_preset_change(&store, &preset.id, "Other Name", &changed).unwrap();
    let b = series_with(&store, "Beta Show");
    qp::assign_preset(&store, &preset.id, std::slice::from_ref(&b.id)).unwrap();
    match qp::confirm_preset_change(&store, &pending).unwrap() {
        qp::ConfirmResult::Changed {
            kind,
            pending: Some(new_pending),
        } => {
            assert_eq!(kind, qp::PresetChangeKind::ShowsChanged);
            let text = qp::changed_confirm_text(&kind, &new_pending);
            assert!(text.contains("Beta Show"), "{text}");
        }
        other => panic!("expected Changed/ShowsChanged, got {other:?}"),
    }
    // Deleted meanwhile: nothing left to confirm.
    let pending = qp::preview_preset_change(&store, &preset.id, "Other Name", &changed).unwrap();
    qp::delete_preset(&store, &preset.id).unwrap();
    match qp::confirm_preset_change(&store, &pending).unwrap() {
        qp::ConfirmResult::Changed {
            kind,
            pending: None,
        } => {
            assert_eq!(kind, qp::PresetChangeKind::Deleted);
        }
        other => panic!("expected Changed/Deleted, got {other:?}"),
    }
}

#[test]
fn repair_confirm_when_healthy_needs_no_repair() {
    // Minor 6: file became healthy since preview -> write nothing.
    let (dir, store, exact, divergent) = damaged_setup("qp-fix4-repair-healthy");
    let pending = qp::preview_repair(&store).unwrap();
    assert!(pending.recovered);
    // Someone repairs the file by hand: main now holds the recovered list.
    let healthy = serde_json::to_vec_pretty(&pending.presets).unwrap();
    std::fs::write(dir.join("quality_presets.json"), &healthy).unwrap();
    let series_before = std::fs::read(dir.join("series.json")).unwrap();
    match qp::confirm_repair(&store, &pending).unwrap() {
        qp::RepairConfirmResult::NotNeeded(presets) => {
            assert_eq!(presets, pending.presets);
        }
        other => panic!("expected NotNeeded, got {other:?}"),
    }
    assert_eq!(
        std::fs::read(dir.join("series.json")).unwrap(),
        series_before
    );
    assert_eq!(
        std::fs::read(dir.join("quality_presets.json")).unwrap(),
        healthy,
        "nothing rewritten"
    );
    let _ = (exact, divergent);
}

#[test]
fn strict_value_change_keeps_other_codec_slot() {
    // Item 5: changing only the strict value must not clear preferred.
    use pixeltorrent::following::edited_profile;
    let mut baseline = profile();
    baseline.video_codec = "HEVC".into();
    baseline.preferred_codec = "AV1".into();
    let mut edit = edit_from_profile_like_main(&baseline, "C:/x");
    edit.video_codec = "AV1".into();
    let merged = edited_profile(&baseline, &baseline, &edit);
    assert_eq!(merged.video_codec, "AV1");
    assert_eq!(merged.preferred_codec, "AV1", "untouched slot survives");

    // And the non-strict slot: changing preferred keeps a stored strict.
    let mut stored = baseline.clone();
    stored.preferred_codec = "H.264".into();
    let mut edit2 = edit_from_profile_like_main(&baseline, "C:/x");
    edit2.codec_strict = false;
    edit2.video_codec = "AV1".into();
    let merged2 = edited_profile(&stored, &baseline, &edit2);
    assert_eq!(merged2.video_codec, "", "turning strict off clears it");
    assert_eq!(merged2.preferred_codec, "AV1");
}

#[test]
fn poll_queue_replacement_same_key_survives() {
    // Item 6: consumed-entry removal needs feed+key+link+title to match.
    use pixeltorrent::series_poll;
    let mut snapshot = Series::new("s1", "Show");
    snapshot.follow_queue = vec![pending_rel("f", "K")];
    let working = Series::new("s1", "Show");
    let mut stored = snapshot.clone();
    let mut replacement = pending_rel("f", "K");
    replacement.link = "other-link".into();
    stored.follow_queue = vec![replacement.clone(), pending_rel("f", "K")];
    let out = series_poll::poll_save_series(&snapshot, Some(&stored), &working).unwrap();
    assert_eq!(out.follow_queue, vec![replacement]);
}

#[test]
fn failed_early_poll_save_applies_in_same_poll() {
    // Item 2 (correcting fix round 3 item 7): baseline is what is on disk,
    // working copy is the list after queue/backfill changes; the final
    // merge retries whatever the early save did not write, in this poll.
    use pixeltorrent::series_poll;
    let dir = fresh_dir("qp-fix4-earlysave");
    let store = Store::open(&dir).unwrap();
    let mut show = series_with(&store, "Alpha Show");
    show.backfill = true;
    show.follow_queue = vec![pending_rel("dead-feed", "orphan")];
    store.upsert_series(&show).unwrap();
    let before_early = store.load_series().unwrap();

    // Early save (backfill cleared + orphan queue pruned in memory) blocked.
    std::fs::create_dir(dir.join("series.tmp")).unwrap();
    let mut early = before_early.clone();
    early[0].backfill = false;
    early[0].follow_queue.clear();
    assert!(store.upsert_series(&early[0]).is_err());
    // Baseline comes from disk: still backfilled, orphan present.
    let snapshot_list = series_poll::reload_poll_snapshot(&store, before_early);
    assert!(snapshot_list[0].backfill, "baseline from disk");
    assert_eq!(snapshot_list[0].follow_queue.len(), 1);

    // Final save in the same poll: working copy (early changes + episode)
    // merged onto the disk baseline.
    std::fs::remove_dir(dir.join("series.tmp")).unwrap();
    let mut working = early[0].clone();
    working.episodes.insert("E01".into(), ep_state("job1"));
    let stored = store.load_series().unwrap()[0].clone();
    let merged = series_poll::poll_save_series(&snapshot_list[0], Some(&stored), &working).unwrap();
    store.upsert_series(&merged).unwrap();
    let saved = load_one(&store, &show.id);
    assert!(saved.episodes.contains_key("E01"), "poll episode saved");
    assert!(!saved.backfill, "backfill cleared in the same poll");
    assert!(
        saved.follow_queue.is_empty(),
        "pruned queue saved in the same poll"
    );

    // Early save works: nothing is applied twice on a following merge.
    let snapshot2 = series_poll::reload_poll_snapshot(&store, vec![saved.clone()]);
    let working2 = snapshot2[0].clone();
    let stored2 = store.load_series().unwrap()[0].clone();
    let merged2 = series_poll::poll_save_series(&snapshot2[0], Some(&stored2), &working2).unwrap();
    store.upsert_series(&merged2).unwrap();
    let saved2 = load_one(&store, &show.id);
    assert!(!saved2.backfill);
    assert!(saved2.follow_queue.is_empty());
    assert!(saved2.episodes.contains_key("E01"));
}

#[test]
fn final_save_ids_decision_and_same_poll_retry() {
    // Item 1: failed early ids alone enter the final save; dirty shows are
    // unioned in; nothing ready + no failure = no save at all.
    use pixeltorrent::series_poll;
    assert!(series_poll::final_save_ids(&[], &[], false).is_empty());
    assert_eq!(
        series_poll::final_save_ids(&["s1".into()], &[], false),
        vec!["s1"]
    );
    assert_eq!(
        series_poll::final_save_ids(&["s1".into()], &["s1".into(), "s2".into()], true),
        vec!["s1", "s2"]
    );

    // Through reload + merge: early save fails, nothing else is ready, and
    // the final save still lands the backfill clear + pruned queue on disk.
    let dir = fresh_dir("qp-fix5-earlysave");
    let store = Store::open(&dir).unwrap();
    let mut show = series_with(&store, "Alpha Show");
    show.backfill = true;
    show.follow_queue = vec![pending_rel("dead-feed", "orphan")];
    store.upsert_series(&show).unwrap();
    let other = series_with(&store, "Beta Show");
    let before_early = store.load_series().unwrap();

    std::fs::create_dir(dir.join("series.tmp")).unwrap();
    let mut early = before_early.clone();
    for s in early.iter_mut() {
        if s.id == show.id {
            s.backfill = false;
            s.follow_queue.clear();
        }
    }
    let failed_id = show.id.clone();
    assert!(store
        .upsert_series(early.iter().find(|s| s.id == show.id).unwrap())
        .is_err());
    let snapshot_list = series_poll::reload_poll_snapshot(&store, before_early);
    std::fs::remove_dir(dir.join("series.tmp")).unwrap();

    // Another show is dirty from intake in the same poll.
    let mut working_all = early.clone();
    let working_other = working_all.iter_mut().find(|s| s.id == other.id).unwrap();
    working_other
        .episodes
        .insert("E01".into(), ep_state("job2"));
    let dirty_ids = vec![other.id.clone()];
    let ids = series_poll::final_save_ids(std::slice::from_ref(&failed_id), &dirty_ids, false);
    assert_eq!(ids, vec![failed_id.clone(), other.id.clone()]);

    for id in &ids {
        let snap = snapshot_list.iter().find(|s| &s.id == id).unwrap();
        let working = working_all.iter().find(|s| &s.id == id).unwrap();
        let stored = store
            .load_series()
            .unwrap()
            .into_iter()
            .find(|s| &s.id == id)
            .unwrap();
        let merged = series_poll::poll_save_series(snap, Some(&stored), working).unwrap();
        store.upsert_series(&merged).unwrap();
    }
    let saved = load_one(&store, &show.id);
    assert!(!saved.backfill, "backfill cleared in the same poll");
    assert!(
        saved.follow_queue.is_empty(),
        "pruned queue saved in the same poll"
    );
    assert!(load_one(&store, &other.id).episodes.contains_key("E01"));
}

#[test]
fn strict_then_any_then_av1_preferred_only() {
    // Item 2 (lib side): strict HEVC -> Any -> AV1 with switch off.
    use pixeltorrent::following::edited_profile;
    let mut baseline = profile();
    baseline.video_codec = "HEVC".into();
    baseline.preferred_codec = String::new();
    let mut edit = edit_from_profile_like_main(&baseline, "C:/x");
    edit.video_codec = String::new(); // Any, strict still on as a value
    let merged = edited_profile(&baseline, &baseline, &edit);
    assert_eq!(merged.video_codec, "");
    assert_eq!(merged.preferred_codec, "");
    let mut edit2 = edit_from_profile_like_main(&merged, "C:/x");
    edit2.codec_strict = false;
    edit2.video_codec = "AV1".into();
    let merged2 = edited_profile(&merged, &merged, &edit2);
    assert_eq!(merged2.video_codec, "", "no strict codec after Any");
    assert_eq!(merged2.preferred_codec, "AV1");
}

#[test]
fn editor_any_handler_resets_strict_switch() {
    // Item 2 (source check in the style of screenshot_plan): the editor's
    // codec chips handler resets dl-video-strict when Any is chosen.
    let ui = include_str!("../ui/main.slint");
    let at = ui
        .find("value: root.dl-video;")
        .expect("editor codec chips exist");
    let window = &ui[at..(at + 400).min(ui.len())];
    assert!(
        window.contains("dl-video-strict = false"),
        "Any handler resets the strict switch near the codec chips: {window}"
    );
}

#[test]
fn delete_question_uses_current_name_after_rename_and_second_change() {
    // Item 3: preview delete of A, rename to B, confirm asks about B;
    // shows change, confirm still asks about B; confirm deletes B.
    let store = Store::open(fresh_dir("qp-fix5-delname")).unwrap();
    let a = series_with(&store, "Alpha Show");
    let b = series_with(&store, "Beta Show");
    let preset = qp::create_preset(&store, "A", &profile()).unwrap();
    qp::assign_preset(&store, &preset.id, std::slice::from_ref(&a.id)).unwrap();
    let pending = qp::preview_preset_delete(&store, &preset.id).unwrap();
    assert!(
        pending.confirm_text().contains("Delete \"A\""),
        "{}",
        pending.confirm_text()
    );
    qp::rename_preset(&store, &preset.id, "B").unwrap();
    let pending = match qp::confirm_preset_change(&store, &pending).unwrap() {
        qp::ConfirmResult::Changed {
            kind,
            pending: Some(p),
        } => {
            assert_eq!(kind, qp::PresetChangeKind::Renamed);
            let text = qp::changed_confirm_text(&kind, &p);
            assert!(text.contains("Delete \"B\""), "{text}");
            assert!(!text.contains("Delete \"A\""), "{text}");
            *p
        }
        other => panic!("expected Changed/Renamed, got {other:?}"),
    };
    qp::assign_preset(&store, &preset.id, std::slice::from_ref(&b.id)).unwrap();
    let pending = match qp::confirm_preset_change(&store, &pending).unwrap() {
        qp::ConfirmResult::Changed {
            kind,
            pending: Some(p),
        } => {
            assert_eq!(kind, qp::PresetChangeKind::ShowsChanged);
            let text = qp::changed_confirm_text(&kind, &p);
            assert!(text.contains("Delete \"B\""), "{text}");
            assert!(!text.contains("Delete \"A\""), "{text}");
            *p
        }
        other => panic!("expected Changed/ShowsChanged, got {other:?}"),
    };
    assert!(matches!(
        qp::confirm_preset_change(&store, &pending).unwrap(),
        qp::ConfirmResult::Applied(_)
    ));
    assert!(store.load_quality_presets().unwrap().is_empty());
    assert_eq!(load_one(&store, &a.id).preset_id, None);
    assert_eq!(load_one(&store, &b.id).preset_id, None);
}

#[test]
fn edit_question_uses_current_name_after_rename_and_second_change() {
    // Item 3 for an edit that itself renames: both names shown throughout.
    let store = Store::open(fresh_dir("qp-fix5-editname")).unwrap();
    let a = series_with(&store, "Alpha Show");
    let preset = qp::create_preset(&store, "A", &profile()).unwrap();
    qp::assign_preset(&store, &preset.id, std::slice::from_ref(&a.id)).unwrap();
    let mut changed = profile();
    changed.min_quality = "UHD".into();
    let pending = qp::preview_preset_change(&store, &preset.id, "New", &changed).unwrap();
    qp::rename_preset(&store, &preset.id, "B").unwrap();
    let pending = match qp::confirm_preset_change(&store, &pending).unwrap() {
        qp::ConfirmResult::Changed {
            kind,
            pending: Some(p),
        } => {
            assert_eq!(kind, qp::PresetChangeKind::Renamed);
            let text = qp::changed_confirm_text(&kind, &p);
            assert!(text.contains("\"B\""), "{text}");
            assert!(text.contains("\"New\""), "{text}");
            *p
        }
        other => panic!("expected Changed/Renamed, got {other:?}"),
    };
    let b = series_with(&store, "Beta Show");
    qp::assign_preset(&store, &preset.id, std::slice::from_ref(&b.id)).unwrap();
    let pending = match qp::confirm_preset_change(&store, &pending).unwrap() {
        qp::ConfirmResult::Changed {
            kind,
            pending: Some(p),
        } => {
            assert_eq!(kind, qp::PresetChangeKind::ShowsChanged);
            let text = qp::changed_confirm_text(&kind, &p);
            assert!(text.contains("\"B\""), "{text}");
            assert!(text.contains("\"New\""), "{text}");
            *p
        }
        other => panic!("expected Changed/ShowsChanged, got {other:?}"),
    };
    assert!(matches!(
        qp::confirm_preset_change(&store, &pending).unwrap(),
        qp::ConfirmResult::Applied(_)
    ));
    let stored = store.load_quality_presets().unwrap()[0].clone();
    assert_eq!(stored.name, "New");
    assert_eq!(stored.profile, changed);
}

fn ep_state(job: &str) -> pixeltorrent::series::EpisodeState {
    pixeltorrent::series::EpisodeState {
        job_id: job.into(),
        ..Default::default()
    }
}

fn pending_rel(feed: &str, key: &str) -> pixeltorrent::series::PendingRelease {
    pixeltorrent::series::PendingRelease {
        feed_id: feed.into(),
        title: "t".into(),
        link: "l".into(),
        key: key.into(),
        time: 0,
    }
}

#[test]
fn poll_merge_episode_keys_added_changed_deleted() {
    // I4: only keys the poll added/changed/deleted move; stored-only keys stay.
    use pixeltorrent::series_poll;
    let mut snapshot = Series::new("s1", "Show");
    snapshot.episodes.insert("E01".into(), ep_state("snap1"));
    snapshot.episodes.insert("E02".into(), ep_state("snap2"));
    let mut working = snapshot.clone();
    working.episodes.insert("E01".into(), ep_state("poll1"));
    working.episodes.remove("E02");
    working.episodes.insert("E03".into(), ep_state("poll3"));
    let mut stored = snapshot.clone();
    stored.episodes.insert("E01".into(), ep_state("user1"));
    stored.episodes.insert("E04".into(), ep_state("user4"));

    let out = series_poll::poll_save_series(&snapshot, Some(&stored), &working).unwrap();
    assert_eq!(out.episodes["E01"].job_id, "poll1", "poll-changed key wins");
    assert!(
        !out.episodes.contains_key("E02"),
        "poll-deleted key removed"
    );
    assert_eq!(out.episodes["E03"].job_id, "poll3", "poll-added key taken");
    assert_eq!(out.episodes["E04"].job_id, "user4", "stored-only key kept");
    // The user's E02 edit happened while the poll deleted E02 as a stale
    // hold: stored differs from snapshot, so the deletion must not win.
    let mut stored2 = stored.clone();
    stored2.episodes.insert("E02".into(), ep_state("user2-new"));
    let out2 = series_poll::poll_save_series(&snapshot, Some(&stored2), &working).unwrap();
    assert_eq!(
        out2.episodes["E02"].job_id, "user2-new",
        "user-changed key survives poll deletion"
    );
}

#[test]
fn poll_merge_last_episode_only_moves_forward() {
    use pixeltorrent::series_poll;
    let mut snapshot = Series::new("s1", "Show");
    snapshot.last_episode = Some((Some(1), 5));
    let mut working = snapshot.clone();
    working.last_episode = Some((Some(1), 7));
    let mut stored = snapshot.clone();
    stored.last_episode = Some((Some(1), 9));
    let out = series_poll::poll_save_series(&snapshot, Some(&stored), &working).unwrap();
    assert_eq!(out.last_episode, Some((Some(1), 9)), "stored ahead stays");
    stored.last_episode = Some((Some(1), 3));
    let out = series_poll::poll_save_series(&snapshot, Some(&stored), &working).unwrap();
    assert_eq!(out.last_episode, Some((Some(1), 7)), "poll advance applies");
    // Poll did not move it: stored value kept either way.
    let working2 = snapshot.clone();
    let out = series_poll::poll_save_series(&snapshot, Some(&stored), &working2).unwrap();
    assert_eq!(out.last_episode, Some((Some(1), 3)));
}

#[test]
fn poll_merge_queue_consumed_and_backfill_follow_again() {
    // I4: Follow confirmed again during a poll (stored follow choice and
    // queue changed): consumed entries leave the stored queue, new entries
    // and the fresh backfill stay.
    use pixeltorrent::series::FollowStart;
    use pixeltorrent::series_poll;
    let mut snapshot = Series::new("s1", "Show");
    snapshot.backfill = true;
    snapshot.follow_queue = vec![pending_rel("f", "A"), pending_rel("f", "B")];
    let mut working = snapshot.clone();
    working.backfill = false;
    working.follow_queue = vec![pending_rel("f", "A")];
    let mut stored = snapshot.clone();
    stored.follow_start = FollowStart::FutureOnly;
    stored.follow_after = Some((0, 12));
    stored.follow_queue = vec![
        pending_rel("f", "A"),
        pending_rel("f", "B"),
        pending_rel("f", "C"),
    ];

    let out = series_poll::poll_save_series(&snapshot, Some(&stored), &working).unwrap();
    let keys: Vec<&str> = out.follow_queue.iter().map(|p| p.key.as_str()).collect();
    assert_eq!(keys, vec!["A", "C"], "consumed B removed, new C kept");
    assert!(out.backfill, "fresh follow's backfill kept");

    // Same stored data but the follow choice did not change: the poll's
    // backfill clear applies.
    let mut stored_same = stored.clone();
    stored_same.follow_start = snapshot.follow_start;
    stored_same.follow_after = snapshot.follow_after;
    let out2 = series_poll::poll_save_series(&snapshot, Some(&stored_same), &working).unwrap();
    assert!(!out2.backfill, "poll-cleared backfill applies");
}

#[test]
fn poll_merge_onto_restored_show() {
    // I4: a restore replaced the same show during the poll; poll changes
    // land on the restored copy.
    use pixeltorrent::series_poll;
    let mut snapshot = Series::new("s1", "Old Title");
    snapshot.folder = "old".into();
    snapshot.episodes.insert("E01".into(), ep_state("snap1"));
    let mut working = snapshot.clone();
    working.episodes.insert("E01".into(), ep_state("poll1"));
    let mut stored = Series::new("s1", "Restored Title");
    stored.folder = "restored".into();
    stored.episodes.insert("E09".into(), ep_state("restored9"));

    let out = series_poll::poll_save_series(&snapshot, Some(&stored), &working).unwrap();
    assert_eq!(out.title, "Restored Title");
    assert_eq!(out.folder, "restored");
    assert_eq!(out.episodes["E01"].job_id, "poll1");
    assert_eq!(out.episodes["E09"].job_id, "restored9");
}

fn edit_from_profile_like_main(p: &QualityProfile, folder: &str) -> SeriesEdit {
    let strict = !p.video_codec.trim().is_empty();
    SeriesEdit {
        max_resolution: p.max_resolution.clone(),
        min_quality: p.min_quality.clone(),
        source: p.source.clone(),
        video_codec: if strict {
            p.video_codec.clone()
        } else {
            p.preferred_codec.clone()
        },
        codec_strict: strict,
        preferred_codec: if strict {
            p.preferred_codec.clone()
        } else {
            p.video_codec.clone()
        },
        audio_codec: p.audio_codec.clone(),
        audio_channels: p.preferred_channels.clone(),
        version: p.version.clone(),
        group: p.required_group.clone(),
        folder: folder.into(),
        feed_urls: Vec::new(),
    }
}

#[test]
fn edited_profile_cleared_and_changed_back_fields() {
    // I2/I3 lib merge: cleared fields win; changed-back fields do not.
    use pixeltorrent::following::{draft_differs, edited_profile};
    let stored = profile();
    let baseline = stored.clone();
    let mut edit = edit_from_profile_like_main(&baseline, "C:/shows/x");
    edit.min_quality = String::new();
    let merged = edited_profile(&stored, &baseline, &edit);
    assert_eq!(merged.min_quality, "", "cleared field wins");
    assert!(draft_differs(&stored, &baseline, &edit));

    // Stored moved on (preset edit) while the editor still shows baseline:
    // an untouched editor field keeps the stored value and is no draft diff.
    let mut stored_now = profile();
    stored_now.min_quality = "UHD".into();
    let edit2 = edit_from_profile_like_main(&baseline, "C:/shows/x");
    let merged2 = edited_profile(&stored_now, &baseline, &edit2);
    assert_eq!(merged2.min_quality, "UHD");
    assert!(!draft_differs(&stored_now, &baseline, &edit2));
}

#[test]
fn edited_profile_strict_codec_on_and_off() {
    use pixeltorrent::following::edited_profile;
    // Baseline: preferred HEVC only. Turning strict on moves it to the
    // strict slot and clears the preference.
    let mut baseline = profile();
    baseline.video_codec = String::new();
    baseline.preferred_codec = "HEVC".into();
    let mut edit = edit_from_profile_like_main(&baseline, "C:/x");
    edit.codec_strict = true;
    let merged = edited_profile(&baseline, &baseline, &edit);
    assert_eq!(merged.video_codec, "HEVC");
    assert_eq!(merged.preferred_codec, "");

    // Baseline strict HEVC. Turning strict off must clear the strict
    // filter (the reported bug) and keep the codec as preferred.
    let mut baseline2 = profile();
    baseline2.video_codec = "HEVC".into();
    baseline2.preferred_codec = String::new();
    let mut edit2 = edit_from_profile_like_main(&baseline2, "C:/x");
    edit2.codec_strict = false;
    let merged2 = edited_profile(&baseline2, &baseline2, &edit2);
    assert_eq!(merged2.video_codec, "", "strict filter cleared");
    assert_eq!(merged2.preferred_codec, "HEVC");

    // Next step: from there, changing the preferred codec touches only it.
    let mut edit3 = edit_from_profile_like_main(&merged2, "C:/x");
    edit3.video_codec = "AV1".into();
    let merged3 = edited_profile(&merged2, &merged2, &edit3);
    assert_eq!(merged3.video_codec, "");
    assert_eq!(merged3.preferred_codec, "AV1");
}

#[test]
fn folder_only_save_after_preset_edit_keeps_link_and_values() {
    // I3 end to end through following::edit_series (the app's save path):
    // editor loaded at baseline, preset edited meanwhile, user saves only
    // a folder change — merged profile is the stored one, link survives.
    use pixeltorrent::following::edited_profile;
    let store = Store::open(fresh_dir("qp-i3-folder")).unwrap();
    let a = series_with(&store, "Alpha Show");
    let preset = qp::create_preset(&store, "P", &profile()).unwrap();
    qp::assign_preset(&store, &preset.id, std::slice::from_ref(&a.id)).unwrap();
    let baseline = profile();
    let mut stored_now = profile();
    stored_now.min_quality = "UHD".into();
    qp::update_preset(&store, &preset.id, "P", &stored_now).unwrap();

    let editor_edit = edit_from_profile_like_main(&baseline, "D:/new-folder");
    let merged = edited_profile(&stored_now, &baseline, &editor_edit);
    assert_eq!(merged, stored_now);
    let save_edit = edit_from_profile_like_main(&merged, "D:/new-folder");
    edit_series(&store, &a.id, &save_edit).unwrap();
    let s = load_one(&store, &a.id);
    assert_eq!(s.folder, "D:/new-folder");
    assert_eq!(s.profile, stored_now);
    assert_eq!(s.preset_id, Some(preset.id));
}

#[test]
fn poll_save_skips_deleted_show_and_keeps_latest_fields() {
    // I4: the poll's final save applies only poll-owned fields onto the
    // latest stored show, and skips a show deleted meanwhile.
    use pixeltorrent::series_poll;
    let mut snapshot = Series::new("s1", "Show");
    snapshot.folder = "old-folder".into();
    let mut working = snapshot.clone();
    working.folder = "old-folder".into();
    working.episodes.insert(
        "S01E01".into(),
        pixeltorrent::series::EpisodeState {
            job_id: "j1".into(),
            ..Default::default()
        },
    );
    let mut stored = snapshot.clone();
    stored.folder = "new-folder".into();
    stored.profile = profile();
    stored.preset_id = Some("p1".into());
    let merged = series_poll::poll_save_series(&snapshot, Some(&stored), &working).unwrap();
    assert_eq!(merged.folder, "new-folder", "user folder edit kept");
    assert_eq!(merged.profile, profile(), "user preset assignment kept");
    assert_eq!(merged.preset_id, Some("p1".to_owned()));
    assert!(merged.episodes.contains_key("S01E01"), "poll episode kept");
    assert!(
        series_poll::poll_save_series(&snapshot, None, &working).is_none(),
        "deleted show is not resurrected"
    );
}

#[test]
fn old_series_file_without_preset_field_loads() {
    let dir = fresh_dir("qp-oldfile");
    let store = Store::open(&dir).unwrap();
    let a = series_with(&store, "Alpha Show");
    let raw = std::fs::read_to_string(dir.join("series.json")).unwrap();
    let mut value: serde_json::Value = serde_json::from_str(&raw).unwrap();
    for s in value.as_object_mut().unwrap().values_mut() {
        s.as_object_mut().unwrap().remove("preset_id");
    }
    std::fs::write(dir.join("series.json"), value.to_string()).unwrap();
    let s = load_one(&store, &a.id);
    assert_eq!(s.preset_id, None);
    assert!(!dir.join("quality_presets.json").exists());
}

#[test]
fn saving_a_preset_no_show_uses_leaves_series_json_alone() {
    let dir = fresh_dir("qp-unused-save");
    let store = Store::open(&dir).unwrap();
    series_with(&store, "Unlinked Show");
    let preset = qp::create_preset(&store, "Unused", &profile()).unwrap();
    // A folder where the backup copy goes makes any write of series.json fail.
    let _ = std::fs::remove_file(dir.join("series.json.bak"));
    std::fs::create_dir(dir.join("series.json.bak")).unwrap();

    qp::update_preset(&store, &preset.id, "Renamed", &QualityProfile::default()).unwrap();
    let pending = qp::preview_preset_change(&store, &preset.id, "Again", &profile()).unwrap();
    assert!(matches!(
        qp::confirm_preset_change(&store, &pending).unwrap(),
        qp::ConfirmResult::Applied(_)
    ));
}
