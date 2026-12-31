mod attachments_ui;
mod clipboard;
mod file_dialog;
mod quick_switcher;
mod smart_folder_ui;
mod state;
mod updater;
mod worker;

use std::cell::RefCell;
use std::env;
use std::path::PathBuf;
use std::rc::Rc;

use folio_storage::StoragePaths;
use slint::winit_030::{EventResult, WinitWindowAccessor, winit::event::WindowEvent};
use slint::{CloseRequestResponse, ComponentHandle};
use tracing::{debug, error, warn};
use tracing_subscriber::EnvFilter;

use crate::state::AppController;
use crate::worker::StorageWorker;

const APP_ID: &str = "folio";

slint::include_modules!();

thread_local! {
    static EVENT_DRAINER: RefCell<Option<Rc<dyn Fn()>>> = RefCell::new(None);
}

fn drain_worker_events_on_ui_thread() {
    let drainer = EVENT_DRAINER.with(|slot| slot.borrow().clone());
    if let Some(drain) = drainer {
        drain();
    }
}

fn parse_storage_paths() -> Result<StoragePaths, folio_storage::StorageError> {
    let mut args = env::args().skip(1);
    while let Some(arg) = args.next() {
        if arg == "--data-dir"
            && let Some(dir) = args.next()
        {
            return Ok(StoragePaths::from_root(PathBuf::from(dir)));
        }
    }
    StoragePaths::xdg()
}

fn configure_window_backend() {
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        use slint::winit_030::winit::platform::wayland::WindowAttributesExtWayland;

        if let Err(err) = slint::BackendSelector::new()
            .with_winit_window_attributes_hook(|attrs| attrs.with_name(APP_ID, APP_ID))
            .select()
        {
            warn!("failed to configure winit backend with Wayland app_id '{APP_ID}': {err}");
            if let Err(xdg_err) = slint::set_xdg_app_id(APP_ID) {
                warn!("failed to set fallback XDG app_id '{APP_ID}': {xdg_err}");
            }
        }
    }
}

fn minimize_window(win: &MainWindow) {
    let minimized_via_winit = win
        .window()
        .with_winit_window(|winit_win| {
            debug!("invoking winit::window::Window::set_minimized(true)");
            winit_win.set_minimized(true);
        })
        .is_some();

    if !minimized_via_winit {
        debug!("no active winit window; falling back to slint::Window::set_minimized(true)");
        win.window().set_minimized(true);
    }
}

fn bind_csd_window_controls(ui: &MainWindow, controller: &Rc<RefCell<AppController>>) {
    {
        let ui_weak = ui.as_weak();
        let ctrl = Rc::clone(controller);
        ui.on_window_close(move || {
            ctrl.borrow_mut().shutdown();
            if let Some(win) = ui_weak.upgrade() {
                let _ = win.hide();
            }
        });
    }
    {
        let ui_weak = ui.as_weak();
        ui.on_window_minimize(move || {
            debug!("window-minimize callback triggered");
            let ui_weak_deferred = ui_weak.clone();
            if slint::invoke_from_event_loop(move || {
                if let Some(win) = ui_weak_deferred.upgrade() {
                    minimize_window(&win);
                }
            })
            .is_err()
                && let Some(win) = ui_weak.upgrade()
            {
                minimize_window(&win);
            }
        });
    }
    {
        let ui_weak = ui.as_weak();
        ui.on_window_toggle_maximize(move || {
            if let Some(win) = ui_weak.upgrade() {
                let next = !win.window().is_maximized();
                win.window().set_maximized(next);
                win.set_window_maximized(next);
            }
        });
    }
    {
        let ui_weak = ui.as_weak();
        let ctrl = Rc::clone(controller);
        ui.window().on_winit_window_event(move |winit_win, event| {
            match event {
                WindowEvent::Resized(_) => {
                    if let Some(win) = ui_weak.upgrade() {
                        let maximized = winit_win.is_maximized();
                        if win.get_window_maximized() != maximized {
                            win.set_window_maximized(maximized);
                        }
                    }
                }
                WindowEvent::HoveredFile(_) => {
                    if let Some(win) = ui_weak.upgrade() {
                        win.set_file_drop_hovering(true);
                    }
                }
                WindowEvent::HoveredFileCancelled => {
                    if let Some(win) = ui_weak.upgrade() {
                        win.set_file_drop_hovering(false);
                    }
                }
                WindowEvent::DroppedFile(path) => {
                    if let Some(win) = ui_weak.upgrade() {
                        win.set_file_drop_hovering(false);
                    }
                    AppController::import_dropped_files(&ctrl, vec![path.clone()]);
                }
                _ => {}
            }
            EventResult::Propagate
        });
    }
}

