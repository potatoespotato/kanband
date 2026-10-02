use serde::Serialize;
use serde_json::Value;

use crate::model::{AcceptanceItem, Board, Status, Task};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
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
        }
    }
}

/// Поле карточки, которое меняет одно событие (`events.field`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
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
            Self::Custom(name) => name,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Change {
    pub task_id: String,
    pub field: Field,
    pub old: Value,
    pub new: Value,
}

/// Результат перехода: что меняется и сводка для журнала и коммита дампа.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Mutation {
    pub op: Op,
    pub summary: String,
    pub changes: Vec<Change>,
}

fn to_value<T: Serialize>(value: &T) -> Value {
    serde_json::to_value(value).expect("model types serialize to JSON")
}

/// Накопитель изменений одной карточки: пишет `old` из снимка, `new` из аргумента.
pub(crate) struct Diff<'a> {
    task: &'a Task,
    changes: Vec<Change>,
}

impl<'a> Diff<'a> {
    pub(crate) fn new(task: &'a Task) -> Self {
        Self {
            task,
            changes: Vec::new(),
        }
    }

    fn push(&mut self, field: Field, old: Value, new: Value) -> &mut Self {
        if old != new {
            self.changes.push(Change {
                task_id: self.task.id.clone(),
                field,
                old,
                new,
            });
        }
        self
    }

    pub(crate) fn status(&mut self, new: Status) -> &mut Self {
        self.push(Field::Status, to_value(&self.task.status), to_value(&new))
    }

    pub(crate) fn branch(&mut self, new: Option<&str>) -> &mut Self {
        self.push(Field::Branch, to_value(&self.task.branch), to_value(&new))
    }

    pub(crate) fn note(&mut self, new: &str) -> &mut Self {
        self.push(Field::Note, to_value(&self.task.note), to_value(&new))
    }

    pub(crate) fn title(&mut self, new: &str) -> &mut Self {
        self.push(Field::Title, to_value(&self.task.title), to_value(&new))
    }

    pub(crate) fn blocked_by(&mut self, new: &[String]) -> &mut Self {
        self.push(
            Field::BlockedBy,
            to_value(&self.task.blocked_by),
            to_value(&new),
        )
    }

    pub(crate) fn acceptance(&mut self, new: Option<&[AcceptanceItem]>) -> &mut Self {
        self.push(
            Field::Acceptance,
            to_value(&self.task.acceptance),
            to_value(&new),
        )
    }

    pub(crate) fn custom(&mut self, name: &str, new: Value) -> &mut Self {
        let old = self.task.fields.get(name).cloned().unwrap_or(Value::Null);
        self.push(Field::Custom(name.to_owned()), old, new)
    }

    pub(crate) fn finish(&mut self) -> Vec<Change> {
        std::mem::take(&mut self.changes)
    }
}

pub(crate) fn created(task: &Task) -> Change {
    Change {
        task_id: task.id.clone(),
        field: Field::Created,
        old: Value::Null,
        new: to_value(task),
    }
}

#[derive(Debug, thiserror::Error)]
pub enum ApplyError {
    #[error("{0}: карточки нет в снимке")]
    MissingTask(String),
    #[error("{task_id}: значение поля {field} не читается: {source}")]
    BadValue {
        task_id: String,
        field: String,
        source: serde_json::Error,
    },
}

impl Board {
    /// Применяет изменения к снимку. Демон делает то же в SQL; здесь — для
    /// валидации состояния «после» и для тестов.
    pub fn apply(&mut self, mutation: &Mutation) -> Result<(), ApplyError> {
        for change in &mutation.changes {
            self.apply_change(change)?;
        }
        Ok(())
    }

    fn apply_change(&mut self, change: &Change) -> Result<(), ApplyError> {
        let bad = |source| ApplyError::BadValue {
            task_id: change.task_id.clone(),
            field: change.field.name().to_owned(),
            source,
        };
        if change.field == Field::Created {
            let task: Task = serde_json::from_value(change.new.clone()).map_err(bad)?;
            self.tasks.push(task);
            return Ok(());
        }
        let task = self
            .get_mut(&change.task_id)
            .ok_or_else(|| ApplyError::MissingTask(change.task_id.clone()))?;
        let new = change.new.clone();
        match &change.field {
            Field::Created => unreachable!("handled above"),
            Field::Status => task.status = serde_json::from_value(new).map_err(bad)?,
            Field::Branch => task.branch = serde_json::from_value(new).map_err(bad)?,
            Field::Note => task.note = serde_json::from_value(new).map_err(bad)?,
            Field::Title => task.title = serde_json::from_value(new).map_err(bad)?,
            Field::BlockedBy => task.blocked_by = serde_json::from_value(new).map_err(bad)?,
            Field::Acceptance => task.acceptance = serde_json::from_value(new).map_err(bad)?,
            Field::Custom(name) => {
                task.fields.insert(name.clone(), new);
            }
        }
        Ok(())
    }
}
