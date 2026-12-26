//! Stewpot in a window of its own (CLD-47): the web app, with what a browser tab cannot do. It finds
//! or starts the service, signs in by itself, counts open requests, and tells the news.

#![deny(unsafe_code)]
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

mod app;
mod local;
mod places;
mod watch;

use tauri::{Builder, Context, Manager, RunEvent, Runtime};

fn context<R: Runtime>() -> Context<R> {
    tauri::generate_context!()
}

fn commands<R: Runtime>(b: Builder<R>) -> Builder<R> {
    b.invoke_handler(tauri::generate_handler![app::places, app::open_place, app::add_place, app::forget_place])
}

/// Ending the program from outside ends it the same way as the menu does.
async fn end_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        if let (Ok(mut a), Ok(mut b)) = (signal(SignalKind::terminate()), signal(SignalKind::interrupt())) {
            tokio::select! { _ = a.recv() => {}, _ = b.recv() => {} }
            return;
        }
    }
    std::future::pending::<()>().await;
}

fn main() {
    let sizes = tauri_plugin_window_state::StateFlags::SIZE | tauri_plugin_window_state::StateFlags::POSITION | tauri_plugin_window_state::StateFlags::MAXIMIZED;
    let built = commands(Builder::default())
        // First, so that a second one ends before it does anything.
        .plugin(tauri_plugin_single_instance::init(|app, _, _| app::show_any(app)))
        .plugin(tauri_plugin_window_state::Builder::default().with_state_flags(sizes).build())
        .menu(app::menu)
        .on_menu_event(|app, e| app::chose(app, e.id().as_ref()))
        .on_window_event(app::window_event)
        .setup(|app| {
            let h = app.handle().clone();
            app.manage(app::State::new(app.path().app_config_dir()?, local::data_dir()));
            app::places_window(&h)?;
            // A desktop without a place for it still has the menu of the window.
            if let Err(e) = app::tray(&h) {
                eprintln!("no icon in the menu bar: {e}");
            }
            app::open(&h, None);
            tauri::async_runtime::spawn(app::watch(h.clone()));
            tauri::async_runtime::spawn(async move {
                end_signal().await;
                h.exit(0);
            });
            Ok(())
        })
        .build(context());
    let app = match built {
        Ok(a) => a,
        Err(e) => {
            eprintln!("stewpot-desktop cannot start: {e}");
            std::process::exit(1);
        }
    };
    app.run(|app, e| match e {
        #[cfg(target_os = "macos")]
        RunEvent::Reopen { .. } => app::show_any(app),
        RunEvent::Exit => app::stop_service(app),
        _ => {}
    });
}
