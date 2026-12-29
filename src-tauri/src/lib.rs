mod commands;
mod session;

use session::{Blocked, Lost, Sessions};
use std::sync::Arc;
use tauri::{Emitter, Manager, RunEvent, WindowEvent};

fn show_window(app: &tauri::AppHandle) {
    if let Some(w) = app.get_webview_window("main") {
        let _ = w.show();
        let _ = w.set_focus();
    }
}

/// Maybe only Finder was using the drive, with our window put away. It hears
/// of the failure first, or it would ask for the drive again on coming up.
fn drive_lost(app: &tauri::AppHandle, lost: Lost) {
    let _ = app.emit("drive-lost", lost);
    show_window(app);
}

/// Finder's copies run through this app, usually behind other windows, where
/// macOS would otherwise slow it down (App Nap).
#[cfg(target_os = "macos")]
fn stay_awake() {
    use objc2_foundation::{ns_string, NSActivityOptions, NSProcessInfo};
    let activity = NSProcessInfo::processInfo().beginActivityWithOptions_reason(
        NSActivityOptions::UserInitiatedAllowingIdleSystemSleep,
        ns_string!("Serving a drive to Finder"),
    );
    // For as long as the app runs.
    std::mem::forget(activity);
}

pub fn run() {
    #[cfg(target_os = "macos")]
    stay_awake();
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(Arc::new(Sessions::default()))
        .invoke_handler(tauri::generate_handler![
            commands::list_drives,
            commands::open_drive,
            commands::list_folder,
            commands::create_folder,
            commands::move_entry,
            commands::copy_to_drive,
            commands::copy_to_computer,
            commands::delete_entries,
            commands::cancel_transfer,
            commands::eject_drive,
            commands::reveal_drive,
            commands::forget_drive,
            commands::pick,
        ])
        .on_window_event(|window, event| {
            // Leaving half way through a copy would lose it without a word.
            if let WindowEvent::CloseRequested { api, .. } = event {
                if window.state::<Arc<Sessions>>().is_busy() {
                    api.prevent_close();
                    let _ = window.emit("close-blocked", Blocked::Copying);
                } else if cfg!(target_os = "macos")
                    && window.state::<Arc<Sessions>>().has_open_drives()
                {
                    // The drive lives in Finder as long as the app runs, so
                    // closing the window only puts it away. Cmd+Q quits.
                    api.prevent_close();
                    let _ = window.hide();
                }
            }
        })
        .build(tauri::generate_context!())
        .expect("the app could not start")
        .run(|app, event| {
            let sessions = app.state::<Arc<Sessions>>();
            match event {
                // Cmd+Q does not go through the window.
                RunEvent::ExitRequested { api, .. } if sessions.is_busy() => {
                    api.prevent_exit();
                    let _ = app.emit("close-blocked", Blocked::Copying);
                }
                RunEvent::ExitRequested { api, .. } => {
                    if let Err(blocked) = sessions.release_all() {
                        api.prevent_exit();
                        // Before it comes up and asks for a drive now closed.
                        let _ = app.emit("close-blocked", blocked);
                        show_window(app);
                    }
                }
                #[cfg(target_os = "macos")]
                RunEvent::Reopen { .. } => show_window(app),
                RunEvent::Exit => {
                    sessions.cancel();
                    sessions.close_all();
                }
                _ => {}
            }
        });
}
