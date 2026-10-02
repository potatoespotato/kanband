//! Внешний контракт: настоящие доски, которые прошли `validate_kanban` в Python,
//! читаются моделью и проходят `validate` без ошибок.
//!
//! `KANBAN_REAL_BOARDS=path1:path2 cargo test --test real_boards`; без переменной — пропуск.

use kanban_core::validate::validate;
use kanban_core::{Board, Task};
use serde_json::Value;

#[test]
fn real_boards_load_and_validate() {
    let Ok(paths) = std::env::var("KANBAN_REAL_BOARDS") else {
        eprintln!("KANBAN_REAL_BOARDS не задан — пропуск");
        return;
    };
    for path in paths.split(':') {
        let doc: Value = serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let tasks: Vec<Task> = serde_json::from_value(doc["tasks"].clone()).unwrap();
        let epics = doc["meta"]["epics"]
            .as_object()
            .map(|m| {
                m.iter()
                    .map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_owned()))
                    .collect()
            })
            .unwrap_or_default();
        let board = Board { tasks, epics };
        let errors = validate(&board);
        assert!(errors.is_empty(), "{path}: {errors:#?}");
        eprintln!("{path}: {} карточек, 0 ошибок", board.tasks.len());
    }
}
