use pixeltorrent::automation::*;
use pixeltorrent::store::{Settings, Store};

fn dir(tag: &str) -> std::path::PathBuf {
    let d = std::env::temp_dir().join(format!("pt-auto-{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&d);
    std::fs::create_dir_all(&d).unwrap();
    d
}

#[test]
fn defaults_keep_old_behaviour() {
    let a = Automation::default();
    assert!(a.sequential && a.web_seeds);
    assert!(!a.super_seed && !a.watch_enabled && !a.move_enabled && !a.script_enabled);
    assert_eq!(a.encryption, EncryptionMode::Allow);
    assert!(a.validate().is_ok());
}

#[test]
fn assign_group_sets_existing_groups_only() {
    let mut a = Automation::default();
    a.groups.push(ThrottleGroup {
        name: "Night".into(),
        down_kbps: 100,
        up_kbps: 50,
    });
    assert!(a.assign_group("torrent-a", "Night"));
    assert_eq!(
        a.group_of.get("torrent-a").map(String::as_str),
        Some("Night")
    );
    assert!(!a.assign_group("torrent-b", "Missing"));
    assert!(!a.group_of.contains_key("torrent-b"));
}

use std::collections::{HashMap, HashSet};

#[test]
fn pending_group_choice_stays_queued_until_save_succeeds() {
    let mut auto = Automation::default();
    auto.groups.push(ThrottleGroup {
        name: "Night".into(),
        down_kbps: 500,
        up_kbps: 100,
    });
    let job_ids = HashSet::from(["torrent-a".to_owned()]);
    let mut pending = HashMap::from([("torrent-a".to_owned(), "Night".to_owned())]);

    let err = apply_group_choices(&auto, &mut pending, &job_ids, |_| {
        Err("disk full".to_owned())
    })
    .unwrap_err();
    assert_eq!(err, "disk full");
    assert_eq!(
        pending.get("torrent-a").map(String::as_str),
        Some("Night"),
        "a save failure must keep the queued choice"
    );
    assert!(auto.group_of.is_empty());

    let mut saved = None;
    let sync = apply_group_choices(&auto, &mut pending, &job_ids, |next| {
        saved = Some(next.clone());
        Ok(())
    })
    .unwrap();
    assert!(pending.is_empty());
    assert_eq!(
        sync.updated
            .as_ref()
            .and_then(|a| a.group_of.get("torrent-a"))
            .map(String::as_str),
        Some("Night")
    );
    assert_eq!(saved, sync.updated);
}

#[test]
fn pending_group_saves_despite_an_unrelated_invalid_setting() {
    let store = Store::open(dir("group-invalid-other")).unwrap();
    let mut auto = Automation {
        watch_enabled: true,
        watch_dir: "Z:\\definitely\\unplugged".into(),
        ..Default::default()
    };
    auto.groups.push(ThrottleGroup {
        name: "Night".into(),
        down_kbps: 500,
        up_kbps: 100,
    });
    assert!(auto.validate().is_err());
    let job_ids = HashSet::from(["torrent-a".to_owned()]);
    let mut pending = HashMap::from([("torrent-a".to_owned(), "Night".to_owned())]);
    let sync = apply_group_choices(&auto, &mut pending, &job_ids, |next| {
        store.save_automation(next).map_err(|e| e.to_string())
    })
    .unwrap();
    assert!(pending.is_empty());
    assert_eq!(
        sync.updated
            .as_ref()
            .and_then(|a| a.group_of.get("torrent-a"))
            .map(String::as_str),
        Some("Night")
    );
    let stored = store.load_automation().unwrap();
    assert_eq!(
        stored.group_of.get("torrent-a").map(String::as_str),
        Some("Night")
    );
    assert!(stored.watch_enabled && stored.validate().is_err());
}

#[test]
fn none_clears_a_group_also_of_a_removed_torrent() {
    let mut auto = Automation::default();
    auto.groups.push(ThrottleGroup {
        name: "Night".into(),
        down_kbps: 500,
        up_kbps: 100,
    });
    auto.group_of.insert("kept".into(), "Night".into());
    auto.group_of.insert("removed".into(), "Night".into());
    auto.group_of.insert("not-loaded".into(), "Night".into());
    let job_ids = HashSet::from(["kept".to_owned()]);
    let mut pending = HashMap::from([
        ("kept".to_owned(), String::new()),
        ("removed".to_owned(), String::new()),
        ("never-added".to_owned(), "Night".to_owned()),
    ]);
    let mut saves = 0;
    let sync = apply_group_choices(&auto, &mut pending, &job_ids, |_| {
        saves += 1;
        Ok(())
    })
    .unwrap();
    assert_eq!(saves, 1);
    assert!(
        pending.is_empty(),
        "a choice without a torrent must be dropped"
    );
    let next = sync.updated.expect("clearing changed the groups");
    assert!(
        !next.group_of.contains_key("kept"),
        "None clears the old cap"
    );
    assert!(
        !next.group_of.contains_key("removed"),
        "removed job is forgotten"
    );
    assert!(
        next.group_of.contains_key("not-loaded"),
        "a torrent that is only missing from the list keeps its group"
    );
}

#[test]
fn store_roundtrip_and_missing_file() {
    let d = dir("store");
    let store = Store::open(&d).unwrap();
    assert_eq!(store.load_automation().unwrap(), Automation::default());
    let mut a = Automation {
        script_enabled: true,
        script_cmd: "echo %N".into(),
        encryption: EncryptionMode::Require,
        ..Default::default()
    };
    a.groups.push(ThrottleGroup {
        name: "Night".into(),
        down_kbps: 500,
        up_kbps: 100,
    });
    a.group_of.insert("abc".into(), "Night".into());
    store.save_automation(&a).unwrap();
    assert_eq!(store.load_automation().unwrap(), a);
}

#[test]
fn unknown_and_missing_fields_load() {
    let d = dir("fields");
    std::fs::write(
        d.join("automation.json"),
        br#"{"super_seed":true,"future":1}"#,
    )
    .unwrap();
    let a = Store::open(&d).unwrap().load_automation().unwrap();
    assert!(a.super_seed && a.sequential);
}

#[test]
fn corrupt_file_falls_back_to_backup() {
    let d = dir("corrupt");
    let store = Store::open(&d).unwrap();
    let a = Automation {
        super_seed: true,
        ..Default::default()
    };
    store.save_automation(&a).unwrap();
    store.save_automation(&a).unwrap(); // second save leaves a .bak
    std::fs::write(d.join("automation.json"), b"{nope").unwrap();
    assert!(store.load_automation().unwrap().super_seed);
}

#[test]
fn schedule_same_day_and_overnight() {
    let day = ScheduleRule {
        days: 0b0000001,
        start_min: 9 * 60,
        end_min: 17 * 60,
        down_kbps: 100,
        up_kbps: 10,
    };
    assert!(day.is_active(0, 9 * 60));
    assert!(day.is_active(0, 17 * 60 - 1));
    assert!(!day.is_active(0, 17 * 60));
    assert!(!day.is_active(1, 12 * 60));
    // Friday 22:00 -> 06:00 runs into Saturday morning, not Friday morning.
    let night = ScheduleRule {
        days: 1 << 4,
        start_min: 22 * 60,
        end_min: 6 * 60,
        down_kbps: 0,
        up_kbps: 0,
    };
    assert!(night.is_active(4, 23 * 60));
    assert!(night.is_active(5, 5 * 60));
    assert!(!night.is_active(4, 5 * 60));
    assert!(!night.is_active(5, 23 * 60));
    assert!(!night.is_active(5, 6 * 60));
}

#[test]
fn schedule_caps_pick_first_match_and_manual_reduced_wins() {
    let rules = vec![
        ScheduleRule {
            days: ALL_DAYS,
            start_min: 0,
            end_min: 600,
            down_kbps: 50,
            up_kbps: 5,
        },
        ScheduleRule {
            days: ALL_DAYS,
            start_min: 0,
            end_min: 1200,
            down_kbps: 99,
            up_kbps: 9,
        },
    ];
    assert_eq!(schedule_caps(&rules, 2, 100), Some((50, 5)));
    assert_eq!(schedule_caps(&rules, 2, 700), Some((99, 9)));
    assert_eq!(schedule_caps(&rules, 2, 1300), None);

    let mut s = Settings {
        down_cap_kbps: 1000,
        up_cap_kbps: 200,
        alt_down_cap_kbps: 10,
        alt_up_cap_kbps: 1,
        ..Default::default()
    };
    let mut a = Automation {
        schedule: rules,
        ..Default::default()
    };
    // Disabled schedule is ignored.
    assert_eq!(effective_caps_at(&s, &a, 2, 100), (1000, 200));
    a.schedule_enabled = true;
    assert_eq!(effective_caps_at(&s, &a, 2, 100), (50, 5));
    assert_eq!(effective_caps_at(&s, &a, 2, 1300), (1000, 200));
    s.speed_reduced = true;
    assert_eq!(effective_caps_at(&s, &a, 2, 100), (10, 1));
}

#[test]
fn validation_rejects_unworkable_settings() {
    let mut a = Automation {
        watch_enabled: true,
        ..Default::default()
    };
    assert_eq!(a.validate().unwrap_err().field, "watch_dir");
    a.watch_dir = "Z:\\definitely\\missing".into();
    assert_eq!(a.validate().unwrap_err().field, "watch_dir");
    a.watch_enabled = false;
    a.move_enabled = true;
    assert_eq!(a.validate().unwrap_err().field, "move_dir");
    a.move_enabled = false;
    a.script_enabled = true;
    a.script_cmd = "  ".into();
    assert_eq!(a.validate().unwrap_err().field, "script_cmd");
    a.script_enabled = false;
    a.schedule.push(ScheduleRule {
        days: 0,
        start_min: 1,
        end_min: 2,
        down_kbps: 0,
        up_kbps: 0,
    });
    assert_eq!(a.validate().unwrap_err().field, "schedule");
    a.schedule[0].days = 1;
    a.schedule[0].end_min = 1;
    assert!(a.validate().is_err());
    a.schedule[0].end_min = 1500;
    assert!(a.validate().is_err());
    a.schedule.clear();
    a.groups.push(ThrottleGroup {
        name: " ".into(),
        down_kbps: 0,
        up_kbps: 0,
    });
    assert_eq!(a.validate().unwrap_err().field, "groups");
    a.groups[0].name = "A".into();
    a.groups.push(ThrottleGroup {
        name: "a".into(),
        down_kbps: 0,
        up_kbps: 0,
    });
    assert!(a.validate().is_err());
}

#[test]
fn group_limits_split_among_running_members() {
    let mut a = Automation::default();
    a.groups.push(ThrottleGroup {
        name: "G".into(),
        down_kbps: 900,
        up_kbps: 0,
    });
    a.groups.push(ThrottleGroup {
        name: "H".into(),
        down_kbps: 2,
        up_kbps: 60,
    });
    for (id, g) in [
        ("a", "G"),
        ("b", "G"),
        ("c", "G"),
        ("d", "H"),
        ("e", "H"),
        ("f", "H"),
    ] {
        a.group_of.insert(id.into(), g.into());
    }
    let ids: Vec<String> = ["a", "b", "c", "d", "e", "f", "zz"]
        .iter()
        .map(|s| s.to_string())
        .collect();
    let lim = a.group_limits(&ids);
    assert_eq!(lim["a"], (300, 0));
    // 2 split three ways never rounds to 0 (which would mean unlimited).
    assert_eq!(lim["d"], (1, 20));
    assert!(!lim.contains_key("zz"));
    // Only running members count.
    let lim = a.group_limits(&["a".to_string()]);
    assert_eq!(lim["a"], (900, 0));
    a.groups.remove(0);
    a.prune_assignments();
    assert!(!a.group_of.contains_key("a") && a.group_of.contains_key("d"));
}

#[test]
fn profiles_apply_and_match() {
    let mut s = Settings::default();
    assert_eq!(matching_profile(&s).map(|p| p.key), Some("balanced"));
    apply_profile(&mut s, peer_profile("private").unwrap());
    assert!(!s.dht_enabled && !s.lsd_enabled);
    assert_eq!(matching_profile(&s).map(|p| p.key), Some("private"));
    s.total_cap += 1;
    assert!(matching_profile(&s).is_none());
    assert!(peer_profile("nope").is_none());
}

#[test]
fn encryption_keys_roundtrip() {
    for m in EncryptionMode::ALL {
        assert_eq!(EncryptionMode::from_key(m.key()), m);
    }
    assert_eq!(EncryptionMode::from_key("junk"), EncryptionMode::Allow);
}

#[test]
fn watch_scan_and_mark() {
    let d = dir("watch");
    std::fs::write(d.join("b.torrent"), b"x").unwrap();
    std::fs::write(d.join("a.TORRENT"), b"x").unwrap();
    std::fs::write(d.join("c.txt"), b"x").unwrap();
    std::fs::write(d.join("d.torrent.added"), b"x").unwrap();
    std::fs::create_dir(d.join("sub.torrent")).unwrap();
    let found = scan_watch_dir(&d);
    let names: Vec<_> = found
        .iter()
        .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
        .collect();
    assert_eq!(names, ["a.TORRENT", "b.torrent"]);
    let marked = mark_watch_file(&found[1], true).unwrap();
    assert!(marked.ends_with("b.torrent.added") && marked.exists());
    assert_eq!(scan_watch_dir(&d).len(), 1);
    assert!(scan_watch_dir(&d.join("missing")).is_empty());
}

#[test]
fn script_expansion() {
    let v = ScriptVars {
        name: "My \"Show\"",
        path: "D:\\dl\\My Show",
        infohash: "abc",
        size_bytes: 42,
    };
    #[cfg(unix)]
    assert_eq!(
        expand_script("copy %F x_%I %Z 100%% %N %q %", &v),
        r#"copy "$PT_PATH" x_"$PT_INFOHASH" 42 100% "$PT_NAME" %q %"#
    );
    #[cfg(windows)]
    assert_eq!(
        expand_script("copy %F x_%I %Z 100%% %N %q %", &v),
        "copy \"D:\\dl\\My Show\" x_\"abc\" 42 100% \"My Show\" %q %"
    );
    // Inside quotes of the template a value gets no second pair.
    #[cfg(unix)]
    assert_eq!(
        expand_script(r#"say "Done: %N" %I \"%I\""#, &v),
        r#"say "Done: $PT_NAME" "$PT_INFOHASH" \""$PT_INFOHASH"\""#
    );
    #[cfg(windows)]
    assert_eq!(
        expand_script(r#"say "Done: %N" %I"#, &v),
        r#"say "Done: My Show" "abc""#
    );
}

#[test]
fn move_files_keeps_layout_and_never_overwrites() {
    let d = dir("move");
    let old = d.join("old");
    let new = d.join("new");
    std::fs::create_dir_all(old.join("t/sub")).unwrap();
    std::fs::write(old.join("t/a.bin"), b"1").unwrap();
    std::fs::write(old.join("t/sub/b.bin"), b"22").unwrap();
    let files = vec![
        "t/a.bin".to_string(),
        "t/sub/b.bin".to_string(),
        "t/missing.bin".to_string(),
    ];
    assert_eq!(move_files(&old, &new, &files).unwrap(), 2);
    assert_eq!(std::fs::read(new.join("t/sub/b.bin")).unwrap(), b"22");
    assert!(!old.join("t/sub").exists(), "emptied folders are removed");

    // Destination collision refuses and leaves the source alone.
    std::fs::create_dir_all(old.join("t")).unwrap();
    std::fs::write(old.join("t/a.bin"), b"new").unwrap();
    let err = move_files(&old, &new, &["t/a.bin".to_string()]).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::AlreadyExists);
    assert_eq!(std::fs::read(old.join("t/a.bin")).unwrap(), b"new");

    // Path traversal in a hostile torrent is refused.
    let err = move_files(&old, &new, &["../evil".to_string()]).unwrap_err();
    assert_eq!(err.kind(), std::io::ErrorKind::InvalidInput);
}

#[test]
fn script_runs_with_env() {
    let d = dir("script");
    let out = d.join("out.txt");
    let v = ScriptVars {
        name: "n1",
        path: &d.to_string_lossy(),
        infohash: "h1",
        size_bytes: 7,
    };
    let cmd = format!("echo %N %Z > \"{}\"", out.display());
    spawn_script(&cmd, &v, Some(&d)).unwrap();
    for _ in 0..50 {
        if out.exists()
            && std::fs::metadata(&out)
                .map(|m| m.len() > 0)
                .unwrap_or(false)
        {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    let text = std::fs::read_to_string(&out).unwrap();
    assert!(text.contains("n1") && text.contains('7'), "{text}");
}

#[test]
fn day_and_time_text() {
    assert_eq!(
        days_mask(&[true, true, true, true, true, false, false]),
        0b0011111
    );
    assert_eq!(days_label(0b0011111), "Mon-Fri");
    assert_eq!(days_label(ALL_DAYS), "Every day");
    assert_eq!(days_label(0b1100000), "Sat, Sun");
    assert_eq!(days_label(0b0000101), "Mon, Wed");
    assert_eq!(days_label(0), "No days");
    assert_eq!(parse_hhmm("22:00"), Some(1320));
    assert_eq!(parse_hhmm(" 6:05 "), Some(365));
    for bad in ["24:00", "12:60", "1200", "12:5", ":30", "ab:cd", ""] {
        assert_eq!(parse_hhmm(bad), None, "{bad}");
    }
    assert_eq!(fmt_hhmm(365), "06:05");
    let rule = ScheduleRule {
        days: 0b0011111,
        start_min: 1320,
        end_min: 360,
        down_kbps: 0,
        up_kbps: 50,
    };
    assert_eq!(describe_window(&rule), "Mon-Fri 22:00-06:00");
    assert_eq!(describe_caps(0, 50), "Down unlimited · Up 50 KiB/s");
}

/// `cmd` pastes variables into its line before reading it, so a name could
/// close its quotes and start a program of its own.
#[cfg(windows)]
#[test]
fn a_torrent_name_cannot_run_a_command() {
    let d = dir("injection");
    let (bait, seen) = (d.join("bait.txt"), d.join("seen.txt"));
    let run_with = |placeholder: &str, name: String| {
        let _ = std::fs::remove_file(&seen);
        let vars = ScriptVars {
            name: &name,
            path: "x",
            infohash: "abc",
            size_bytes: 1,
        };
        let template = format!("echo {placeholder}> \"{}\"", seen.display());
        spawn_script(&template, &vars, None).unwrap();
        for _ in 0..100 {
            if std::fs::read_to_string(&seen).is_ok_and(|text| text.ends_with('\n')) {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(100));
        }
        std::thread::sleep(std::time::Duration::from_millis(300));
        assert!(!bait.exists(), "{name} ran a command");
        std::fs::read_to_string(&seen).unwrap().trim().to_owned()
    };
    let attack = format!("\" & echo x> \"{}\" & rem \"", bait.display());
    // With quotes in the user's own command too.
    for placeholder in ["%N", "\"%N\""] {
        let run = |name: String| run_with(placeholder, name);
        run(attack.clone());
        run(format!("%PT_NAME%{attack}"));
        run(format!("%PT_NAME%\r\n{attack}"));
        run(format!("Show & echo x> {}", bait.display()));
        assert_eq!(run("100% Show & more".into()), "\"100% Show & more\"");
    }
}
