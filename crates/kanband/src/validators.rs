//! Валидаторы доски (D23, D26): внешняя команда на каждую изменённую карточку.
//!
//! stdin — JSON:
//! - `mode: "mutation"`: `board_id, op, task_before, task_after, changes`;
//! - `mode: "board"` (`/validate`, D27): `board_id, tasks`.
//!
//! exit 0 — проверка пройдена; иначе отказ, причина — stderr.

use std::process::Stdio;
use std::time::Duration;

use kanban_core::Board;
use kanban_core::config::{BoardConfig, Validator};
use kanban_core::store::Prepared;
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio::task::JoinSet;

/// Все проверки мутации параллельно: по вызову на затронутую карточку и валидатор.
pub async fn check_mutation(config: &BoardConfig, prepared: &Prepared) -> Result<(), Vec<String>> {
    let mut jobs = JoinSet::new();
    for (id, before) in &prepared.before {
        let changes: Vec<_> = prepared
            .changes
            .iter()
            .filter(|c| &c.task_id == id)
            .collect();
        let input = json!({
            "mode": "mutation",
            "board_id": config.board_id,
            "op": prepared.op,
            "task_before": before,
            "task_after": prepared.after.get(id),
            "changes": changes,
        });
        for validator in &config.rules.validators {
            jobs.spawn(run(
                validator.clone(),
                config.folder.clone(),
                input.clone(),
                id.clone(),
            ));
        }
    }
    collect(jobs).await
}

/// Проверка всей доски: один вызов на валидатор.
pub async fn check_board(config: &BoardConfig, board: &Board) -> Result<(), Vec<String>> {
    let input = json!({ "mode": "board", "board_id": config.board_id, "tasks": board.tasks });
    let mut jobs = JoinSet::new();
    for validator in &config.rules.validators {
        jobs.spawn(run(
            validator.clone(),
            config.folder.clone(),
            input.clone(),
            "*".to_owned(),
        ));
    }
    collect(jobs).await
}

async fn collect(mut jobs: JoinSet<Result<(), String>>) -> Result<(), Vec<String>> {
    let mut errors = Vec::new();
    while let Some(done) = jobs.join_next().await {
        match done {
            Ok(Ok(())) => {}
            Ok(Err(e)) => errors.push(e),
            Err(e) => errors.push(format!("валидатор упал: {e}")),
        }
    }
    errors.sort();
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors)
    }
}

async fn run(
    validator: Validator,
    cwd: std::path::PathBuf,
    input: Value,
    scope: String,
) -> Result<(), String> {
    let name = validator.command.join(" ");
    let Some((program, args)) = validator.command.split_first() else {
        return Err("валидатор с пустой command".into());
    };
    let mut child = Command::new(program)
        .args(args)
        .current_dir(&cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("{scope}: валидатор `{name}` не запустился: {e}"))?;
    let mut stdin = child.stdin.take().expect("stdin piped");
    let body = serde_json::to_vec(&input).expect("JSON serializes");
    let wait = async move {
        // Валидатор может не читать stdin: обрыв канала не ошибка.
        let _ = stdin.write_all(&body).await;
        drop(stdin);
        child.wait_with_output().await
    };
    match tokio::time::timeout(Duration::from_millis(validator.timeout_ms), wait).await {
        Err(_) => Err(format!(
            "{scope}: валидатор `{name}` не уложился в {} ms",
            validator.timeout_ms
        )),
        Ok(Err(e)) => Err(format!("{scope}: валидатор `{name}`: {e}")),
        Ok(Ok(out)) if out.status.success() => Ok(()),
        Ok(Ok(out)) => {
            let reason = String::from_utf8_lossy(&out.stderr).trim().to_owned();
            Err(format!(
                "{scope}: {}",
                if reason.is_empty() {
                    format!("`{name}` отказал ({})", out.status)
                } else {
                    reason
                }
            ))
        }
    }
}