fn main() {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let paths = match parse_storage_paths() {
        Ok(p) => p,
        Err(err) => {
            error!("failed to resolve XDG storage paths: {err}");
            std::process::exit(1);
        }
    };

    configure_window_backend();

    let ui = match MainWindow::new() {
        Ok(win) => win,
        Err(err) => {
            error!("failed to initialize Slint window: {err}");
            std::process::exit(1);
        }
    };

    let (event_tx, event_rx) = crossbeam_channel::unbounded();

    let worker = match StorageWorker::spawn(paths, move |event| {
        if event_tx.send(event).is_ok() {
            let _ = slint::invoke_from_event_loop(drain_worker_events_on_ui_thread);
        }
    }) {
        Ok(w) => w,
        Err(err) => {
            error!("failed to start storage worker: {err}");
            std::process::exit(1);
        }
    };

    let controller = AppController::new(ui.as_weak(), worker);
    AppController::bind_ui_callbacks(&controller, &ui);
    bind_csd_window_controls(&ui, &controller);

    // Register zero-polling event drainer invoked strictly when worker emits events.
    let drain_controller = Rc::clone(&controller);
    EVENT_DRAINER.with(|slot| {
        *slot.borrow_mut() = Some(Rc::new(move || {
            while let Ok(event) = event_rx.try_recv() {
                AppController::handle_worker_event(&drain_controller, event);
            }
        }));
    });

    // Flush any pending unsaved note edits before window closes.
    let close_controller = Rc::clone(&controller);
    ui.window().on_close_requested(move || {
        close_controller.borrow_mut().shutdown();
        CloseRequestResponse::HideWindow
    });

    controller.borrow().bootstrap();

    if let Err(err) = ui.run() {
        error!("application event loop exited with error: {err}");
    }

    EVENT_DRAINER.with(|slot| {
        *slot.borrow_mut() = None;
    });
    controller.borrow_mut().shutdown();
}

#[cfg(test)]
mod ui_interaction_tests {
    use super::*;
    use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
    use slint::platform::{Platform, PointerEventButton, WindowAdapter, WindowEvent};
    use slint::{LogicalPosition, PhysicalSize, VecModel};
    use std::cell::Cell;

    struct TestPlatform(Rc<MinimalSoftwareWindow>);

