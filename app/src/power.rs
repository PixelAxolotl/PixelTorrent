//! Keeping the computer awake while downloading, and what to do when the
//! downloads are finished.

use crate::engine::{Job, JobState};
use std::collections::HashMap;

/// Seconds the user has to cancel before an action runs.
pub const COUNTDOWN_SECS: u64 = 60;

/// What to do when the last download finishes. Never saved: it has to be
/// chosen again after PixelTorrent restarts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AfterAction {
    #[default]
    Nothing,
    Quit,
    Sleep,
    Hibernate,
    Shutdown,
}

impl AfterAction {
    const ALL: [AfterAction; 5] = [
        Self::Nothing,
        Self::Quit,
        Self::Sleep,
        Self::Hibernate,
        Self::Shutdown,
    ];

    pub fn key(self) -> &'static str {
        match self {
            Self::Nothing => "none",
            Self::Quit => "quit",
            Self::Sleep => "sleep",
            Self::Hibernate => "hibernate",
            Self::Shutdown => "shutdown",
        }
    }

    /// `Nothing` for an unknown key.
    pub fn from_key(key: &str) -> Self {
        Self::ALL
            .into_iter()
            .find(|a| a.key() == key)
            .unwrap_or_default()
    }

    /// The countdown line.
    pub fn countdown_text(self, secs: u64) -> String {
        let what = match self {
            Self::Nothing => return String::new(),
            Self::Quit => "PixelTorrent closes",
            Self::Sleep => "The computer goes to sleep",
            Self::Hibernate => "The computer hibernates",
            Self::Shutdown => "The computer shuts down",
        };
        format!("Downloads finished. {what} in {secs} s.")
    }

    /// The program that does it. `None` for actions the app does itself or
    /// this system cannot do.
    pub fn command(self) -> Option<(&'static str, &'static [&'static str])> {
        #[cfg(windows)]
        match self {
            // SetSuspendState through .NET, which asks for the needed right.
            Self::Sleep => Some((
                "powershell.exe",
                &[
                    "-NoProfile",
                    "-NonInteractive",
                    "-Command",
                    "Add-Type -AssemblyName System.Windows.Forms; [void][System.Windows.Forms.Application]::SetSuspendState('Suspend', $false, $false)",
                ],
            )),
            Self::Hibernate => Some(("shutdown.exe", &["/h"])),
            // No /f: a program with unsaved work can still hold it up.
            Self::Shutdown => Some(("shutdown.exe", &["/s", "/t", "0"])),
            Self::Nothing | Self::Quit => None,
        }
        #[cfg(target_os = "macos")]
        match self {
            Self::Sleep => Some(("pmset", &["sleepnow"])),
            Self::Shutdown => Some((
                "osascript",
                &["-e", "tell application \"System Events\" to shut down"],
            )),
            Self::Nothing | Self::Quit | Self::Hibernate => None,
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        match self {
            Self::Sleep => Some(("systemctl", &["suspend"])),
            Self::Hibernate => Some(("systemctl", &["hibernate"])),
            Self::Shutdown => Some(("systemctl", &["poweroff"])),
            Self::Nothing | Self::Quit => None,
        }
    }

    /// Run the system command and wait for it. Call off the UI thread.
    pub fn run(self) -> Result<(), String> {
        let Some((program, args)) = self.command() else {
            return Err("this computer cannot do that".to_owned());
        };
        let mut cmd = std::process::Command::new(program);
        cmd.args(args);
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let status = cmd.status().map_err(|e| format!("{program}: {e}"))?;
        match status.success() {
            true => Ok(()),
            false => Err(format!("{program} ended with {status}")),
        }
    }
}

/// Still has downloading to do by itself.
fn pending(job: &Job) -> bool {
    matches!(
        job.state,
        JobState::Queued | JobState::Active | JobState::Checking
    ) || job.waits_for_vpn()
}

pub fn downloading(jobs: &[Job]) -> bool {
    jobs.iter()
        .any(|j| matches!(j.state, JobState::Active | JobState::Checking) && j.progress < 100.0)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QueueState {
    /// Something is still to be downloaded.
    Busy,
    /// The last download just finished.
    Finished,
    Idle,
}

/// Follows the queue from the moment an action is chosen.
#[derive(Debug, Default)]
pub struct QueueWatch {
    /// Unfinished jobs of the last look; true once seen below 100%.
    waiting: HashMap<String, bool>,
    completed: bool,
}

impl QueueWatch {
    /// `Finished` once, when nothing is waiting any more, at least one download
    /// completed, and the last ones ended by finishing or failing. Pausing or
    /// removing the rest does not count. Seeding does not hold it up.
    pub fn observe(&mut self, jobs: &[Job]) -> QueueState {
        let now: HashMap<String, bool> = jobs
            .iter()
            .filter(|j| pending(j))
            .map(|j| {
                let seen = self.waiting.get(&j.id).copied().unwrap_or(false);
                (j.id.clone(), seen || j.progress < 100.0)
            })
            .collect();
        let was_waiting = !self.waiting.is_empty();
        let mut stopped_by_hand = false;
        for (id, incomplete) in &self.waiting {
            if now.contains_key(id) {
                continue;
            }
            match jobs.iter().find(|j| &j.id == id) {
                Some(j) if j.is_finished() => self.completed |= *incomplete,
                Some(j) if j.state == JobState::Error => {}
                _ => stopped_by_hand = true,
            }
        }
        self.waiting = now;
        if !self.waiting.is_empty() {
            QueueState::Busy
        } else if was_waiting && std::mem::take(&mut self.completed) && !stopped_by_hand {
            QueueState::Finished
        } else {
            QueueState::Idle
        }
    }
}

/// Holds off the system's idle sleep while asked to. Use from one thread:
/// on Windows the request belongs to the thread that made it.
#[derive(Default)]
pub struct KeepAwake {
    #[cfg(windows)]
    on: bool,
    #[cfg(unix)]
    child: Option<std::process::Child>,
    #[cfg(unix)]
    failed: bool,
}

impl KeepAwake {
    #[cfg(windows)]
    pub fn set(&mut self, on: bool) {
        use windows_sys::Win32::System::Power::{
            SetThreadExecutionState, ES_CONTINUOUS, ES_SYSTEM_REQUIRED,
        };
        if on == self.on {
            return;
        }
        let flags = match on {
            true => ES_CONTINUOUS | ES_SYSTEM_REQUIRED,
            false => ES_CONTINUOUS,
        };
        // SAFETY: takes flags only.
        if unsafe { SetThreadExecutionState(flags) } == 0 {
            log::warn!("could not change the keep-awake request");
        }
        self.on = on;
    }

    /// A helper holds the request and ends with this process, however it ends.
    #[cfg(unix)]
    pub fn set(&mut self, on: bool) {
        use std::os::unix::process::CommandExt;
        // A helper that could not hold the request ends at once: say so, and
        // do not start another until the next download.
        let ended = self
            .child
            .as_mut()
            .and_then(|c| c.try_wait().ok().flatten());
        if let Some(status) = ended.filter(|_| !self.failed) {
            log::warn!("cannot keep the computer awake: the helper ended with {status}");
            self.failed = true;
        }
        match (on, self.child.is_some()) {
            (true, false) => {
                let me = std::process::id().to_string();
                let mut cmd;
                if cfg!(target_os = "macos") {
                    cmd = std::process::Command::new("caffeinate");
                    cmd.args(["-i", "-w", &me]);
                } else {
                    cmd = std::process::Command::new("systemd-inhibit");
                    cmd.args([
                        "--what=sleep:idle",
                        "--who=PixelTorrent",
                        "--why=Downloading",
                        "tail",
                        &format!("--pid={me}"),
                        "-f",
                        "/dev/null",
                    ]);
                }
                match cmd.process_group(0).spawn() {
                    Ok(child) => self.child = Some(child),
                    Err(e) => log::warn!("cannot keep the computer awake: {e}"),
                }
            }
            (false, true) => {
                if let Some(mut child) = self.child.take() {
                    if !std::mem::take(&mut self.failed) {
                        // The whole group: the helper has a child of its own.
                        // SAFETY: the group made above, not yet waited for.
                        unsafe { libc::kill(-(child.id() as libc::pid_t), libc::SIGTERM) };
                        let _ = child.wait();
                    }
                }
            }
            _ => {}
        }
    }
}

impl Drop for KeepAwake {
    fn drop(&mut self) {
        self.set(false);
    }
}
