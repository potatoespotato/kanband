#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum KanbanError {
    #[error("карточка '{0}' не найдена")]
    NotFound(String),
    /// Предусловие перехода не выполнено.
    #[error("{0}")]
    Rejected(String),
    #[error("конфиг доски: {0}")]
    Config(String),
    /// Запись нарушила ограничение схемы: CHECK, FK или триггер.
    #[error("{0}")]
    Invariant(String),
}

pub type Result<T> = std::result::Result<T, KanbanError>;

pub(crate) fn reject<T>(message: impl Into<String>) -> Result<T> {
    Err(KanbanError::Rejected(message.into()))
}
