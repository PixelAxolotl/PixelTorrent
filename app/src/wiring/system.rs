//! Appearance, taskbar progress and what happens when downloads finish.

use crate::*;
use pixeltorrent::appearance;
use pixeltorrent::power::{AfterAction, COUNTDOWN_SECS};

/// The theme the next window opens with.
#[cfg(windows)]
static DARK: AtomicBool = AtomicBool::new(false);

thread_local! {
    static COUNTDOWN: slint::Timer = slint::Timer::default();
}

pub fn wire(window: &Main, shared: &Arc<Shared>) {
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_set_theme_system(move || {
            let Some(w) = weak.upgrade() else { return };
            let prefs = {
                let mut view = lock_view(&shared);
                view.prefs.follow_system_theme = true;
                if let Some(dark) = appearance::system_dark() {
                    view.prefs.dark_theme = dark;
                }
                view.prefs.clone()
            };
            apply_appearance(&w, &shared);
            persist_prefs(&shared, &w, &prefs);
        });
    }
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_set_accent(move |key| {
            let Some(w) = weak.upgrade() else { return };
            let prefs = {
                let mut view = lock_view(&shared);
                view.prefs.accent = appearance::accent(&key).key.to_owned();
                view.prefs.clone()
            };
            apply_appearance(&w, &shared);
            persist_prefs(&shared, &w, &prefs);
        });
    }
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_set_when_done(move |key| {
            let Some(w) = weak.upgrade() else { return };
            arm(&w, &shared, AfterAction::from_key(&key));
        });
    }
    {
        let weak = window.as_weak();
        let shared = shared.clone();
        window.on_cancel_countdown(move || {
            let Some(w) = weak.upgrade() else { return };
            arm(&w, &shared, AfterAction::Nothing);
        });
    }
    window.set_can_hibernate(AfterAction::Hibernate.command().is_some());
}

/// Choose what happens when the downloads finish; stops a running countdown.
fn arm(window: &Main, shared: &Arc<Shared>, action: AfterAction) {
    stop_countdown(window);
    lock_after(shared).arm(action);
    window.set_when_done(action.key().into());
}

pub fn stop_countdown(window: &Main) {
    COUNTDOWN.with(|t| t.stop());
    window.set_countdown_text("".into());
}

/// Count down on screen, then do it. Runs on the UI thread.
pub fn start_countdown(window: &Main, shared: &Arc<Shared>, action: AfterAction) {
    // Chosen otherwise since the worker saw the queue finish.
    if lock_after(shared).action != action || action == AfterAction::Nothing {
        return;
    }
    let text = action.countdown_text(COUNTDOWN_SECS);
    window.set_countdown_text(text.clone().into());
    show_main_window(shared);
    tray_notify(shared, "PixelTorrent", &text, false);
    let started = Instant::now();
    let weak = window.as_weak();
    let shared = shared.clone();
    COUNTDOWN.with(|timer| {
        timer.start(
            slint::TimerMode::Repeated,
            Duration::from_millis(250),
            move || {
                let Some(w) = weak.upgrade() else { return };
                let left = COUNTDOWN_SECS.saturating_sub(started.elapsed().as_secs());
                if left > 0 {
                    w.set_countdown_text(action.countdown_text(left).into());
                } else {
                    arm(&w, &shared, AfterAction::Nothing);
                    run_action(&shared, action);
                }
            },
        );
    });
}

fn run_action(shared: &Arc<Shared>, action: AfterAction) {
    log::info!("downloads finished: {}", action.key());
    if action == AfterAction::Quit {
        quit_app(shared);
        return;
    }
    // In case the computer does not come back.
    shutdown_save(shared);
    let shared = shared.clone();
    std::thread::spawn(move || {
        if let Err(e) = action.run() {
            log::error!("after downloads: {e}");
            post_status(&shared, format!("Could not do that: {e}"));
        }
    });
}

/// Title bars in the app's theme. By itself a title bar follows Windows, also
/// when the app is set to the other theme. Call before the first window.
#[cfg(windows)]
pub fn own_title_bars() {
    use slint::winit_030::winit::window::Theme;
    let selected = slint::BackendSelector::new()
        .with_winit_window_attributes_hook(|attributes| {
            let dark = DARK.load(Ordering::Relaxed);
            attributes.with_theme(Some(if dark { Theme::Dark } else { Theme::Light }))
        })
        .select();
    if let Err(e) = selected {
        log::warn!("title bars follow Windows: {e}");
    }
}

#[cfg(windows)]
fn set_title_bar(window: &slint::Window, dark: bool) {
    use slint::winit_030::winit::window::Theme;
    window.with_winit_window(|w| w.set_theme(Some(if dark { Theme::Dark } else { Theme::Light })));
}

/// Theme and accent on every open window and the tray icon.
pub fn apply_appearance(window: &Main, shared: &Arc<Shared>) {
    let prefs = view_snapshot(shared).prefs;
    window.set_dark_theme(prefs.dark_theme);
    window.set_theme_system(prefs.follow_system_theme);
    window.set_accent_key(appearance::accent(&prefs.accent).key.into());
    window.set_accents(accent_colors(&prefs.accent));
    #[cfg(windows)]
    {
        DARK.store(prefs.dark_theme, Ordering::Relaxed);
        set_title_bar(window.window(), prefs.dark_theme);
        tray::set_dark(prefs.dark_theme);
    }
    if let Some(a) = lock_add_window(shared).clone().and_then(|a| a.upgrade()) {
        a.set_dark_theme(prefs.dark_theme);
        #[cfg(windows)]
        set_title_bar(a.window(), prefs.dark_theme);
        a.set_accents(accent_colors(&prefs.accent));
    }
    if let Some(f) = lock_files_window(shared).clone().and_then(|f| f.upgrade()) {
        f.set_dark_theme(prefs.dark_theme);
        #[cfg(windows)]
        set_title_bar(f.window(), prefs.dark_theme);
        f.set_accents(accent_colors(&prefs.accent));
    }
}

pub fn accent_colors(key: &str) -> AccentColors {
    let a = appearance::accent(key);
    let color = |rgb: u32| {
        let [_, r, g, b] = rgb.to_be_bytes();
        slint::Color::from_rgb_u8(r, g, b)
    };
    AccentColors {
        base: color(a.base),
        hover: color(a.hover),
        pressed: color(a.pressed),
        text_light: color(a.text_light),
        text_dark: color(a.text_dark),
        selected_light: color(a.selected_light),
        selected_dark: color(a.selected_dark),
    }
}

/// Progress on the taskbar button; nothing to tell while the app is locked.
#[cfg(windows)]
pub fn show_taskbar(window: &Main, progress: pixeltorrent::taskbar::Progress) {
    use slint::winit_030::winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    window.window().with_winit_window(|w| {
        if let Ok(RawWindowHandle::Win32(handle)) = w.window_handle().map(|h| h.as_raw()) {
            pixeltorrent::taskbar::show(handle.hwnd.get(), progress);
        }
    });
}
