mod commands;
mod session;

use session::Sessions;
use std::sync::Arc;
use tauri::{Emitter, Manager, RunEvent, WindowEvent};

pub fn run() {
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
            commands::forget_drive,
            commands::pick,
        ])
        .on_window_event(|window, event| {
            // Leaving half way through a copy would lose it without a word.
            if let WindowEvent::CloseRequested { api, .. } = event {
                if window.state::<Arc<Sessions>>().is_busy() {
                    api.prevent_close();
                    let _ = window.emit("close-blocked", ());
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
                    let _ = app.emit("close-blocked", ());
                }
                RunEvent::Exit => {
                    sessions.cancel();
                    sessions.close_all();
                }
                _ => {}
            }
        });
}
