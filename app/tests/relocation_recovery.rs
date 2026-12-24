mod common;
#[path = "common/disk.rs"]
mod disk;

use common::fresh_dir;
use pixeltorrent::commands::recover_relocation;
use pixeltorrent::peersession::Source;
use pixeltorrent::relocation::{self, RelocationJournal, RelocationPhase};
use pixeltorrent::store::Store;
use std::path::PathBuf;

fn path_str(path: &std::path::Path) -> String {
    path.to_string_lossy().into_owned()
}

#[test]
fn interrupted_copy_or_verified_move_rolls_back_the_destination() {
    for phase in [RelocationPhase::Copying, RelocationPhase::Verified] {
        let dir = fresh_dir("reloc-rollback");
        let store = Store::open(&dir).unwrap();
        let old_base = dir.join("old").join("Show");
        let new_base = dir.join("new").join("Show");
        std::fs::create_dir_all(old_base.join("sub")).unwrap();
        std::fs::write(old_base.join("a.bin"), b"original A").unwrap();
        std::fs::write(old_base.join("sub").join("b.bin"), b"original B").unwrap();

        std::fs::create_dir_all(new_base.join("sub")).unwrap();
        std::fs::write(new_base.join("a.bin"), b"original A").unwrap();
        std::fs::write(new_base.join("sub").join("b.bin"), b"original B").unwrap();

        let journal = RelocationJournal {
            job_id: "job1".to_owned(),
            old_base: path_str(&old_base),
            new_base: path_str(&new_base),
            files: vec!["a.bin".to_owned(), "sub/b.bin".to_owned()],
            phase,
            copied: vec!["a.bin".to_owned(), "sub/b.bin".to_owned()],
            created_dirs: vec![path_str(&new_base), path_str(&new_base.join("sub"))],
            new_output_dir: path_str(&dir.join("new")),
            created: None,
            leftovers: Vec::new(),
        };
        store.save_relocation_journal(&journal).unwrap();
        // A leftover backup must not survive recovery.
        std::fs::write(dir.join("relocation-journal.json.bak"), b"stale").unwrap();

        let note = pixeltorrent::commands::recover_relocation(&store)
            .unwrap()
            .expect("recovery note");
        assert!(note.contains("rolled back"), "{phase:?}: {note}");
        assert!(note.contains("job1"), "{phase:?}: {note}");
        assert!(!new_base.exists(), "{phase:?}: staged destination removed");
        assert!(!new_base.join("a.bin").exists());
        assert!(!new_base.join("sub").exists());

        assert_eq!(
            std::fs::read(old_base.join("a.bin")).unwrap(),
            b"original A"
        );
        assert_eq!(
            std::fs::read(old_base.join("sub").join("b.bin")).unwrap(),
            b"original B"
        );
        assert!(store.load_relocation_journal().unwrap().is_none());
        assert!(!dir.join("relocation-journal.json.bak").exists());
        assert_eq!(
            pixeltorrent::commands::recover_relocation(&store).unwrap(),
            None
        );
    }
}

