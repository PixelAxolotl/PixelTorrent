//! Progress on the Windows taskbar button.

use crate::engine::{Job, JobState};

/// What the taskbar button shows; the fraction is 0 to 1.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Progress {
    Hidden,
    /// Sizes are not known yet.
    Busy,
    Running(f32),
    Paused(f32),
    Failed(f32),
}

fn fraction(jobs: &[&Job]) -> Option<f32> {
    let size: f64 = jobs.iter().map(|j| j.size_bytes as f64).sum();
    let done: f64 = jobs
        .iter()
        .map(|j| j.size_bytes as f64 * f64::from(j.progress) / 100.0)
        .sum();
    (size > 0.0).then(|| (done / size).clamp(0.0, 1.0) as f32)
}

/// All running downloads together; with none running, the failed ones (red),
/// else the paused ones (yellow). Finished torrents are left out.
pub fn progress(jobs: &[Job]) -> Progress {
    let unfinished = |states: &[JobState]| -> Vec<&Job> {
        jobs.iter()
            .filter(|j| states.contains(&j.state) && j.progress < 100.0)
            .collect()
    };
    let running = unfinished(&[JobState::Active, JobState::Checking]);
    if !running.is_empty() {
        return fraction(&running).map_or(Progress::Busy, Progress::Running);
    }
    let failed = unfinished(&[JobState::Error]);
    if !failed.is_empty() {
        // A full red bar when there is nothing to measure.
        let part = fraction(&failed).filter(|f| *f > 0.0).unwrap_or(1.0);
        return Progress::Failed(part);
    }
    let paused = unfinished(&[JobState::Paused]);
    match fraction(&paused) {
        Some(part) => Progress::Paused(part),
        None => Progress::Hidden,
    }
}

/// Show `progress` on the button of the window `hwnd`. Call on its thread.
#[cfg(windows)]
pub fn show(hwnd: isize, progress: Progress) {
    use windows::Win32::Foundation::HWND;
    use windows::Win32::System::Com::{CoCreateInstance, CLSCTX_INPROC_SERVER};
    use windows::Win32::UI::Shell::{
        ITaskbarList3, TaskbarList, TBPF_ERROR, TBPF_INDETERMINATE, TBPF_NOPROGRESS, TBPF_NORMAL,
        TBPF_PAUSED,
    };

    thread_local! {
        static LIST: std::cell::OnceCell<Option<ITaskbarList3>> = const { std::cell::OnceCell::new() };
    }
    let (state, part) = match progress {
        Progress::Hidden => (TBPF_NOPROGRESS, None),
        Progress::Busy => (TBPF_INDETERMINATE, None),
        Progress::Running(f) => (TBPF_NORMAL, Some(f)),
        Progress::Paused(f) => (TBPF_PAUSED, Some(f)),
        Progress::Failed(f) => (TBPF_ERROR, Some(f)),
    };
    LIST.with(|cell| {
        let list = cell.get_or_init(|| {
            // SAFETY: the UI thread has COM set up by the window library.
            unsafe {
                let list: ITaskbarList3 =
                    CoCreateInstance(&TaskbarList, None, CLSCTX_INPROC_SERVER).ok()?;
                list.HrInit().ok()?;
                Some(list)
            }
        });
        let Some(list) = list else { return };
        let window = HWND(hwnd as *mut _);
        // SAFETY: a window of this thread; a stale one only gives an error.
        unsafe {
            if let Some(f) = part {
                let _ = list.SetProgressValue(window, (f * 1000.0) as u64, 1000);
            }
            let _ = list.SetProgressState(window, state);
        }
    });
}
