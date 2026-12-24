//! A test's temp folder: cleared before use, removed when the test's thread ends.

use std::cell::RefCell;
use std::path::{Path, PathBuf};

struct Made(Vec<PathBuf>);

impl Drop for Made {
    fn drop(&mut self) {
        for dir in &self.0 {
            let _ = std::fs::remove_dir_all(dir);
        }
    }
}

thread_local! {
    static MADE: RefCell<Made> = const { RefCell::new(Made(Vec::new())) };
}

pub fn prepare(dir: &Path) {
    let _ = std::fs::remove_dir_all(dir);
    std::fs::create_dir_all(dir).unwrap();
    MADE.with_borrow_mut(|made| made.0.push(dir.to_path_buf()));
}