#[test]
fn committed_move_only_cleans_copied_originals() {
    let dir = fresh_dir("reloc-cleanup");
    let store = Store::open(&dir).unwrap();
    let old_base = dir.join("old").join("Show");
    let new_base = dir.join("new").join("Show");
    std::fs::create_dir_all(old_base.join("sub")).unwrap();
    std::fs::write(old_base.join("a.bin"), b"old A").unwrap();
    std::fs::write(old_base.join("sub").join("b.bin"), b"old B").unwrap();
    std::fs::write(old_base.join("unselected.bin"), b"stay").unwrap();

    std::fs::create_dir_all(new_base.join("sub")).unwrap();
    std::fs::write(new_base.join("a.bin"), b"new A").unwrap();
    std::fs::write(new_base.join("sub").join("b.bin"), b"new B").unwrap();

    let journal = RelocationJournal {
        job_id: "job2".to_owned(),
        old_base: path_str(&old_base),
        new_base: path_str(&new_base),
        files: vec![
            "a.bin".to_owned(),
            "sub/b.bin".to_owned(),
            "unselected.bin".to_owned(),
        ],
        phase: RelocationPhase::Committed,
        copied: vec!["a.bin".to_owned(), "sub/b.bin".to_owned()],
        created_dirs: Vec::new(),
        new_output_dir: path_str(&dir.join("new")),
        created: None,
        leftovers: Vec::new(),
    };
    store.save_relocation_journal(&journal).unwrap();

    let note = pixeltorrent::commands::recover_relocation(&store)
        .unwrap()
        .expect("recovery note");
    assert!(note.contains("finished cleaning old files"), "{note}");
    assert!(note.contains("job2"), "{note}");

    assert!(!old_base.join("a.bin").exists());
    assert!(!old_base.join("sub").join("b.bin").exists());
    assert!(!old_base.join("sub").exists(), "emptied subfolder removed");
    assert!(old_base.exists(), "old base folder itself is kept");
    assert_eq!(
        std::fs::read(old_base.join("unselected.bin")).unwrap(),
        b"stay",
        "unselected originals are left alone"
    );
    assert_eq!(std::fs::read(new_base.join("a.bin")).unwrap(), b"new A");
    assert_eq!(
        std::fs::read(new_base.join("sub").join("b.bin")).unwrap(),
        b"new B"
    );
    assert!(store.load_relocation_journal().unwrap().is_none());
}

#[test]
fn interrupted_committing_move_uses_saved_resume_to_pick_finish_or_rollback() {
    for committed in [true, false] {
        let dir = fresh_dir("reloc-committing");
        let store = Store::open(&dir).unwrap();
        let old_base = dir.join("old").join("Show");
        let new_base = dir.join("new").join("Show");
        let new_output_dir = path_str(&dir.join("new"));
        std::fs::create_dir_all(&old_base).unwrap();
        std::fs::write(old_base.join("a.bin"), b"old A").unwrap();
        std::fs::write(old_base.join("unselected.bin"), b"stay").unwrap();
        std::fs::create_dir_all(&new_base).unwrap();
        std::fs::write(new_base.join("a.bin"), b"new A").unwrap();

        let dir_in_resume = if committed {
            new_output_dir.clone()
        } else {
            path_str(&dir.join("old"))
        };
        let resume = serde_json::json!({ "output_dir": dir_in_resume });
        store
            .save_resume("aa", resume.to_string().as_bytes())
            .unwrap();
        let journal = RelocationJournal {
            job_id: "aa".to_owned(),
            old_base: path_str(&old_base),
            new_base: path_str(&new_base),
            files: vec!["a.bin".to_owned(), "unselected.bin".to_owned()],
            phase: RelocationPhase::Committing,
            copied: vec!["a.bin".to_owned()],
            created_dirs: vec![path_str(&new_base)],
            new_output_dir,
            created: None,
            leftovers: Vec::new(),
        };
        store.save_relocation_journal(&journal).unwrap();

        let note = pixeltorrent::commands::recover_relocation(&store)
            .unwrap()
            .expect("recovery note");
        if committed {
            assert!(note.contains("finished cleaning old files"), "{note}");
            assert_eq!(std::fs::read(new_base.join("a.bin")).unwrap(), b"new A");
            assert!(!old_base.join("a.bin").exists());
            assert_eq!(
                std::fs::read(old_base.join("unselected.bin")).unwrap(),
                b"stay"
            );
        } else {
            assert!(note.contains("rolled back"), "{note}");
            assert!(!new_base.join("a.bin").exists());
            assert!(!new_base.exists(), "created destination folder removed");
            assert_eq!(std::fs::read(old_base.join("a.bin")).unwrap(), b"old A");
        }
        assert!(store.load_relocation_journal().unwrap().is_none());
    }
}

