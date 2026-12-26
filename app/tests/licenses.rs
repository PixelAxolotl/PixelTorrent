use pixeltorrent::licenses;

#[test]
fn the_notices_cover_the_app_the_fonts_and_every_direct_dependency() {
    let text = licenses::text().unwrap();
    assert!(text.contains("GNU GENERAL PUBLIC LICENSE"));
    assert!(text.contains("https://github.com/PixelAxolotl/PixelTorrent"));
    assert!(text.contains("DotGothic16 Project Authors"));
    assert!(text.contains("Zen Kaku Gothic Project Authors"));

    let mut in_dependencies = false;
    let mut checked = 0;
    for line in include_str!("../Cargo.toml").lines() {
        if line.starts_with('[') {
            in_dependencies = line.ends_with("dependencies]") && !line.contains("build-");
        } else if let Some((name, _)) = line
            .split_once(" = ")
            .filter(|_| in_dependencies && !line.starts_with('#'))
        {
            assert!(
                text.contains(&format!("\n- {name} ")),
                "{name} is missing: run tools/licenses/update-licenses.py"
            );
            checked += 1;
        }
    }
    assert!(checked > 10);
}

#[test]
fn the_notices_are_written_to_a_file() {
    let dir = std::env::temp_dir().join(format!("pt-licenses-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = licenses::write(&dir).unwrap();
    let written = std::fs::read_to_string(&path).unwrap();
    assert!(written.ends_with(&licenses::text().unwrap()));
    std::fs::remove_dir_all(&dir).unwrap();
}
