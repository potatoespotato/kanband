//! Окружение вызова: какая доска, кто действует, какая ветка.

use std::path::{Path, PathBuf};
use std::process::Command;

use kanban_core::api::BoardRef;
use kanban_core::config::BoardConfig;
use kanban_core::discover::{self, Env, Found};

pub fn home() -> Option<PathBuf> {
    std::env::var_os("HOME").map(PathBuf::from)
}

/// `$XDG_CONFIG_HOME/kanban/config.yaml`, иначе `~/.config/kanban/config.yaml`.
pub fn global_config() -> Option<PathBuf> {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| home().map(|h| h.join(".config")))?;
    Some(base.join("kanban").join("config.yaml"))
}

pub struct Selected {
    pub config: BoardConfig,
    pub source: PathBuf,
}

impl Selected {
    pub fn board_ref(&self) -> BoardRef {
        BoardRef {
            config: self.source.clone(),
            board_id: self.config.board_id.clone(),
        }
    }
}

/// Доски для cwd (D11, D16). Предупреждения о пропущенных `.kanban` — в stderr.
pub fn boards(cwd: &Path) -> Result<Vec<Found>, String> {
    let home = home();
    let global = global_config();
    let env = Env {
        home: home.as_deref(),
        global_config: global.as_deref(),
    };
    let found = discover::discover(cwd, &env).map_err(|e| e.to_string())?;
    for (path, reason) in &found.skipped {
        eprintln!("warning: {}: {reason}", path.display());
    }
    Ok(found.boards)
}

/// Одна доска: единственная найденная или выбранная `--board`.
pub fn select(cwd: &Path, wanted: Option<&str>) -> Result<Selected, String> {
    let boards = boards(cwd)?;
    let ids = || {
        boards
            .iter()
            .map(|b| b.config.board_id.as_str())
            .collect::<Vec<_>>()
            .join(", ")
    };
    let found = match wanted {
        Some(id) => boards
            .iter()
            .find(|b| b.config.board_id == id || b.config.title.as_deref() == Some(id))
            .ok_or_else(|| format!("доски '{id}' нет среди найденных: {}", ids()))?,
        None => match boards.as_slice() {
            [] => {
                return Err(format!(
                    "для {} доска не найдена: нет .kanban в корне проекта и записи в config.yaml (kanban init)",
                    cwd.display()
                ));
            }
            [one] => one,
            _ => return Err(format!("найдено несколько досок, укажи --board: {}", ids())),
        },
    };
    Ok(Selected {
        config: found.config.clone(),
        source: found.source.clone(),
    })
}

fn git(cwd: &Path, args: &[&str]) -> Option<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(args)
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    (out.status.success() && !text.is_empty()).then_some(text)
}

pub fn current_branch(cwd: &Path) -> Option<String> {
    git(cwd, &["rev-parse", "--abbrev-ref", "HEAD"]).filter(|b| b != "HEAD")
}

pub fn common_dir(cwd: &Path) -> Option<PathBuf> {
    git(
        cwd,
        &["rev-parse", "--path-format=absolute", "--git-common-dir"],
    )
    .map(|p| std::fs::canonicalize(&p).unwrap_or_else(|_| p.into()))
}

/// D10/D19: `<CLAUDE_CODE_SESSION_ID>@<ветка>`, без сессии — `<user.name> <user.email>@<ветка>`.
pub fn actor(cwd: &Path) -> String {
    let branch = current_branch(cwd).unwrap_or_else(|| "-".into());
    if let Some(session) = std::env::var("CLAUDE_CODE_SESSION_ID")
        .ok()
        .filter(|s| !s.is_empty())
    {
        return format!("{session}@{branch}");
    }
    let name = git(cwd, &["config", "user.name"])
        .unwrap_or_else(|| std::env::var("USER").unwrap_or_default());
    match git(cwd, &["config", "user.email"]) {
        Some(email) => format!("{name} <{email}>@{branch}"),
        None => format!("{name}@{branch}"),
    }
}

/// D33: в терминале herdr-core (`$HC_TERMINAL_ID`) — метки `kanban.card` и `kanban.board`.
/// Вне herdr — `Ok(false)`, `hc` не вызывается.
pub fn terminal_label(card: &str, board_id: &str) -> Result<bool, String> {
    let Some(terminal) = std::env::var("HC_TERMINAL_ID")
        .ok()
        .filter(|t| !t.is_empty())
    else {
        return Ok(false);
    };
    let out = Command::new("hc")
        .args(["label", &terminal])
        .arg(format!("kanban.card={card}"))
        .arg(format!("kanban.board={board_id}"))
        .output()
        .map_err(|e| format!("hc: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_owned());
    }
    Ok(true)
}

/// Корень, где `kanban init` кладёт `.kanban`: main-checkout (D22) или cwd вне git.
pub fn project_root(cwd: &Path) -> PathBuf {
    discover::project_root(cwd)
}

pub fn git_commit(folder: &Path, file: &Path, message: &str) -> Result<bool, String> {
    let run = |args: &[&str]| {
        Command::new("git")
            .arg("-C")
            .arg(folder)
            .args(args)
            .output()
            .map_err(|e| format!("git: {e}"))
    };
    let file_arg = file.to_string_lossy();
    let diff = run(&["status", "--porcelain", "--", &file_arg])?;
    if String::from_utf8_lossy(&diff.stdout).trim().is_empty() {
        return Ok(false);
    }
    for args in [
        vec!["add", "--", &file_arg],
        vec!["commit", "-q", "-m", message, "--", &file_arg],
    ] {
        let out = run(&args)?;
        if !out.status.success() {
            return Err(format!(
                "git {}: {}",
                args[0],
                String::from_utf8_lossy(&out.stderr).trim()
            ));
        }
    }
    Ok(true)
}