/// a.bin and b.bin copied to the new folder, and nothing committed yet.
fn copied(tag: &str) -> (Store, PathBuf, PathBuf, RelocationJournal) {
    let dir = fresh_dir(tag);
    let store = Store::open(&dir).unwrap();
    let (old, new) = (dir.join("old"), dir.join("new"));
    std::fs::create_dir_all(&old).unwrap();
    std::fs::write(old.join("a.bin"), b"file A").unwrap();
    std::fs::write(old.join("b.bin"), b"file B").unwrap();
    let files = ["a.bin".to_owned(), "b.bin".to_owned()];
    let to = path_str(&new);
    let journal = relocation::copy_and_verify(&store, "aa", &old, &new, &files, None, &to).unwrap();
    assert_eq!(std::fs::read_dir(&new).unwrap().count(), 2);
    (store, old, new, journal)
}

#[test]
fn a_roll_back_removes_only_the_files_the_move_made() {
    // Replaced, edited in place, and one whose original is gone since.
    let (store, old, new, _) = copied("reloc-theirs");
    std::fs::write(new.join("theirs"), b"theirs").unwrap();
    // A virus scanner or an indexer can hold a file this new for a moment.
    let mut tries = 0;
    while let Err(e) = std::fs::rename(new.join("theirs"), new.join("a.bin")) {
        tries += 1;
        assert!(tries < 20, "{e}");
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
    recover_relocation(&store).unwrap().unwrap();
    assert_eq!(std::fs::read(new.join("a.bin")).unwrap(), b"theirs");
    assert!(!new.join("b.bin").exists());
    assert_eq!(std::fs::read(old.join("b.bin")).unwrap(), b"file B");

    let (store, _, new, _) = copied("reloc-edited");
    std::thread::sleep(std::time::Duration::from_millis(50));
    std::fs::write(new.join("a.bin"), b"edited").unwrap();
    recover_relocation(&store).unwrap().unwrap();
    assert_eq!(std::fs::read(new.join("a.bin")).unwrap(), b"edited");

    let (store, old, new, _) = copied("reloc-last");
    std::fs::remove_file(old.join("a.bin")).unwrap();
    recover_relocation(&store).unwrap().unwrap();
    assert_eq!(std::fs::read(new.join("a.bin")).unwrap(), b"file A");
}

/// Stopped after a file got its name and before that was written down.
#[test]
fn a_copy_that_was_just_finished_is_rolled_back_with_its_staging_file() {
    let (store, old, new, journal) = copied("reloc-between");
    let mut json = serde_json::to_value(&journal).unwrap();
    json["phase"] = "copying".into();
    json["copied"] = serde_json::json!(["a.bin"]);
    json["created"][1]["done"] = serde_json::Value::Null;
    let part = json["created"][1]["part"].as_str().unwrap().to_owned();
    std::fs::hard_link(new.join("b.bin"), new.join(part)).unwrap();
    let journal = serde_json::from_value(json).unwrap();
    store.save_relocation_journal(&journal).unwrap();
    recover_relocation(&store).unwrap().unwrap();
    assert!(!new.exists());
    assert_eq!(std::fs::read(old.join("b.bin")).unwrap(), b"file B");
}

#[test]
fn an_original_that_changed_since_the_copy_is_kept() {
    let (store, old, new, journal) = copied("reloc-changed");
    std::thread::sleep(std::time::Duration::from_millis(50));
    std::fs::write(old.join("a.bin"), b"edited").unwrap();
    let said = relocation::commit_and_cleanup(&store, journal).unwrap_err();
    assert!(said.contains("a.bin was left in"), "{said}");
    assert_eq!(std::fs::read(old.join("a.bin")).unwrap(), b"edited");
    assert!(!old.join("b.bin").exists());
    assert!(new.join("a.bin").exists() && new.join("b.bin").exists());
    assert!(store.load_relocation_journal().unwrap().is_none());
}

/// As version 1 wrote it, byte for byte but for the folders.
#[test]
fn a_journal_of_an_older_version_is_recovered() {
    for phase in ["copying", "verified", "committing", "committed"] {
        let (store, old, new, _) = copied(&format!("reloc-older-{phase}"));
        let dir = old.parent().unwrap();
        // Not a copy: another length. And one whose copy is gone.
        std::fs::write(new.join("theirs.bin"), b"longer than the original").unwrap();
        std::fs::write(old.join("theirs.bin"), b"original").unwrap();
        std::fs::write(old.join("gone.bin"), b"original").unwrap();
        let text = format!(
            r#"{{
  "job_id": "aa",
  "old_base": {:?},
  "new_base": {:?},
  "files": ["a.bin", "b.bin", "theirs.bin", "gone.bin"],
  "phase": "{phase}",
  "copied": ["a.bin", "b.bin", "theirs.bin", "gone.bin"],
  "created_dirs": [{:?}],
  "new_output_dir": {:?}
}}"#,
            path_str(&old),
            path_str(&new),
            path_str(&new),
            path_str(&new)
        );
        std::fs::write(dir.join("relocation-journal.json"), text).unwrap();
        let note = recover_relocation(&store).unwrap().unwrap();
        let done = phase == "committed";
        assert_eq!(note.contains("finished"), done, "{note}");
        for name in ["a.bin", "b.bin"] {
            assert_eq!(old.join(name).exists(), !done, "{phase} {name}");
            assert_eq!(new.join(name).exists(), done, "{phase} {name}");
        }
        for path in [
            new.join("theirs.bin"),
            old.join("theirs.bin"),
            old.join("gone.bin"),
        ] {
            assert!(path.exists(), "{phase} {}", path.display());
        }
        assert!(store.load_relocation_journal().unwrap().is_none());
    }
}

