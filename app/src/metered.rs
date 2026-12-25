//! Whether the network in use is metered, and what to do then.

/// The "on metered networks" setting.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Action {
    #[default]
    Nothing,
    Pause,
    Reduce,
}

impl Action {
    pub fn from_key(key: &str) -> Self {
        match key {
            "pause" => Self::Pause,
            "reduce" => Self::Reduce,
            _ => Self::Nothing,
        }
    }

    pub fn as_key(self) -> &'static str {
        match self {
            Self::Nothing => "",
            Self::Pause => "pause",
            Self::Reduce => "reduce",
        }
    }
}

static REDUCE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Hold the limits to the Reduced ones while a metered network is in use.
pub fn set_reducing(on: bool) {
    REDUCE.store(on, std::sync::atomic::Ordering::SeqCst);
}

pub fn reducing() -> bool {
    REDUCE.load(std::sync::atomic::Ordering::SeqCst)
}

/// The lower of two KiB/s limits for each direction; 0 means no limit.
pub fn lower(caps: (u32, u32), reduced: (u32, u32)) -> (u32, u32) {
    let low = |a: u32, b: u32| match (a, b) {
        (0, other) | (other, 0) => other,
        (a, b) => a.min(b),
    };
    (low(caps.0, reduced.0), low(caps.1, reduced.1))
}

/// Ask the system. `None` when it cannot say.
#[cfg(windows)]
pub fn is_metered() -> Option<bool> {
    use windows_sys::Win32::System::LibraryLoader::{GetProcAddress, LoadLibraryA};
    #[repr(C)]
    struct Hint {
        level: i32,
        cost: i32,
        approaching_limit: u8,
        over_limit: u8,
        roaming: u8,
    }
    type GetHint = unsafe extern "system" fn(*mut Hint) -> u32;
    // Looked up by name: Windows 10 before version 2004 lacks it.
    // SAFETY: the names are NUL-terminated, and the signature and layout are
    // those of GetNetworkConnectivityHint.
    unsafe {
        let library = LoadLibraryA(c"iphlpapi.dll".as_ptr().cast());
        if library.is_null() {
            return None;
        }
        let found = GetProcAddress(library, c"GetNetworkConnectivityHint".as_ptr().cast())?;
        let get: GetHint = std::mem::transmute(found);
        let mut hint: Hint = std::mem::zeroed();
        if get(&mut hint) != 0 {
            return None;
        }
        // 2 is a fixed data plan, 3 pays per use; 0 is unknown.
        match hint.cost {
            0 => None,
            cost => Some(cost >= 2 || hint.roaming != 0 || hint.over_limit != 0),
        }
    }
}

/// NetworkManager's answer for the whole system.
#[cfg(target_os = "linux")]
pub fn is_metered() -> Option<bool> {
    let output = std::process::Command::new("busctl")
        .args([
            "--system",
            "get-property",
            "org.freedesktop.NetworkManager",
            "/org/freedesktop/NetworkManager",
            "org.freedesktop.NetworkManager",
            "Metered",
        ])
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| parse_nm(&String::from_utf8_lossy(&output.stdout)))?
}

#[cfg(not(any(windows, target_os = "linux")))]
pub fn is_metered() -> Option<bool> {
    None
}

/// `u <n>`: 1 yes, 2 no, 3 guessed yes, 4 guessed no, 0 unknown.
pub fn parse_nm(reply: &str) -> Option<bool> {
    match reply.split_whitespace().nth(1)? {
        "1" | "3" => Some(true),
        "2" | "4" => Some(false),
        _ => None,
    }
}

/// Whether this system can tell at all.
pub const SUPPORTED: bool = cfg!(any(windows, target_os = "linux"));
