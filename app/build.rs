use slint_build::{CompilerConfiguration, EmbedResourcesKind};
use std::path::PathBuf;

/// Turns `assets/icon.ico` into a Windows `.res` (icon group id 1) so the exe
/// shows the logo in Explorer and the taskbar, and the tray can load it by id.
/// Hand-rolled so no resource-compiler crate is needed.
fn icon_res(icos: &[(u16, &[u8])]) -> Vec<u8> {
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
    res
}

fn main() {
    // Fonts and images go inside the exe, so it runs without a ui folder.
    let config = CompilerConfiguration::new().embed_resources(EmbedResourcesKind::EmbedFiles);
    slint_build::compile_with_config("ui/main.slint", config).expect("slint compile failed");

    println!("cargo:rerun-if-changed=assets/icon.ico");
    println!("cargo:rerun-if-changed=assets/icon-light.ico");
    let target_msvc = std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc");
    if target_msvc {
        let dark = std::fs::read("assets/icon.ico").expect("assets/icon.ico missing");
        let light = std::fs::read("assets/icon-light.ico").expect("assets/icon-light.ico missing");
        let out = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR")).join("icon.res");
        std::fs::write(&out, icon_res(&[(1, &dark), (2, &light)])).expect("write icon.res");
        println!("cargo:rustc-link-arg-bins={}", out.display());
    }
}
