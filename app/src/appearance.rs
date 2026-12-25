//! Accent colours and the desktop's light or dark preference.

/// One accent choice. Colours are `0xRRGGBB`. Text placed on `base`, `hover`
/// and `pressed` is always dark, so those stay light; `text_*` is the accent
/// used as text on the plain and selected surfaces.
pub struct Accent {
    pub key: &'static str,
    pub base: u32,
    pub hover: u32,
    pub pressed: u32,
    pub text_light: u32,
    pub text_dark: u32,
    pub selected_light: u32,
    pub selected_dark: u32,
}

#[rustfmt::skip]
pub const ACCENTS: [Accent; 5] = [
    Accent { key: "pink", base: 0xf0829c, hover: 0xea6b89, pressed: 0xe25579, text_light: 0x9c2a48, text_dark: 0xf6a5b8, selected_light: 0xf6dde1, selected_dark: 0x3a2b35 },
    Accent { key: "blue", base: 0x7cb0f5, hover: 0x68a0ee, pressed: 0x5591e6, text_light: 0x1d5299, text_dark: 0xa9ccfa, selected_light: 0xdbe7f8, selected_dark: 0x27344a },
    Accent { key: "green", base: 0x6fcf97, hover: 0x5cc288, pressed: 0x4bb378, text_light: 0x1d6a3e, text_dark: 0x9fe2bb, selected_light: 0xdbf0e3, selected_dark: 0x24392f },
    Accent { key: "orange", base: 0xf5a462, hover: 0xee9550, pressed: 0xe68640, text_light: 0x8a4207, text_dark: 0xfac293, selected_light: 0xf8e6d6, selected_dark: 0x423226 },
    Accent { key: "violet", base: 0xb59cf5, hover: 0xa98df0, pressed: 0x9c7ee9, text_light: 0x5a3aa8, text_dark: 0xcdbcfa, selected_light: 0xe8e1f8, selected_dark: 0x332c4a },
];

pub const DEFAULT_ACCENT: &str = "pink";

/// The accent saved as `key`; pink for anything unknown.
pub fn accent(key: &str) -> &'static Accent {
    ACCENTS.iter().find(|a| a.key == key).unwrap_or(&ACCENTS[0])
}

/// Whether the desktop asks for dark apps. `None` when it does not say.
/// On Linux and macOS this runs a helper program.
#[cfg(windows)]
pub fn system_dark() -> Option<bool> {
    crate::winreg::apps_use_light_theme().map(|light| !light)
}

#[cfg(target_os = "macos")]
pub fn system_dark() -> Option<bool> {
    // The value only exists in dark mode.
    let out = std::process::Command::new("defaults")
        .args(["read", "-g", "AppleInterfaceStyle"])
        .output()
        .ok()?;
    Some(out.status.success() && String::from_utf8_lossy(&out.stdout).contains("Dark"))
}

#[cfg(all(unix, not(target_os = "macos")))]
pub fn system_dark() -> Option<bool> {
    let run = |program: &str, args: &[&str]| {
        let out = std::process::Command::new(program)
            .args(args)
            .output()
            .ok()?;
        out.status
            .success()
            .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
    };
    run(
        "gdbus",
        &[
            "call",
            "--session",
            "--timeout",
            "1",
            "--dest",
            "org.freedesktop.portal.Desktop",
            "--object-path",
            "/org/freedesktop/portal/desktop",
            "--method",
            "org.freedesktop.portal.Settings.Read",
            "org.freedesktop.appearance",
            "color-scheme",
        ],
    )
    .and_then(|text| portal_dark(&text))
    .or_else(|| {
        run(
            "gsettings",
            &["get", "org.gnome.desktop.interface", "color-scheme"],
        )
        .map(|text| text.contains("dark"))
    })
}

/// The portal answers `(<<uint32 N>>,)`: 1 dark, 2 light, 0 no preference.
pub fn portal_dark(text: &str) -> Option<bool> {
    let number = text.split("uint32 ").nth(1)?;
    match number.chars().next()? {
        '1' => Some(true),
        '2' => Some(false),
        _ => None,
    }
}
