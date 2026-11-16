//! Команда клиента: то, что CLI и mod шлют демону. Выполняет её `store::Store`.

use serde::{Deserialize, Serialize};

use serde_json::{Map, Value};

use crate::fields::{Edit, NewTask};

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
    /// Без `id` — метка снимается со всех карточек; с `id` — только с этой.
    Unblock {
        label: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        id: Option<String>,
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
    /// Ручные поля записи `domains[]`: title, key_gap, hub и прочие, кроме вычисляемых.
    DomainEdit {
        key: String,
        set: Map<String, Value>,
    },
    /// Ключи `meta`, кроме `epics`.
    MetaEdit {
        set: Map<String, Value>,
    },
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
