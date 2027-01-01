//! The real window without a screen: keys and clicks go in, properties come out.

use super::*;
use pixeltorrent::series::{QualityProfile, Series};
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Key, Platform, PointerEventButton, WindowAdapter, WindowEvent};
use slint::{LogicalPosition, PhysicalSize, PlatformError};

const WIDTH: u32 = 1100;
const HEIGHT: u32 = 760;

struct NoScreen {
    window: Rc<MinimalSoftwareWindow>,
    start: std::time::Instant,
}

impl Platform for NoScreen {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.window.clone())
    }

    fn duration_since_start(&self) -> Duration {
        self.start.elapsed()
    }
}

struct Ui {
    main: Main,
    screen: Rc<MinimalSoftwareWindow>,
}

impl Ui {
    fn new() -> Self {
        let screen = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(NoScreen {
            window: screen.clone(),
            start: std::time::Instant::now(),
        }))
        .unwrap();
        let main = Main::new().unwrap();
        screen.set_size(PhysicalSize::new(WIDTH, HEIGHT));
        main.show().unwrap();
        screen.dispatch_event(WindowEvent::WindowActiveChanged(true));
        Self { main, screen }
    }

    /// Let timers, change handlers and layout settle.
    fn settle(&self) {
        for _ in 0..8 {
            slint::platform::update_timers_and_animations();
            std::thread::sleep(Duration::from_millis(10));
        }
        self.screen.draw_if_needed(|renderer| {
            let mut buffer = vec![slint::Rgb8Pixel::default(); (WIDTH * HEIGHT) as usize];
            renderer.render(&mut buffer, WIDTH as usize);
        });
    }

    fn key(&self, key: impl Into<SharedString>) {
        let text: SharedString = key.into();
        self.screen
            .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        self.screen
            .dispatch_event(WindowEvent::KeyReleased { text });
        self.settle();
    }

    fn click(&self, x: f32, y: f32) {
        let position = LogicalPosition::new(x, y);
        let button = PointerEventButton::Left;
        self.screen
            .dispatch_event(WindowEvent::PointerMoved { position });
        self.screen
            .dispatch_event(WindowEvent::PointerPressed { position, button });
        self.screen
            .dispatch_event(WindowEvent::PointerReleased { position, button });
        self.settle();
    }
}

fn wire_presets(main: &Main, store: Rc<Store>) {
    let weak = main.as_weak();
    main.on_qp_stage_show(move |id, on| qp_stage_show(&weak.unwrap(), &id, on));
    let weak = main.as_weak();
    main.on_qp_cancel_staged(move || refresh_quality_presets(&weak.unwrap(), &store).unwrap());
    let weak = main.as_weak();
    main.on_qp_close(move || weak.unwrap().set_qp_open(false));
    let weak = main.as_weak();
    main.on_qp_cancel_confirm(move || weak.unwrap().set_qp_confirm_text("".into()));
}