    impl Platform for TestPlatform {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
            Ok(self.0.clone())
        }
    }

    /// Regression test for Wayland CSD pointer-grab deadlock & overlay focus routing:
    /// 1. Dragging the window header (where Wayland swallows the final `PointerReleased`
    ///    after compositor move handoff) must NOT leave a stuck `TouchArea` mouse grab.
    /// 2. Subsequent clicks on the editor canvas, sidebar, note list, and toolbar capsules
    ///    must route cleanly and focus the editor for typing.
    /// 3. Opening the Find bar, Folder dialog, or Link popover must make them immediately
    ///    focusable on frame 0 without waiting for the opacity animation.
    #[test]
    fn wayland_header_drag_does_not_block_canvas_or_controls() {
        let sw = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(TestPlatform(sw.clone()))).unwrap();

        let ui = MainWindow::new().unwrap();
        sw.set_size(PhysicalSize::new(1200, 780));
        ui.set_has_selected_note(true);
        ui.set_selected_note_deleted(false);
        ui.set_notes(slint::ModelRc::from(Rc::new(VecModel::from(vec![NoteRow {
            id: "note-1".into(),
            title: "Test Note".into(),
            snippet: "Hello".into(),
            timestamp: "Now".into(),
            folder_name: "".into(),
            section_header: "Today".into(),
            is_pinned: false,
            is_locked: false,
            selected: true,
        }]))));

        let pointer_down_hits = Rc::new(Cell::new(0usize));
        let key_hits = Rc::new(Cell::new(0usize));
        let canvas_focused = Rc::new(Cell::new(false));
        let pinned_nav_hits = Rc::new(Cell::new(0usize));
        let select_note_hits = Rc::new(Cell::new(0usize));
        let close_hits = Rc::new(Cell::new(0usize));
        let minimize_hits = Rc::new(Cell::new(0usize));
        let maximize_hits = Rc::new(Cell::new(0usize));

        {
            let h = Rc::clone(&pointer_down_hits);
            ui.on_canvas_pointer_down(move |_, _, _, _| h.set(h.get() + 1));
        }
        {
            let h = Rc::clone(&key_hits);
            ui.on_canvas_key_pressed(move |text, ctrl, _, _, _| {
                if text.starts_with(char::from(slint::platform::Key::Escape)) {
                    return false;
                }
                h.set(h.get() + 1);
                !ctrl
            });
        }
        {
            let f = Rc::clone(&canvas_focused);
            ui.on_canvas_focus_changed(move |focused| f.set(focused));
        }
        {
            let h = Rc::clone(&pinned_nav_hits);
            ui.on_select_pinned_notes(move || h.set(h.get() + 1));
        }
        {
            let h = Rc::clone(&select_note_hits);
            ui.on_select_note(move |_| h.set(h.get() + 1));
        }
        {
            let h = Rc::clone(&close_hits);
            ui.on_window_close(move || h.set(h.get() + 1));
        }
        {
            let h = Rc::clone(&minimize_hits);
            ui.on_window_minimize(move || h.set(h.get() + 1));
        }
        {
            let h = Rc::clone(&maximize_hits);
            ui.on_window_toggle_maximize(move || h.set(h.get() + 1));
        }

        // Force initial layout pass so geometry is computed.
        sw.draw_if_needed(|_| {});
        assert!(ui.get_canvas_width() > 400.0);
        assert!(ui.get_canvas_height() > 400.0);

        let click = |x: f32, y: f32| {
            let pos = LogicalPosition::new(x, y);
            sw.dispatch_event(WindowEvent::PointerMoved { position: pos });
            sw.dispatch_event(WindowEvent::PointerPressed {
                position: pos,
                button: PointerEventButton::Left,
            });
            sw.dispatch_event(WindowEvent::PointerReleased {
                position: pos,
                button: PointerEventButton::Left,
            });
        };

        // 1. Simulate a Wayland CSD window drag on empty editor header space (x=820, y=30):
        //    Press -> drag past threshold -> NO PointerReleased (Wayland compositor takes grab).
        sw.dispatch_event(WindowEvent::PointerMoved {
            position: LogicalPosition::new(820.0, 30.0),
        });
        sw.dispatch_event(WindowEvent::PointerPressed {
            position: LogicalPosition::new(820.0, 30.0),
            button: PointerEventButton::Left,
        });
        sw.dispatch_event(WindowEvent::PointerMoved {
            position: LogicalPosition::new(840.0, 30.0),
        });

        // 2. Immediately click the editor canvas and type — must not be swallowed by any grab.
        click(850.0, 350.0);
        assert_eq!(pointer_down_hits.get(), 1, "canvas click must reach canvas-touch");
        assert!(canvas_focused.get(), "clicking canvas must focus canvas-focus");

        sw.dispatch_event(WindowEvent::KeyPressed { text: "a".into() });
        sw.dispatch_event(WindowEvent::KeyReleased { text: "a".into() });
        assert_eq!(key_hits.get(), 1, "typing must reach canvas-key-pressed");

        // 3. Click sidebar nav item, note list card, Aa toolbar button, and traffic lights.
        click(30.0, 30.0);
        assert_eq!(close_hits.get(), 1, "red close traffic light click must work");

        click(50.0, 30.0);
        click(43.0, 23.0);
        assert_eq!(
            minimize_hits.get(),
            2,
            "yellow minimize traffic light center and outer edge clicks must work"
        );

        click(70.0, 30.0);
        assert_eq!(maximize_hits.get(), 1, "green maximize traffic light click must work");

        click(100.0, 95.0);
        assert_eq!(pinned_nav_hits.get(), 1, "sidebar Pinned click must work");

        click(380.0, 155.0);
        assert_eq!(select_note_hits.get(), 1, "note list card click must work");

        click(586.0, 30.0);
        assert!(ui.get_format_popover_open(), "Aa capsule button must open FormatPopover");

        // Dismiss FormatPopover by clicking backdrop outside the popover card.
        click(1000.0, 500.0);
        assert!(!ui.get_format_popover_open(), "backdrop click must dismiss FormatPopover");

        // 4. Verify Find bar, Folder dialog, and Link popover accept keyboard input immediately on frame 0.
        ui.set_find_bar_open(true);
        ui.invoke_focus_find_bar();
        sw.dispatch_event(WindowEvent::KeyPressed { text: "f".into() });
        sw.dispatch_event(WindowEvent::KeyReleased { text: "f".into() });
        assert_eq!(ui.get_find_query().as_str(), "f");
        ui.set_find_bar_open(false);

        ui.set_folder_dialog_open(true);
        ui.invoke_focus_folder_dialog_input();
        sw.dispatch_event(WindowEvent::KeyPressed { text: "w".into() });
        sw.dispatch_event(WindowEvent::KeyReleased { text: "w".into() });
        assert_eq!(ui.get_folder_dialog_value().as_str(), "w");
        ui.set_folder_dialog_open(false);

        ui.set_link_popover_open(true);
        ui.invoke_focus_link_dialog_input();
        sw.dispatch_event(WindowEvent::KeyPressed { text: "h".into() });
        sw.dispatch_event(WindowEvent::KeyReleased { text: "h".into() });
        assert_eq!(ui.get_link_dialog_url().as_str(), "h");
        ui.set_link_popover_open(false);
        ui.invoke_focus_editor_canvas();

        // 5. Phase 3 overlays: Quick Switcher (Ctrl+P), Smart Folder dialog, and Lightbox Esc.
        let qs_opened = Rc::new(Cell::new(false));
        let qs_closed = Rc::new(Cell::new(false));
        let lb_closed = Rc::new(Cell::new(false));
        {
            let f = Rc::clone(&qs_opened);
            let w = ui.as_weak();
            ui.on_open_quick_switcher(move || {
                f.set(true);
                if let Some(win) = w.upgrade() {
                    win.set_quick_switcher_open(true);
                    win.invoke_focus_quick_switcher_input();
                }
            });
        }
        {
            let f = Rc::clone(&qs_closed);
            let w = ui.as_weak();
            ui.on_close_quick_switcher(move || {
                f.set(true);
                if let Some(win) = w.upgrade() {
                    win.set_quick_switcher_open(false);
                }
            });
        }
        {
            let f = Rc::clone(&lb_closed);
            let w = ui.as_weak();
            ui.on_close_lightbox(move || {
                f.set(true);
                if let Some(win) = w.upgrade() {
                    win.set_lightbox_open(false);
                }
            });
        }

        // Ctrl+P opens Quick Switcher and accepts typing on frame 0; Esc dismisses it.
        sw.dispatch_event(WindowEvent::KeyPressed {
            text: slint::platform::Key::Control.into(),
        });
        sw.dispatch_event(WindowEvent::KeyPressed { text: "p".into() });
        sw.dispatch_event(WindowEvent::KeyReleased { text: "p".into() });
        sw.dispatch_event(WindowEvent::KeyReleased {
            text: slint::platform::Key::Control.into(),
        });
        assert!(qs_opened.get(), "Ctrl+P must open Quick Switcher");
        sw.dispatch_event(WindowEvent::KeyPressed { text: "i".into() });
        sw.dispatch_event(WindowEvent::KeyReleased { text: "i".into() });
        assert_eq!(ui.get_quick_switcher_query().as_str(), "i");
        sw.dispatch_event(WindowEvent::KeyPressed {
            text: slint::platform::Key::Escape.into(),
        });
        sw.dispatch_event(WindowEvent::KeyReleased {
            text: slint::platform::Key::Escape.into(),
        });
        assert!(qs_closed.get(), "Esc must dismiss Quick Switcher");

        // Smart Folder dialog accepts typing on frame 0; Esc dismisses it.
        let sf_closed = Rc::new(Cell::new(false));
        {
            let f = Rc::clone(&sf_closed);
            let w = ui.as_weak();
            ui.on_cancel_smart_folder_dialog(move || {
                f.set(true);
                if let Some(win) = w.upgrade() {
                    win.set_smart_folder_dialog_open(false);
                }
            });
        }
        ui.set_smart_folder_dialog_open(true);
        ui.invoke_focus_smart_folder_dialog_input();
        sw.dispatch_event(WindowEvent::KeyPressed { text: "s".into() });
        sw.dispatch_event(WindowEvent::KeyReleased { text: "s".into() });
        assert_eq!(ui.get_smart_folder_dialog_name().as_str(), "s");
        sw.dispatch_event(WindowEvent::KeyPressed {
            text: slint::platform::Key::Escape.into(),
        });
        sw.dispatch_event(WindowEvent::KeyReleased {
            text: slint::platform::Key::Escape.into(),
        });
        assert!(sf_closed.get(), "Esc must dismiss Smart Folder dialog");

        // Lightbox closes on Esc.
        ui.set_lightbox_open(true);
        ui.invoke_focus_lightbox();
        sw.dispatch_event(WindowEvent::KeyPressed {
            text: slint::platform::Key::Escape.into(),
        });
        sw.dispatch_event(WindowEvent::KeyReleased {
            text: slint::platform::Key::Escape.into(),
        });
        assert!(lb_closed.get(), "Esc must dismiss Lightbox");

        // Non-winit backend fallback path sets minimized cleanly without panicking.
        minimize_window(&ui);
        assert!(ui.window().is_minimized(), "minimize_window fallback must mark window minimized");
    }

    #[test]
    fn desktop_entry_matches_app_id() {
        let desktop = include_str!("../assets/folio.desktop");
        assert!(
            desktop.lines().any(|line| line == format!("StartupWMClass={APP_ID}")),
            "folio.desktop must declare StartupWMClass={APP_ID}"
        );
        assert!(
            desktop.lines().any(|line| line == format!("Icon={APP_ID}")),
            "folio.desktop must declare Icon={APP_ID}"
        );
    }
}

