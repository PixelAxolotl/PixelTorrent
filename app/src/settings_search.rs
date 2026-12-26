//! What the search box on the Settings screen looks through.
//!
//! Each entry names a `FindMark` in `ui/main.slint`: choosing a result scrolls
//! to that mark and highlights it. `tests/settings_search.rs` keeps the two in step.

/// One setting that can be found.
pub struct Setting {
    /// The `FindMark` key in the UI.
    pub key: &'static str,
    /// The `settings-section` value it sits in.
    pub section: i32,
    pub title: &'static str,
    /// Other words people might type for it.
    pub words: &'static str,
    pub needs: Needs,
}

/// A control the screen only has on some desktops.
#[derive(Clone, Copy, PartialEq)]
pub enum Needs {
    Nothing,
    Tray,
    Registration,
}

/// What this desktop can show.
#[derive(Clone, Copy)]
pub struct Desktop {
    pub tray: bool,
    pub registration: bool,
}

const fn entry(
    key: &'static str,
    section: i32,
    title: &'static str,
    words: &'static str,
) -> Setting {
    Setting {
        key,
        section,
        title,
        words,
        needs: Needs::Nothing,
    }
}

#[rustfmt::skip]
pub const SETTINGS: &[Setting] = &[
    entry("save-path", 0, "Default save path", "folder directory location where downloads go"),
    entry("content-layout", 0, "Default content layout", "subfolder folders"),
    entry("start-paused", 0, "Start new downloads paused", "add stopped"),
    entry("max-active", 0, "Downloads at the same time", "maximum active queue limit"),
    entry("skip-samples", 0, "Skip samples", "files exclude preset selection preview"),
    entry("skip-extras", 0, "Skip extras", "files exclude preset selection featurettes trailers ncop"),
    entry("skip-types", 0, "Skip other file types", "exclude extensions nfo txt preset"),
    entry("locate-files", 7, "Bring back a removed torrent", "restore locate files deleted"),
    entry("qbittorrent", 7, "Import from qBittorrent", "migrate move torrents"),
    entry("poll-secs", 4, "How often feeds are checked", "rss refresh interval seconds poll"),
    entry("down-cap", 2, "Download speed limit", "bandwidth throttle kib"),
    entry("up-cap", 2, "Upload speed limit", "bandwidth throttle kib"),
    entry("alt-down-cap", 2, "Reduced mode download limit", "temporary for a while alternative speed throttle"),
    entry("alt-up-cap", 2, "Reduced mode upload limit", "alternative speed throttle"),
    entry("metered", 2, "On a metered network", "mobile hotspot data plan pause reduce"),
    entry("share-ratio", 5, "Stop seeding at ratio", "share goal upload"),
    entry("seed-time", 5, "Stop seeding after a time", "minutes goal duration"),
    entry("seed-remove", 5, "Remove the torrent when a seeding goal is met", "ratio delete finished"),
    entry("theme", 6, "System, light or dark theme", "appearance colour color mode night windows"),
    entry("accent", 6, "Accent color", "appearance colour highlight pink theme"),
    entry("keep-awake", 13, "Keep the computer awake while downloading", "prevent sleep power standby"),
    entry("when-done", 13, "When downloads finish", "shutdown shut down sleep hibernate quit exit power"),
    entry("notify-done", 13, "Tell me when a download finishes", "notification toast alert complete"),
    entry("notify-fail", 13, "Tell me when a download fails", "notification toast alert error"),
    entry("warn-programs", 13, "Warn me about program files", "exe msi virus safety suspicious security"),
    entry("copied-magnets", 13, "Offer to add magnet links I copy", "clipboard paste detect"),
    Setting { needs: Needs::Tray, ..entry("to-tray", 13, "Keep running in the tray", "close window background minimize") },
    entry("autostart", 13, "Start when I log in", "startup boot autostart login windows"),
    entry("disk-guard", 13, "Pause when the drive is nearly full", "disk space storage low"),
    entry("disk-min", 13, "Free space to keep", "disk storage megabytes mb"),
    entry("stall-minutes", 13, "Flag stalled downloads after", "stuck no progress minutes"),
    entry("smart-queue", 13, "Let waiting torrents use a stalled slot", "smart queue stuck priority"),
    entry("blocklist-recommended", 13, "Use the recommended blocklist", "block bad addresses ip"),
    entry("blocklist-auto", 13, "Refresh the blocklist automatically", "update ip"),
    entry("blocklist-days", 13, "Days between blocklist refreshes", "update interval"),
    Setting { needs: Needs::Registration, ..entry("default-handler", 13, "Open magnet links and .torrent files", "default app register association") },
    entry("updates", 13, "Check for a newer version", "update upgrade github"),
    entry("backup", 13, "Back up or restore", "backup export import save settings"),
    entry("portable", 13, "Portable mode", "usb stick folder beside program data"),
    entry("licenses", 13, "Licenses and source code", "about license gpl open source credits notices version"),
    entry("app-lock", 14, "App lock", "pin password privacy security"),
    entry("statistics", 8, "Statistics", "totals downloaded uploaded ratio free disk"),
    entry("watch-folder", 9, "Watch folder", "add torrent files automatically"),
    entry("move-finished", 9, "Move finished downloads", "completed folder"),
    entry("run-command", 9, "Run a command when a download finishes", "script program"),
    entry("tidy-library", 9, "Tidy library", "episodes season rename plex jellyfin media copy link hardlink"),
    entry("speed-schedule", 10, "Speed schedule", "time of day night limits windows"),
    entry("speed-groups", 10, "Speed groups", "shared limit budget"),
    entry("sequential", 11, "Download sequentially", "order streaming play while downloading"),
    entry("super-seed", 11, "Super-seed", "initial seeding"),
    entry("web-seeds", 11, "Download from web seeds", "http server bep 19"),
    entry("encryption", 11, "Connection encryption", "encrypt privacy protocol isp"),
    entry("peer-profile", 11, "Peer profile", "preset connections performance"),
    entry("create-torrent", 12, "Create a torrent", "make share new"),
    entry("piece-size", 12, "Piece size of a new torrent", "create chunk"),
    entry("private-torrent", 12, "Make a private torrent", "create dht peer exchange"),
    entry("torrent-format", 12, "Format of a new torrent", "create v1 v2 hybrid bittorrent"),
    entry("listen", 1, "Let other people connect to you", "incoming connections listen"),
    entry("listen-port", 1, "Incoming port", "listen firewall"),
    entry("upnp", 1, "Open the port with UPnP", "router port forwarding"),
    entry("natpmp", 1, "Open the port with NAT-PMP", "router port forwarding"),
    entry("ipv4-only", 1, "Use IPv4 only", "ipv6 network"),
    entry("utp", 1, "Use the uTP protocol", "udp"),
    entry("proxy", 1, "Proxy", "socks5 http privacy"),
    entry("proxy-all", 1, "Send all traffic through the proxy", "privacy leak"),
    entry("vpn-only", 1, "Only download while my VPN is connected", "kill switch privacy mullvad"),
    entry("vpn-adapter", 1, "VPN connection", "adapter interface network"),
    entry("vpn-feeds", 1, "Pause feed checks without the VPN", "rss privacy"),
    entry("per-torrent-cap", 1, "Connections per torrent", "peers maximum limit"),
    entry("total-cap", 1, "Connections in total", "peers maximum limit"),
    entry("dht", 1, "Find peers without a tracker (DHT)", "discovery"),
    entry("lsd", 1, "Find peers on your own network", "local lan discovery lsd"),
    entry("ignore-trackers", 1, "Ignore trackers on new downloads", "disable"),
    entry("tracker-interval", 1, "How often trackers are asked again", "announce interval seconds"),
    entry("tracker-list", 1, "Extra tracker list", "trackers url web address"),
    entry("blocklist-on", 1, "Block addresses from a blocklist", "ip filter"),
    entry("blocklist-file", 1, "Blocklist file", "ip filter path"),
    entry("blocklist-url", 1, "Blocklist web address", "ip filter url link"),
    entry("geoip", 1, "Show which country peers are in", "geoip flag location"),
    entry("geoip-db", 1, "Own database file", "geoip mmdb maxmind country db-ip"),
];

