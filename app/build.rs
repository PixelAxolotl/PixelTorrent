use slint_build::{CompilerConfiguration, EmbedResourcesKind};
use std::path::PathBuf;

/// Turns `assets/icon.ico` into a Windows `.res` (icon group id 1) so the exe
/// shows the logo in Explorer and the taskbar, and the tray can load it by id.
/// Hand-rolled so no resource-compiler crate is needed.
fn icon_res(icos: &[(u16, &[u8])], version_info: &[u8]) -> Vec<u8> {
    fn u16at(b: &[u8], o: usize) -> u16 {
        u16::from_le_bytes([b[o], b[o + 1]])
    }
    fn u32at(b: &[u8], o: usize) -> u32 {
        u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
    }
    fn entry(out: &mut Vec<u8>, kind: u16, id: u16, data: &[u8]) {
        out.extend((data.len() as u32).to_le_bytes());
        out.extend(32u32.to_le_bytes());
        out.extend([0xFF, 0xFF]);
        out.extend(kind.to_le_bytes());
        out.extend([0xFF, 0xFF]);
        out.extend(id.to_le_bytes());
        out.extend(0u32.to_le_bytes()); // data version
        out.extend(0x1030u16.to_le_bytes()); // MOVEABLE | PURE | DISCARDABLE
        out.extend(0x0409u16.to_le_bytes()); // en-US
        out.extend(0u32.to_le_bytes()); // version
        out.extend(0u32.to_le_bytes()); // characteristics
        out.extend(data);
        while !out.len().is_multiple_of(4) {
            out.push(0);
        }
    }
    // Mandatory empty first entry.
    let mut res = Vec::new();
    res.extend(0u32.to_le_bytes());
    res.extend(32u32.to_le_bytes());
    res.extend([0xFF, 0xFF, 0, 0, 0xFF, 0xFF, 0, 0]);
    res.extend([0u8; 16]);
    for &(group_id, ico) in icos {
        let count = u16at(ico, 4) as usize;
        let mut group = vec![0, 0, 1, 0];
        group.extend((count as u16).to_le_bytes());
        for i in 0..count {
            let e = 6 + i * 16;
            let size = u32at(ico, e + 8) as usize;
            let off = u32at(ico, e + 12) as usize;
            // Each group owns ids group_id*100 + 1.. so they never collide.
            let id = group_id * 100 + (i + 1) as u16;
            entry(&mut res, 3, id, &ico[off..off + size]);
            group.extend(&ico[e..e + 12]);
            group.extend(id.to_le_bytes());
        }
        entry(&mut res, 14, group_id, &group);
    }
    // RT_VERSION: Windows names notifications and the Task Manager row after
    // the file description instead of "PixelTorrent.exe".
    entry(&mut res, 16, 1, version_info);
    res
}

fn utf16z(s: &str) -> Vec<u8> {
    s.encode_utf16()
        .chain([0])
        .flat_map(u16::to_le_bytes)
        .collect()
}

/// One VS_VERSIONINFO node: header, key, value, then children (each aligned
/// to 4 bytes; the node length leaves out the padding after its last child).
fn version_block(
    key: &str,
    value: &[u8],
    value_len: u16,
    text: bool,
    children: &[Vec<u8>],
) -> Vec<u8> {
    let mut b = vec![0, 0];
    b.extend(value_len.to_le_bytes());
    b.extend(u16::from(text).to_le_bytes());
    b.extend(utf16z(key));
    while b.len() % 4 != 0 {
        b.push(0);
    }
    b.extend(value);
    for (i, child) in children.iter().enumerate() {
        while b.len() % 4 != 0 {
            b.push(0);
        }
        let _ = i;
        b.extend(child);
    }
    let len = b.len() as u16;
    b[0..2].copy_from_slice(&len.to_le_bytes());
    b
}

fn version_info(version: &str) -> Vec<u8> {
    let mut n = version.split('.').map(|p| p.parse::<u32>().unwrap_or(0));
    let (a, b, c) = (
        n.next().unwrap_or(0),
        n.next().unwrap_or(0),
        n.next().unwrap_or(0),
    );
    let ms = (a << 16) | b;
    let ls = c << 16;
    let mut fixed = Vec::new();
    for v in [
        0xFEEF_04BDu32,
        0x0001_0000,
        ms,
        ls,
        ms,
        ls,
        0x3F,
        0,
        0x0004_0004,
        1,
        0,
        0,
        0,
    ] {
        fixed.extend(v.to_le_bytes());
    }
    let full = format!("{a}.{b}.{c}.0");
    let strings: Vec<Vec<u8>> = [
        ("CompanyName", "PixelAxolotl"),
        ("FileDescription", "PixelTorrent"),
        ("FileVersion", full.as_str()),
        ("InternalName", "PixelTorrent"),
        ("OriginalFilename", "PixelTorrent.exe"),
        ("ProductName", "PixelTorrent"),
        ("ProductVersion", full.as_str()),
    ]
    .iter()
    .map(|(k, v)| {
        let value = utf16z(v);
        version_block(k, &value, (value.len() / 2) as u16, true, &[])
    })
    .collect();
    let table = version_block("040904B0", &[], 0, true, &strings);
    let string_info = version_block("StringFileInfo", &[], 0, true, &[table]);
    let translation = version_block("Translation", &[0x09, 0x04, 0xB0, 0x04], 4, false, &[]);
    let var_info = version_block("VarFileInfo", &[], 0, true, &[translation]);
    version_block(
        "VS_VERSION_INFO",
        &fixed,
        52,
        false,
        &[string_info, var_info],
    )
}

/// The notices are half a megabyte of text, a tenth of that packed.
fn pack_licenses() {
    use std::io::Write;
    const NOTICES: &str = "../THIRD-PARTY-LICENSES.txt";
    println!("cargo:rerun-if-changed={NOTICES}");
    let text = std::fs::read(NOTICES).expect("THIRD-PARTY-LICENSES.txt missing");
    let out = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR")).join("licenses.gz");
    let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::best());
    gz.write_all(&text).expect("pack licenses");
    std::fs::write(&out, gz.finish().expect("pack licenses")).expect("write licenses.gz");
}

fn main() {
    // Fonts and images go inside the exe, so it runs without a ui folder.
    let config = CompilerConfiguration::new().embed_resources(EmbedResourcesKind::EmbedFiles);
    slint_build::compile_with_config("ui/main.slint", config).expect("slint compile failed");

    pack_licenses();

    println!("cargo:rerun-if-changed=assets/icon.ico");
    println!("cargo:rerun-if-changed=assets/icon-light.ico");
    let target_msvc = std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc");
    if target_msvc {
        let dark = std::fs::read("assets/icon.ico").expect("assets/icon.ico missing");
        let light = std::fs::read("assets/icon-light.ico").expect("assets/icon-light.ico missing");
        let out = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR")).join("icon.res");
        std::fs::write(
            &out,
            icon_res(
                &[(1, &dark), (2, &light)],
                &version_info(&std::env::var("CARGO_PKG_VERSION").unwrap_or_default()),
            ),
        )
        .expect("write icon.res");
        println!("cargo:rustc-link-arg-bins={}", out.display());
    }
}