/// A folder that can be written but not read cannot be synced.
#[cfg(unix)]
#[test]
fn originals_stay_while_the_new_place_is_not_known_to_be_on_disk() {
    use std::os::unix::fs::PermissionsExt;
    for in_store in [false, true] {
        let (store, old, new, journal) = copied("reloc-sync");
        let folder = if in_store {
            old.parent().unwrap().join("resumes")
        } else {
            new.clone()
        };
        let mode = |bits| {
            std::fs::set_permissions(&folder, std::fs::Permissions::from_mode(bits)).unwrap()
        };
        mode(0o300);
        // Root may read it anyway.
        let blocked = std::fs::File::open(&folder).is_err();
        let done = relocation::commit_and_cleanup(&store, journal);
        mode(0o700);
        if blocked {
            assert!(done.unwrap_err().contains("were kept"));
            assert_eq!(std::fs::read(old.join("a.bin")).unwrap(), b"file A");
            // The next start tries again.
            recover_relocation(&store).unwrap().unwrap();
        }
        assert!(!old.join("a.bin").exists());
        assert_eq!(std::fs::read(new.join("a.bin")).unwrap(), b"file A");
    }
}

#[test]
fn an_original_edited_during_the_copy_is_kept() {
    use std::io::{Seek, Write};
    let dir = fresh_dir("reloc-during");
    let store = Store::open(&dir).unwrap();
    let (old, new) = (dir.join("old"), dir.join("new"));
    std::fs::create_dir_all(&old).unwrap();
    std::fs::write(old.join("a.bin"), vec![7; 64 << 20]).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(50));
    let (folder, original) = (new.clone(), old.join("a.bin"));
    let user = std::thread::spawn(move || {
        while std::fs::read_dir(&folder).map_or(0, |d| d.count()) == 0 {
            std::hint::spin_loop();
        }
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .open(original)
            .unwrap();
        file.seek(std::io::SeekFrom::End(-4)).unwrap();
        file.write_all(b"mine").unwrap();
    });
    let files = ["a.bin".to_owned()];
    let to = path_str(&new);
    let journal = relocation::copy_and_verify(&store, "aa", &old, &new, &files, None, &to).unwrap();
    user.join().unwrap();
    let said = relocation::commit_and_cleanup(&store, journal).unwrap_err();
    assert!(said.contains("a.bin was left in"), "{said}");
    assert!(std::fs::read(old.join("a.bin")).unwrap().ends_with(b"mine"));
}

