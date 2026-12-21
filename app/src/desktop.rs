//! Per-user login startup and Linux desktop integration.
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

fn home() -> io::Result<PathBuf> {
    std::env::home_dir()
        .filter(|p| p.is_absolute())
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Home directory unavailable"))
}

#[cfg(target_os = "linux")]
fn xdg(var: &str, fallback: &str) -> io::Result<PathBuf> {
    match std::env::var_os(var)
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
    {
        Some(dir) => Ok(dir),
        None => Ok(home()?.join(fallback)),
    }
}

pub fn data_root() -> io::Result<PathBuf> {
    #[cfg(target_os = "linux")]
    return xdg("XDG_DATA_HOME", ".local/share");
    #[cfg(target_os = "macos")]
    return Ok(home()?.join("Library/Application Support"));
}

fn install(dir: &Path, name: &str, content: &str) -> io::Result<()> {
    use std::io::Write;
    fs::create_dir_all(dir)?;
    let tmp = dir.join(format!(".{name}.{}.tmp", std::process::id()));
    let mut file = fs::File::create_new(&tmp)?;
    let result = file
        .write_all(content.as_bytes())
        .and_then(|_| fs::rename(&tmp, dir.join(name)));
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

pub fn set_autostart(enable: bool, exe: &Path) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    let (dir, name) = (
        xdg("XDG_CONFIG_HOME", ".config")?.join("autostart"),
        "pixeltorrent.desktop",
    );
    #[cfg(target_os = "macos")]
    let (dir, name) = (
        home()?.join("Library/LaunchAgents"),
        "com.pixeltorrent.app.plist",
    );
    if !enable {
        return match fs::remove_file(dir.join(name)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result,
        };
    }
    #[cfg(target_os = "linux")]
    let content = desktop_entry(exe, true)?;
    #[cfg(target_os = "macos")]
    let content = macos_launch_agent(exe);
    install(&dir, name, &content)
}

#[cfg(target_os = "linux")]
pub fn register_handlers(exe: &Path) -> io::Result<()> {
    let dir = data_root()?.join("applications");
    let name = "pixeltorrent.desktop";
    install(&dir, name, &desktop_entry(exe, false)?)?;
    let status = std::process::Command::new("xdg-mime")
        .args([
            "default",
            name,
            "application/x-bittorrent",
            "x-scheme-handler/magnet",
        ])
        .status()?;
    if !status.success() {
        return Err(io::Error::other(format!("xdg-mime exited with {status}")));
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn desktop_entry(exe: &Path, startup: bool) -> io::Result<String> {
    let path = exe.to_str().filter(|s| !s.contains('=')).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::InvalidInput,
            "Invalid desktop executable path",
        )
    })?;
    let args = if startup { "--minimized" } else { "%U" };
    let types = if startup {
        ""
    } else {
        "MimeType=application/x-bittorrent;x-scheme-handler/magnet;\n"
    };
    Ok(format!("[Desktop Entry]\nType=Application\nName=PixelTorrent\nExec={} {args}\nTerminal=false\n{types}", exec_arg(path)))
}

#[cfg(target_os = "linux")]
fn exec_arg(raw: &str) -> String {
    let mut quoted = String::with_capacity(raw.len() + 2);
    quoted.push('"');
    for ch in raw.chars() {
        match ch {
            '%' => quoted.push_str("%%"),
            '"' | '`' | '$' | '\\' => {
                quoted.push('\\');
                quoted.push(ch);
            }
            _ => quoted.push(ch),
        }
    }
    quoted.push('"');
    // The Desktop Entry string parser runs before the Exec quote parser.
    desktop_string(&quoted)
}

#[cfg(target_os = "linux")]
fn desktop_string(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            _ => out.push(ch),
        }
    }
    out
}

#[cfg(any(target_os = "macos", test))]
const MACOS_AGENT_LABEL: &str = "com.pixeltorrent.app";

#[cfg(any(target_os = "macos", test))]
fn xml_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for ch in text.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            _ => out.push(ch),
        }
    }
    out
}

#[cfg(any(target_os = "macos", test))]
fn macos_launch_agent(exe: &Path) -> String {
    let exe = xml_escape(&exe.to_string_lossy());
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
         <!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n\
         <plist version=\"1.0\">\n\
         <dict>\n\
         \x20   <key>Label</key>\n\
         \x20   <string>{MACOS_AGENT_LABEL}</string>\n\
         \x20   <key>ProgramArguments</key>\n\
         \x20   <array>\n\
         \x20       <string>{exe}</string>\n\
         \x20       <string>--minimized</string>\n\
         \x20   </array>\n\
         \x20   <key>RunAtLoad</key>\n\
         \x20   <true/>\n\
         \x20   <key>KeepAlive</key>\n\
         \x20   <false/>\n\
         \x20   <key>LimitLoadToSessionType</key>\n\
         \x20   <string>Aqua</string>\n\
         </dict>\n\
         </plist>\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(target_os = "linux")]
    #[test]
    fn desktop_entries_quote_the_path_and_separate_startup_from_handlers() {
        let exe = Path::new("/opt/My Torrents/PixelTorrent");
        let entry = desktop_entry(exe, false).unwrap();
        assert!(entry.contains(r#"Exec="/opt/My Torrents/PixelTorrent" %U"#));
        assert!(entry.contains("MimeType=application/x-bittorrent;x-scheme-handler/magnet;"));
        let startup = desktop_entry(exe, true).unwrap();
        assert!(startup.contains("--minimized"));
        assert!(!startup.contains("MimeType"));
        assert_eq!(exec_arg("/tmp/$a%b"), r#""/tmp/\\$a%%b""#);
    }

    #[test]
    fn macos_launch_agent_escapes_xml_and_starts_minimized() {
        let exe = Path::new("/Applications/My & <Torrents>/\"PixelTorrent\"");
        let plist = macos_launch_agent(exe);
        assert!(plist.contains("<key>Label</key>\n    <string>com.pixeltorrent.app</string>"));
        assert!(plist.contains(
            "<string>/Applications/My &amp; &lt;Torrents&gt;/&quot;PixelTorrent&quot;</string>"
        ));
        assert!(plist.contains("<string>--minimized</string>"));
        assert!(plist.contains("<key>RunAtLoad</key>\n    <true/>"));
        assert!(plist.contains("<key>LimitLoadToSessionType</key>\n    <string>Aqua</string>"));
    }
}
