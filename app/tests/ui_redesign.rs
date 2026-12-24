#[path = "common/temp.rs"]
mod temp;
use pixeltorrent::commands::{
    default_qb_dir, qb_counts, qb_selection, save_ui_prefs, QbCounts, QbPreviewRow,
};
use pixeltorrent::store::{Store, UiPrefs};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

fn fresh_dir() -> PathBuf {
    let id = NEXT_ID.fetch_add(1, Ordering::SeqCst);
    let dir = std::env::temp_dir().join(format!(
        "pixeltorrent-redesign-test-{}-{}",
        std::process::id(),
        id
    ));
    temp::prepare(&dir);
    dir
}

fn row(hash: &str) -> QbPreviewRow {
    QbPreviewRow {
        info_hash: hash.to_owned(),
        total_files: 1,
        present_files: 1,
        ..Default::default()
    }
}

fn sample_rows() -> Vec<QbPreviewRow> {
    vec![
        row("ready"),
        QbPreviewRow {
            missing_files: 1,
            ..row("missing")
        },
        QbPreviewRow {
            short_files: 1,
            ..row("short")
        },
        QbPreviewRow {
            already_added: true,
            ..row("have")
        },
        QbPreviewRow {
            error: Some("bad torrent".into()),
            ..Default::default()
        },
    ]
}

#[test]
fn theme_choice_defaults_to_light_and_persists() {
    let prefs: UiPrefs = serde_json::from_str("{}").unwrap();
    assert!(!prefs.dark_theme);
    assert!(!UiPrefs::default().dark_theme);

    let dir = fresh_dir();
    let store = Store::open(&dir).unwrap();
    let dark = UiPrefs {
        dark_theme: true,
        ..Default::default()
    };
    save_ui_prefs(&store, dark).unwrap();
    assert!(store.load_settings().unwrap().ui.dark_theme);
}

#[test]
fn import_counts_sort_rows_into_groups() {
    assert_eq!(
        qb_counts(&sample_rows()),
        QbCounts {
            found: 5,
            ready: 1,
            incomplete: 2,
            already: 1,
            unreadable: 1,
        }
    );
}

#[test]
fn import_selection_skips_incomplete_unless_asked() {
    assert_eq!(qb_selection(&sample_rows(), false), ["ready"]);
    assert_eq!(
        qb_selection(&sample_rows(), true),
        ["ready", "missing", "short"]
    );
}

#[test]
fn default_qb_dir_needs_a_backup_folder() {
    let local = fresh_dir();
    let text = local.to_string_lossy().into_owned();
    assert_eq!(default_qb_dir(Some(&text)), None);
    std::fs::create_dir_all(local.join("qBittorrent").join("BT_backup")).unwrap();
    assert_eq!(
        default_qb_dir(Some(&text)),
        Some(local.join("qBittorrent").to_string_lossy().into_owned())
    );
    assert_eq!(default_qb_dir(None), None);
}