/// The name of a settings section, as the side list shows it.
pub fn section_name(section: i32) -> &'static str {
    match section {
        0 => "Downloads",
        1 => "Advanced",
        2 => "Speed",
        4 => "Feeds",
        5 => "Seeding",
        6 => "Appearance",
        7 => "Import",
        8 => "Statistics",
        9 => "Automation",
        10 => "Schedule",
        11 => "Transfers",
        12 => "Create torrent",
        13 => "Background",
        14 => "App lock",
        _ => "",
    }
}

/// Settings matching every word of `query`, ignoring case. Those matching by
/// title come first; otherwise the order of the page is kept.
pub fn search(query: &str, desktop: Desktop) -> Vec<&'static Setting> {
    let query = query.to_lowercase();
    let terms: Vec<&str> = query.split_whitespace().collect();
    if terms.is_empty() {
        return Vec::new();
    }
    let has_all = |text: &str| terms.iter().all(|term| text.contains(term));
    let mut found: Vec<(bool, &Setting)> = SETTINGS
        .iter()
        .filter(|s| match s.needs {
            Needs::Nothing => true,
            Needs::Tray => desktop.tray,
            Needs::Registration => desktop.registration,
        })
        .filter_map(|s| {
            let title = s.title.to_lowercase();
            let all = format!(
                "{title} {} {}",
                s.words,
                section_name(s.section).to_lowercase()
            );
            has_all(&all).then(|| (!has_all(&title), s))
        })
        .collect();
    found.sort_by_key(|(by_other_words, _)| *by_other_words);
    found.into_iter().map(|(_, s)| s).collect()
}
