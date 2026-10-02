//! Протокол демона: HTTP/1.1 на Unix socket, POST + JSON на каждом маршруте.
//!
//! | Маршрут | Тело | Ответ |
//! |---|---|---|
//! | `/health` | — | `{"ok": true}` |
//! | `/mutate` | `MutateRequest` | `Mutated` |
//! | `/board` | `BoardRequest` | `BoardDump` |
//! | `/task` | `TaskRequest` | карточка (`Value`) |
//! | `/tasks` | `TasksRequest` | `Vec<Value>` |
//! | `/events` | `EventsRequest` | `Events` (long-poll) |
//! | `/create` | `CreateRequest` | `Mutated` |
//! | `/import` | `ImportRequest` | `Mutated` |
//! | `/export` | `BoardRequest` | `Exported` |
//! | `/validate` | `BoardRequest` | `Validated` |
//!
//! Ошибка — статус ≠ 200 и `ApiError`.

use std::collections::BTreeMap;
use std::path::PathBuf;

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::command::Command;

/// Доска в запросе — путь к её конфигу; демон сам читает `.kanban` (этап 3, п.1).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BoardRef {
    /// `.kanban` или глобальный `config.yaml`.
    pub config: PathBuf,
    /// Нужен, когда `config` — глобальный файл с несколькими досками.
    pub board_id: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MutateRequest {
    #[serde(flatten)]
    pub board: BoardRef,
    pub actor: String,
    pub command: Command,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Mutated {
    pub summary: String,
    pub first_seq: i64,
    pub last_seq: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BoardRequest {
    #[serde(flatten)]
    pub board: BoardRef,
}

/// Дамп в формате `tasks.json` + курсор, с которого слушать `/events` + время карточек по id.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BoardDump {
    pub seq: i64,
    pub dump: Value,
    #[serde(default)]
    pub times: BTreeMap<String, TaskTimes>,
}

/// Время карточки. В дамп не входит: дамп уходит в git (D2), время дало бы шум в диффе.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TaskTimes {
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaskRequest {
    #[serde(flatten)]
    pub board: BoardRef,
    pub id: String,
}

/// Фильтр списка; условия через И, выполняются в SQL.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TasksRequest {
    #[serde(flatten)]
    pub board: BoardRef,
    #[serde(default)]
    pub status: Option<crate::model::Status>,
    #[serde(default)]
    pub domain: Option<String>,
    #[serde(default)]
    pub fields: Vec<(String, String)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EventsRequest {
    #[serde(flatten)]
    pub board: BoardRef,
    pub since: i64,
    /// Сколько ждать новых событий; 0 — ответить сразу.
    #[serde(default)]
    pub timeout_ms: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Events {
    pub events: Vec<Value>,
    /// Курсор для следующего запроса.
    pub last_seq: i64,
}

/// Пустая доска в хранилище из `.kanban` (`kanban init`); `title` — из конфига.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CreateRequest {
    #[serde(flatten)]
    pub board: BoardRef,
    pub actor: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImportRequest {
    #[serde(flatten)]
    pub board: BoardRef,
    pub actor: String,
    /// Содержимое `tasks.json`.
    pub text: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Exported {
    /// Текст дампа; файл пишет клиент (`kanban export`).
    pub text: String,
    /// Куда писать: `folder` + `export` из конфига.
    pub path: Option<PathBuf>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Validated {
    pub errors: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ErrorKind {
    /// Предусловие перехода не выполнено.
    Rejected,
    NotFound,
    /// После записи доска нарушила бы инварианты.
    Invalid,
    /// Валидатор доски отказал или не уложился в таймаут.
    Validator,
    /// Повторы по `version` исчерпаны.
    Conflict,
    Config,
    BadRequest,
    Internal,
}

#[derive(Debug, Clone, Serialize, Deserialize, thiserror::Error)]
#[error("{message}")]
pub struct ApiError {
    pub kind: ErrorKind,
    pub message: String,
}