#[test]
fn esc_keeps_working_in_the_presets_dialog_after_ticking_a_show() {
    let dir = std::env::temp_dir().join(format!("pt-window-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let store = Store::open(&dir).unwrap();
    store
        .save_series(&[Series::new("a", "Show A"), Series::new("b", "Show B")])
        .unwrap();
    let preset = commands::create_quality_preset(&store, "HD", &QualityProfile::default()).unwrap();

    let ui = Ui::new();
    qp_select_preset(&ui.main, &store, &preset.id).unwrap();
    let store = Rc::new(store);
    wire_presets(&ui.main, store.clone());

    let open = || {
        ui.main.set_qp_open(true);
        ui.settle();
    };
    let staged = || ui.main.get_qp_staged_count();
    let esc_undoes_then_closes = |how: &str| {
        assert!(staged() > 0, "{how}: no show was ticked");
        ui.key(Key::Escape);
        assert_eq!(staged(), 0, "{how}: Esc did not undo the tick");
        assert!(ui.main.get_qp_open(), "{how}: the first Esc only undoes");
        ui.key(Key::Escape);
        assert!(
            !ui.main.get_qp_open(),
            "{how}: Esc did not close the dialog"
        );
    };

    let tick_by_keyboard = || {
        for _ in 0..20 {
            ui.key(Key::Tab);
            ui.key(" ");
            if staged() > 0 {
                return;
            }
        }
    };

    open();
    tick_by_keyboard();
    ui.key(" ");
    assert_eq!(staged(), 0, "the box keeps the focus, so Space unticks it");
    ui.key(" ");
    esc_undoes_then_closes("keyboard");

    open();
    tick_by_keyboard();
    ui.main.set_qp_confirm_text("Sure?".into());
    ui.settle();
    ui.key(Key::Escape);
    assert_eq!(ui.main.get_qp_confirm_text(), "", "Esc drops the question");
    esc_undoes_then_closes("question");

    open();
    tick_by_keyboard();
    store.upsert_series(&Series::new("c", "Show C")).unwrap();
    refresh_quality_presets(&ui.main, &store).unwrap();
    ui.settle();
    ui.key(Key::Escape);
    assert!(!ui.main.get_qp_open(), "Esc works after a show was added");

    open();
    let left = (WIDTH as f32 - 780.0) / 2.0 + 14.0 + 190.0 + 10.0 + 8.0;
    let position = LogicalPosition::new(left + 200.0, HEIGHT as f32 / 2.0);
    ui.screen.dispatch_event(WindowEvent::PointerScrolled {
        position,
        delta_x: 0.0,
        delta_y: -5000.0,
    });
    ui.settle();
    // The tick boxes are the lowest things in this column.
    let mut y = HEIGHT as f32 - 100.0;
    while staged() == 0 && y > 300.0 {
        ui.click(left, y);
        y -= 8.0;
    }
    esc_undoes_then_closes("mouse");
    let _ = std::fs::remove_dir_all(&dir);
}

/// The PIN can be accepted just after the window was minimized: it stays locked.
#[test]
fn a_minimized_window_is_not_on_screen_and_stays_locked() {
    let ui = Ui::new();
    let gate = applock::Gate::new(true);
    assert!(on_screen(&ui.main));
    ui.main.window().set_minimized(true);
    assert!(!on_screen(&ui.main));
    assert!(!gate.unlock(on_screen(&ui.main)));
    ui.main.window().set_minimized(false);
    assert!(gate.unlock(on_screen(&ui.main)));
}

#[cfg(windows)]
#[test]
fn only_minimizing_counts_as_minimizing() {
    use slint::winit_030::winit::dpi::PhysicalSize;
    use slint::winit_030::winit::event::WindowEvent;
    assert!(tells_minimized(&WindowEvent::Resized(PhysicalSize::new(
        0, 0
    ))));
    for event in [
        WindowEvent::Resized(PhysicalSize::new(WIDTH, HEIGHT)),
        WindowEvent::Focused(false),
        WindowEvent::Occluded(true),
    ] {
        assert!(!tells_minimized(&event), "{event:?}");
    }
}

/// Every place that listens for Esc, one at a time, and the lock over all of them.
#[test]
fn esc_and_the_lock_close_only_what_is_on_top() {
    let ui = Ui::new();
    let main = &ui.main;
    let cleared = Rc::new(std::cell::Cell::new(0));
    let count = cleared.clone();
    main.on_clear_selection(move || count.set(count.get() + 1));
    let weak = main.as_weak();
    main.on_cancel_remove(move || weak.unwrap().set_remove_open(false));
    let weak = main.as_weak();
    main.on_qp_close(move || weak.unwrap().set_qp_open(false));
    main.set_selected_count(2);
    ui.settle();

    type Dialog = (&'static str, fn(&Main), fn(&Main) -> bool);
    let dialogs: [Dialog; 3] = [
        (
            "episodes",
            |w| w.set_episode_history_open(true),
            Main::get_episode_history_open,
        ),
        (
            "removal",
            |w| {
                w.set_remove_focus_pending(true);
                w.set_remove_open(true);
            },
            Main::get_remove_open,
        ),
        ("presets", |w| w.set_qp_open(true), Main::get_qp_open),
    ];
    for (name, open, is_open) in dialogs {
        open(main);
        ui.settle();
        assert!(is_open(main), "{name}");
        ui.key(Key::Escape);
        assert!(!is_open(main), "{name}: Esc closes it");
        assert_eq!(cleared.get(), 0, "{name}: Esc also reached the selection");
        ui.key(Key::Escape);
        assert_eq!(cleared.replace(0), 1, "{name}: the next Esc is the list's");

        open(main);
        ui.settle();
        main.set_locked(true);
        ui.settle();
        assert!(!is_open(main), "{name}: still open behind the lock screen");
        ui.key(Key::Escape);
        assert_eq!(cleared.get(), 0, "{name}: Esc went through the lock screen");
        main.set_locked(false);
        ui.settle();
        assert!(!is_open(main), "{name}: came back after unlocking");
        ui.key(Key::Escape);
        assert_eq!(cleared.replace(0), 1, "{name}: Esc works after unlocking");
    }
}

#[test]
fn searching_settings_scrolls_to_the_setting_and_esc_clears() {
    let ui = Ui::new();
    wiring::settings::wire_settings_search(&ui.main);
    ui.main.set_active_tab(3);
    ui.settle();
    ui.main.set_settings_query("vpn".into());
    ui.settle();
    assert!(ui.main.get_settings_hits().row_count() >= 2);
    // Ctrl+F puts the keyboard in the box, Enter picks the first result.
    ui.screen.dispatch_event(WindowEvent::KeyPressed {
        text: Key::Control.into(),
    });
    ui.key("f");
    ui.screen.dispatch_event(WindowEvent::KeyReleased {
        text: Key::Control.into(),
    });
    ui.key(SharedString::from(Key::Return));
    assert_eq!(ui.main.get_settings_section(), 1);
    ui.key(SharedString::from(Key::Escape));
    assert_eq!(ui.main.get_settings_query(), "");
}

#[test]
fn esc_closes_the_review_of_links_and_the_lock_only_hides_it() {
    let ui = Ui::new();
    let main = &ui.main;
    let weak = main.as_weak();
    main.on_batch_cancel(move || weak.unwrap().set_batch_open(false));
    main.set_batch_open(true);
    ui.settle();
    ui.key(Key::Escape);
    assert!(!main.get_batch_open());

    main.set_batch_text("magnet:?xt=".into());
    main.set_batch_open(true);
    ui.settle();
    main.set_locked(true);
    ui.settle();
    ui.key(Key::Escape);
    assert!(main.get_batch_open(), "Esc went through the lock screen");
    main.set_locked(false);
    ui.settle();
    assert_eq!(main.get_batch_text(), "magnet:?xt=");
    ui.key(Key::Escape);
    assert!(!main.get_batch_open());
}

/// The list of files to open has to show on the Torrents tab, where it is asked for.
#[test]
fn choosing_which_file_to_open_works_on_the_torrents_tab() {
    let ui = Ui::new();
    let main = &ui.main;
    let opened = Rc::new(std::cell::RefCell::new(String::new()));
    let seen = opened.clone();
    main.on_open_file_path(move |path| *seen.borrow_mut() = path.to_string());
    let rows = ["a.mkv", "b.mkv"].map(|name| OpenFileRow {
        name: name.into(),
        path: name.into(),
        size: "1 MB".into(),
    });
    main.set_open_pick_files(ModelRc::new(Rc::new(VecModel::from(rows.to_vec()))));
    main.set_open_pick_title("Show".into());
    ui.settle();

    // From inside the dialog: a click on the dimmed area around it closes it.
    let mut y = HEIGHT as f32 * 0.45;
    while opened.borrow().is_empty() && y < HEIGHT as f32 * 0.65 {
        ui.click(WIDTH as f32 / 2.0, y);
        y += 8.0;
    }
    assert_eq!(opened.borrow().as_str(), "a.mkv");
    assert_eq!(main.get_open_pick_title(), "");
}
