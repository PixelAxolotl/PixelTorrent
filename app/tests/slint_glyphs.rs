//! Slint files must only use non-ASCII chars verified present in Segoe UI.
//! Slint's femtovg renderer does no per-glyph fallback on Windows, so any
//! other non-ASCII char (ballot boxes, emoji, fullwidth forms, ...) renders
//! as a tofu box. Verify coverage with glyphcheck.ps1 before extending.

use std::collections::BTreeMap;
use std::path::PathBuf;

// Each entry was checked against Segoe UI's cmap (GlyphTypeface) on Windows.
const ALLOWLIST: &[(char, &str)] = &[
    ('\u{00B5}', "MICRO SIGN"),
    ('\u{00B7}', "MIDDLE DOT"),
    ('\u{00D7}', "MULTIPLICATION SIGN"),
    ('\u{2014}', "EM DASH"),
    ('\u{2026}', "HORIZONTAL ELLIPSIS"),
    ('\u{2191}', "UPWARDS ARROW"),
    ('\u{2193}', "DOWNWARDS ARROW"),
    ('\u{221E}', "INFINITY"),
    ('\u{25B2}', "BLACK UP-POINTING TRIANGLE"),
    ('\u{25BC}', "BLACK DOWN-POINTING TRIANGLE"),
    ('\u{25CF}', "BLACK CIRCLE"),
];

#[test]
fn slint_uses_only_verified_glyphs() {
    let ui = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("ui");
    let allowed: std::collections::BTreeSet<char> = ALLOWLIST.iter().map(|(c, _)| *c).collect();
    let mut bad: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut files = 0;
    for entry in std::fs::read_dir(&ui).unwrap() {
        let path = entry.unwrap().path();
        if path.extension().map(|e| e != "slint").unwrap_or(true) {
            continue;
        }
        files += 1;
        let text = std::fs::read_to_string(&path).unwrap();
        for (i, line) in text.lines().enumerate() {
            for ch in line.chars().filter(|c| !c.is_ascii()) {
                if !allowed.contains(&ch) {
                    bad.entry(format!("{}:{}", path.display(), i + 1))
                        .or_default()
                        .push(format!("U+{:04X}", ch as u32));
                }
            }
        }
    }
    assert!(files > 0, "no .slint files found in {}", ui.display());
    assert!(
        bad.is_empty(),
        "unverified non-ASCII chars in Slint UI (tofu risk): {:?}",
        bad
    );
}
