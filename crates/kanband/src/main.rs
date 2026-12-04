//! `kanband [--socket PATH]` — слушает Unix socket; второй экземпляр на том же сокете выходит с 0.

use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use kanban_core::client::{Client, default_socket};
use kanband::{AppState, router};
use tokio::net::UnixListener;

fn socket_arg() -> Result<PathBuf, String> {
    let mut args = std::env::args().skip(1);
    match (args.next().as_deref(), args.next()) {
        (None, _) => Ok(default_socket()),
        (Some("--socket"), Some(path)) => Ok(path.into()),
        (Some(other), _) => Err(format!(
            "неизвестный аргумент {other}; использование: kanband [--socket PATH]"
        )),
    }
}

#[tokio::main]
async fn main() -> std::process::ExitCode {
    match run().await {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("kanband: {e}");
            std::process::ExitCode::FAILURE
        }
    }
}

/// SIGINT или SIGTERM: дождаться текущих запросов и убрать сокет.
async fn shutdown() {
    use tokio::signal::unix::{SignalKind, signal};
    match signal(SignalKind::terminate()) {
        Ok(mut term) => {
            tokio::select! {
                _ = tokio::signal::ctrl_c() => {}
                _ = term.recv() => {}
            }
        }
        Err(e) => {
            eprintln!("kanband: SIGTERM не перехвачен ({e}), жду только SIGINT");
            let _ = tokio::signal::ctrl_c().await;
        }
    }
}

async fn run() -> Result<(), String> {
    let socket = socket_arg()?;
    if Client::new(&socket).is_up() {
        eprintln!("kanband: уже работает на {}", socket.display());
        return Ok(());
    }
    if let Some(dir) = socket.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    // Сокет остался от упавшего демона: соединение не прошло выше.
    if socket.exists() {
        std::fs::remove_file(&socket).map_err(|e| format!("{}: {e}", socket.display()))?;
    }
    let listener = UnixListener::bind(&socket).map_err(|e| format!("{}: {e}", socket.display()))?;
    let ours = socket_id(&socket);
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let state = Arc::new(AppState::new(home));
    let app = router(state.clone());
    eprintln!("kanband: слушаю {}", socket.display());
    axum::serve(listener, app)
        .with_graceful_shutdown(async move {
            shutdown().await;
            state.close();
        })
        .await
        .map_err(|e| e.to_string())?;
    // Пока шёл graceful shutdown, путь мог занять новый демон: его сокет не трогать.
    if ours.is_some() && socket_id(&socket) == ours {
        let _ = std::fs::remove_file(&socket);
    }
    Ok(())
}

fn socket_id(path: &Path) -> Option<(u64, u64)> {
    std::fs::metadata(path).ok().map(|m| (m.dev(), m.ino()))
}
