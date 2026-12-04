//! Автозапуск демона (D25): `kanband` рядом с этим бинарником, иначе из `PATH`.

use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use kanban_core::client::Client;

const START_TIMEOUT: Duration = Duration::from_secs(2);

fn kanband_binary() -> PathBuf {
    std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(|dir| dir.join("kanband")))
        .filter(|p| p.is_file())
        .unwrap_or_else(|| PathBuf::from("kanband"))
}

fn log_path() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))?;
    Some(base.join("kanban").join("kanband.log"))
}

/// Демон отвечает на `/health`; если нет — запустить и ждать до 2 с.
pub fn ensure(client: &Client) -> Result<bool, String> {
    if client.is_up() {
        return Ok(false);
    }
    let binary = kanband_binary();
    let stderr = match log_path() {
        Some(path) => {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
            }
            let file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)
                .map_err(|e| format!("{}: {e}", path.display()))?;
            Stdio::from(file)
        }
        None => Stdio::null(),
    };
    let mut command = Command::new(&binary);
    // Запросы идут через пул `spawn_blocking`: без лимита glibc держит по арене на поток
    // (~10 МиБ каждая), RSS демона растёт до сотен МиБ. Явное значение пользователя не трогаем.
    if std::env::var_os("MALLOC_ARENA_MAX").is_none() {
        command.env("MALLOC_ARENA_MAX", "2");
    }
    command
        .arg("--socket")
        .arg(client.socket())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(stderr)
        // Своя группа процессов: демон переживает CLI и его Ctrl-C.
        .process_group(0)
        .spawn()
        .map_err(|e| format!("не запустился {}: {e}", binary.display()))?;
    let started = Instant::now();
    while started.elapsed() < START_TIMEOUT {
        if client.is_up() {
            return Ok(true);
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let log = log_path()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "stderr".into());
    Err(format!(
        "{} не ответил за {START_TIMEOUT:?}; лог: {log}",
        binary.display()
    ))
}
