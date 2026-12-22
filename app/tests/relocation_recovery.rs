mod common;

use common::fresh_dir;
use pixeltorrent::relocation::{RelocationJournal, RelocationPhase};
use pixeltorrent::store::Store;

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
        std::fs::write(new_base.join("a.bin"), b"copied A").unwrap();
        std::fs::write(new_base.join("sub").join("b.bin"), b"copied B").unwrap();

        let journal = RelocationJournal {
            job_id: "job1".to_owned(),
            old_base: path_str(&old_base),
            new_base: path_str(&new_base),
            files: vec!["a.bin".to_owned(), "sub/b.bin".to_owned()],
            phase,
            copied: vec!["a.bin".to_owned(), "sub/b.bin".to_owned()],
            created_dirs: vec![path_str(&new_base), path_str(&new_base.join("sub"))],
            new_output_dir: path_str(&dir.join("new")),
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
