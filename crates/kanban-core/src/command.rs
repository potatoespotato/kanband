//! Команда клиента: то, что CLI и mod шлют демону, а демон превращает в `Mutation`.

use serde::{Deserialize, Serialize};

use crate::config::BoardRules;
use crate::model::Board;
use crate::mutation::Mutation;
use crate::transitions::{self as tr, Edit, KanbanError, NewTask};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "kebab-case")]
pub enum Command {
    Take {
        id: String,
    },
    Ready {
        id: String,
        branch: String,
    },
    Unready {
        id: String,
    },
    Reset {
        id: String,
    },
    Done {
        id: String,
    },
    Diverge {
        id: String,
        note: String,
    },
    Block {
        id: String,
        label: String,
    },
    Unblock {
        label: String,
    },
    AcceptanceAdd {
        id: String,
        texts: Vec<String>,
    },
    AcceptanceMet {
        id: String,
        index: usize,
        check: String,
    },
    AcceptanceClear {
        id: String,
    },
    Add {
        task: NewTask,
    },
    Edit {
        id: String,
        edit: Edit,
    },
}

impl Command {
    pub fn run(&self, board: &Board, rules: &BoardRules) -> Result<Mutation, KanbanError> {
        match self {
            Self::Take { id } => tr::take(board, id),
            Self::Ready { id, branch } => tr::ready(board, rules, id, branch),
            Self::Unready { id } => tr::unready(board, id),
            Self::Reset { id } => tr::reset(board, id),
            Self::Done { id } => tr::done(board, id),
            Self::Diverge { id, note } => tr::diverge(board, rules, id, note),
            Self::Block { id, label } => tr::block(board, id, label),
            Self::Unblock { label } => tr::unblock(board, label),
            Self::AcceptanceAdd { id, texts } => tr::acceptance_add(board, id, texts),
            Self::AcceptanceMet { id, index, check } => {
                tr::acceptance_met(board, id, *index, check)
            }
            Self::AcceptanceClear { id } => tr::acceptance_clear(board, id),
            Self::Add { task } => tr::add(board, rules, task.clone()),
            Self::Edit { id, edit } => tr::edit(board, rules, id, edit.clone()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_format_is_tagged_by_op() {
        let cmd = Command::AcceptanceMet {
            id: "a-1".into(),
            index: 2,
            check: "t.py::x".into(),
        };
        let text = serde_json::to_string(&cmd).unwrap();
        assert_eq!(
            text,
            r#"{"op":"acceptance-met","id":"a-1","index":2,"check":"t.py::x"}"#
        );
        assert_eq!(serde_json::from_str::<Command>(&text).unwrap(), cmd);
    }
}