/// The journal of a finished move whose old files could not be deleted yet, with
/// what the moved torrent and another one use now. That one has `file`, or no
/// known files.
fn left_behind(
    tag: &str,
    moved: &str,
    other: &str,
    file: Option<&str>,
) -> (Store, PathBuf, PathBuf) {
    let (store, old, new, mut journal) = copied(tag);
    journal.phase = RelocationPhase::Committed;
    store.save_relocation_journal(&journal).unwrap();
    let root = old.parent().unwrap();
    let one = serde_json::json!({ "output_dir": path_str(&root.join(moved)), "folder": "." });
    let one = one.to_string();
    store.save_resume("aa", one.as_bytes()).unwrap();
    let source = match file {
        Some(file) => Source::TorrentBytes {
            bytes: disk::torrent_in_order(&[(file, b"file".to_vec())], None).0,
        },
        None => Source::Magnet {
            link: "magnet:?xt=urn:btih:bb".to_owned(),
        },
    };
    let two = serde_json::json!({
        "name": "Other", "backend": source, "output_dir": path_str(root), "folder": other,
    });
    let two = two.to_string();
    store.save_resume("bb", two.as_bytes()).unwrap();
    (store, old, new)
}

#[test]
fn recovery_deletes_no_originals_that_a_torrent_uses_again() {
    let a = Some("a.bin");
    for (moved, other, file, kept) in [
        ("new", "elsewhere", a, false),
        ("old", "elsewhere", a, true),
        ("third", "elsewhere", a, true),
        ("new", "old", a, true),
        // Next to them, through the folder above, and not known.
        ("new", "old", Some("other.bin"), false),
        ("new", ".", Some("old/a.bin"), true),
        ("new", "OLD", a, true),
        ("new", "elsewhere", None, true),
    ] {
        if other == "OLD" && !cfg!(windows) {
            continue;
        }
        let (store, old, new) = left_behind("reloc-again", moved, other, file);
        let note = recover_relocation(&store).unwrap().unwrap();
        assert_eq!(note.contains("kept the old files"), kept, "{note}");
        for name in ["a.bin", "b.bin"] {
            assert_eq!(old.join(name).exists(), kept, "{moved} {other} {file:?}");
            assert!(new.join(name).exists());
        }
        assert!(store.load_relocation_journal().unwrap().is_none());
    }
}

#[test]
fn a_new_move_first_finishes_the_one_left_behind() {
    for (moved, kept) in [("new", false), ("old", true)] {
        let (store, old, _) = left_behind("reloc-next", moved, "elsewhere", Some("c.bin"));
        let (from, to) = (old.with_file_name("elsewhere"), old.with_file_name("next"));
        std::fs::create_dir_all(&from).unwrap();
        std::fs::write(from.join("c.bin"), b"file C").unwrap();
        let files = ["c.bin".to_owned()];
        let dir = path_str(&to);
        relocation::copy_and_verify(&store, "bb", &from, &to, &files, None, &dir).unwrap();
        assert_eq!(old.join("a.bin").exists(), kept);
        let journal = store.load_relocation_journal().unwrap().unwrap();
        assert_eq!(journal.job_id, "bb");
    }
}

/// Stopped on a drive without hard links after the empty file got its name and
/// before that was written down.
#[test]
fn a_roll_back_names_the_file_it_leaves() {
    let (store, _, new, journal) = copied("reloc-empty");
    let mut json = serde_json::to_value(&journal).unwrap();
    json["phase"] = "copying".into();
    json["copied"] = serde_json::json!(["a.bin"]);
    json["created"][1]["done"] = serde_json::Value::Null;
    json["created"][1]["id"] = serde_json::Value::Null;
    std::fs::write(new.join("b.bin"), b"").unwrap();
    let journal = serde_json::from_value(json).unwrap();
    store.save_relocation_journal(&journal).unwrap();
    let note = recover_relocation(&store).unwrap().unwrap();
    assert!(note.contains("; b.bin was left in"), "{note}");
    assert!(!new.join("a.bin").exists() && new.join("b.bin").exists());
}
