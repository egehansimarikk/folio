mod clipboard;
mod state;
mod worker;

use std::cell::RefCell;
use std::env;
use std::path::PathBuf;
use std::rc::Rc;

use folio_storage::StoragePaths;
use slint::winit_030::{
    EventResult, WinitWindowAccessor, winit::event::WindowEvent, winit::window::ResizeDirection,
};
use slint::{CloseRequestResponse, ComponentHandle};
use tracing::error;
use tracing_subscriber::EnvFilter;

use crate::state::AppController;
use crate::worker::StorageWorker;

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
            if let Some(win) = ui_weak.upgrade() {
                win.window().set_minimized(true);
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
        ui.on_window_drag(move || {
            if let Some(win) = ui_weak.upgrade() {
                win.window().with_winit_window(|winit_win| {
                    let _ = winit_win.drag_window();
                });
            }
        });
    }
    {
        let ui_weak = ui.as_weak();
        ui.on_window_resize(move |dir_code| {
            let dir = match dir_code {
                0 => ResizeDirection::North,
                1 => ResizeDirection::South,
                2 => ResizeDirection::East,
                3 => ResizeDirection::West,
                4 => ResizeDirection::NorthWest,
                5 => ResizeDirection::NorthEast,
                6 => ResizeDirection::SouthWest,
                _ => ResizeDirection::SouthEast,
            };
            if let Some(win) = ui_weak.upgrade() {
                win.window().with_winit_window(|winit_win| {
                    let _ = winit_win.drag_resize_window(dir);
                });
            }
        });
    }
    {
        let ui_weak = ui.as_weak();
        ui.window().on_winit_window_event(move |winit_win, event| {
            if matches!(event, WindowEvent::Resized(_))
                && let Some(win) = ui_weak.upgrade()
            {
                let maximized = winit_win.is_maximized();
                if win.get_window_maximized() != maximized {
                    win.set_window_maximized(maximized);
                }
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
