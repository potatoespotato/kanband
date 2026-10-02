//! Инварианты доски — общая часть `validate_kanban` (`repka-back-fastapi/scripts/docs_status.py:306`).
//!
//! Проверки refs по файлам сюда не входят: это валидаторы доски (D6, D23).

use std::collections::HashSet;

use crate::model::{AcceptanceItem, AcceptanceState, Board, Status, Task};

/// Номера незакрытых пунктов: `#1`, `#3`.
pub fn unmet_labels(items: &[AcceptanceItem]) -> Vec<String> {
    items
        .iter()
        .enumerate()
        .filter(|(_, item)| item.state != AcceptanceState::Met)
        .map(|(n, _)| format!("#{}", n + 1))
        .collect()
}

/// Ошибки инвариантов; пустой список — доска цела.
///
/// Для доски вне БД: файл перед `import` и `/validate` (D27). В хранилище те же
/// инварианты держит схема.
pub fn validate(board: &Board) -> Vec<String> {
    let mut errors = Vec::new();
    let mut ids = HashSet::new();
    for t in &board.tasks {
        if !ids.insert(t.id.as_str()) {
            errors.push(format!("дубль id: {}", t.id));
        }
    }
    let closed: HashSet<&str> = board
        .tasks
        .iter()
        .filter(|t| t.status.is_closed())
        .map(|t| t.id.as_str())
        .collect();
    for t in &board.tasks {
        check_blocked_by(board, t, &ids, &closed, &mut errors);
        check_acceptance(t, &mut errors);
        if t.status == Status::ToMerge && t.branch.as_deref().is_none_or(str::is_empty) {
            errors.push(format!("{}: status=to_merge без branch", t.id));
        }
    }
    errors
}

fn check_blocked_by(
    board: &Board,
    t: &Task,
    ids: &HashSet<&str>,
    closed: &HashSet<&str>,
    errors: &mut Vec<String>,
) {
    for b in &t.blocked_by {
        if b.starts_with("epic:") {
            if !board.epics.contains_key(b) {
                errors.push(format!("{}: неизвестный эпик {b}", t.id));
            }
        } else if !ids.contains(b.as_str()) {
            errors.push(format!(
                "{}: blocked_by ссылается на несуществующий {b}",
                t.id
            ));
        } else if closed.contains(b.as_str()) {
            errors.push(format!("{}: blocked_by содержит закрытую {b}", t.id));
        }
    }
}

fn check_acceptance(t: &Task, errors: &mut Vec<String>) {
    let Some(items) = &t.acceptance else {
        if t.status == Status::ToMerge {
            errors.push(format!("{}: status=to_merge без acceptance", t.id));
        }
        return;
    };
    for (n, item) in items.iter().enumerate().map(|(i, item)| (i + 1, item)) {
        if item.text.trim().is_empty() {
            errors.push(format!("{}: acceptance #{n} без формулировки", t.id));
        }
        let has_check = item.check.as_deref().is_some_and(|c| !c.trim().is_empty());
        match item.state {
            AcceptanceState::Met if !has_check => {
                errors.push(format!("{}: acceptance #{n} закрыт без check", t.id));
            }
            AcceptanceState::Open if item.check.is_some() => {
                errors.push(format!(
                    "{}: acceptance #{n} открыт, но несёт check={:?}",
                    t.id, item.check
                ));
            }
            _ => {}
        }
    }
    let unmet = unmet_labels(items);
    if t.status == Status::ToMerge && (items.is_empty() || !unmet.is_empty()) {
        let detail = if items.is_empty() {
            "список пуст".to_owned()
        } else {
            unmet.join(", ")
        };
        errors.push(format!(
            "{}: status=to_merge с незакрытым acceptance ({detail})",
            t.id
        ));
    }
    if t.status == Status::Todo && unmet.len() != items.len() {
        errors.push(format!(
            "{}: status=todo, но acceptance содержит закрытые пункты (reset их снимает)",
            t.id
        ));
    }
}
