use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Todo,
    InProgress,
    ToMerge,
    Done,
    Divergence,
}

impl Status {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Todo => "todo",
            Self::InProgress => "in_progress",
            Self::ToMerge => "to_merge",
            Self::Done => "done",
            Self::Divergence => "divergence",
        }
    }

    /// `done` и `divergence`: работы по карточке больше нет.
    pub fn is_closed(self) -> bool {
        matches!(self, Self::Done | Self::Divergence)
    }
}

impl std::fmt::Display for Status {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AcceptanceState {
    Open,
    Met,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcceptanceItem {
    pub text: String,
    pub check: Option<String>,
    pub state: AcceptanceState,
}

impl AcceptanceItem {
    pub fn open(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            check: None,
            state: AcceptanceState::Open,
        }
    }
}

/// Карточка: общее ядро + `fields` доски (D5).
///
/// `acceptance: None` — поля нет вовсе (карточка старше гейта), `Some(vec![])` —
/// черновик пуст. Инварианты различают эти случаи.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Task {
    pub id: String,
    pub domain: String,
    pub title: String,
    pub status: Status,
    pub blocked_by: Vec<String>,
    #[serde(default)]
    pub branch: Option<String>,
    #[serde(default)]
    pub note: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub acceptance: Option<Vec<AcceptanceItem>>,
    #[serde(flatten)]
    pub fields: Map<String, Value>,
}

impl Task {
    pub fn repo(&self) -> Option<&str> {
        self.fields.get("repo").and_then(Value::as_str)
    }
}

/// Снимок доски, над которым считаются переходы и инварианты.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Board {
    pub tasks: Vec<Task>,
    /// `epic:<name>` → описание; метка `blocked_by`, которую снимает только `unblock`.
    pub epics: BTreeMap<String, String>,
}

impl Board {
    pub fn get(&self, id: &str) -> Option<&Task> {
        self.tasks.iter().find(|t| t.id == id)
    }

    pub fn get_mut(&mut self, id: &str) -> Option<&mut Task> {
        self.tasks.iter_mut().find(|t| t.id == id)
    }

    pub fn dependents<'a>(&'a self, label: &'a str) -> impl Iterator<Item = &'a Task> + 'a {
        self.tasks
            .iter()
            .filter(move |t| t.blocked_by.iter().any(|b| b == label))
    }
}
