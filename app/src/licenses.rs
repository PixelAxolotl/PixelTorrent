//! The license notices that go with the exe, for the user to read.

use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};

/// `THIRD-PARTY-LICENSES.txt`, packed by `build.rs`.
const PACKED: &[u8] = include_bytes!(concat!(env!("OUT_DIR"), "/licenses.gz"));

const FILE: &str = "licenses.txt";

/// Everything a copy of the app has to come with: its own license, where its
/// source is, and the notices of what is built into it.
pub fn text() -> io::Result<String> {
    let mut text = format!(
        "PixelTorrent {} is free software under the GNU General Public License,\n\
         version 3 only. It comes with no warranty. The license is at the end of\n\
         this first part.\n\n\
         Source code: https://github.com/PixelAxolotl/PixelTorrent\n\
         (with the engine: git clone --recurse-submodules)\n\n",
        env!("CARGO_PKG_VERSION")
    );
    text.push_str(include_str!("../../LICENSE"));
    text.push_str("\n\n");
    flate2::read::GzDecoder::new(PACKED).read_to_string(&mut text)?;
    Ok(text)
}

/// Writes the notices into `dir` and returns the file.
pub fn write(dir: &Path) -> io::Result<PathBuf> {
    let path = dir.join(FILE);
    // Notepad of older Windows 10 versions needs the mark to read UTF-8.
    let mut file = std::fs::File::create(&path)?;
    file.write_all("\u{feff}".as_bytes())?;
    file.write_all(text()?.as_bytes())?;
    Ok(path)
}
