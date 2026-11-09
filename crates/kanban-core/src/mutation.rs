//! Что записывает переход: операция, поле, old/new — строки `events` (D4).

use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Op {
    Take,
    Ready,
    Unready,
    Reset,
    Done,
    Diverge,
    Block,
    Unblock,
    AcceptanceAdd,
    AcceptanceMet,
    AcceptanceClear,
    Add,
    Edit,
    DomainEdit,
    MetaEdit,
    /// Дозаполнение `default` полей доски у карточек без ключа (D32); не команда клиента.
    Backfill,
}

impl Op {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Take => "take",
            Self::Ready => "ready",
            Self::Unready => "unready",
            Self::Reset => "reset",
            Self::Done => "done",
            Self::Diverge => "diverge",
            Self::Block => "block",
            Self::Unblock => "unblock",
            Self::AcceptanceAdd => "acceptance-add",
            Self::AcceptanceMet => "acceptance-met",
            Self::AcceptanceClear => "acceptance-clear",
            Self::Add => "add",
            Self::Edit => "edit",
            Self::DomainEdit => "domain-edit",
            Self::MetaEdit => "meta-edit",
            Self::Backfill => "backfill",
        }
    }
}

/// Поле карточки, которое меняет одно событие (`events.field`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", tag = "kind", content = "name")]
pub enum Field {
    /// Новая карточка: `new` — вся карточка.
    Created,
    Status,
    Branch,
    Note,
    Title,
    BlockedBy,
    Acceptance,
    /// Ключ из `fields` доски.
    Custom(String),
    /// Ручное поле записи `domains[]`: `domains.<key>.<name>`.
    Domain(String),
    /// Ключ `meta`: `meta.<name>`.
    Meta(String),
}

impl Field {
    pub fn name(&self) -> &str {
        match self {
            Self::Created => "*",
            Self::Status => "status",
            Self::Branch => "branch",
            Self::Note => "note",
            Self::Title => "title",
            Self::BlockedBy => "blocked_by",
            Self::Acceptance => "acceptance",
            Self::Custom(name) | Self::Domain(name) | Self::Meta(name) => name,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Change {
    pub task_id: String,
    pub field: Field,
    pub old: Value,
    pub new: Value,
}
