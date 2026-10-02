//! Переходы доски — порт `apply_*` из `scripts/kanban.py` (`:181-423`, обе доски).
//!
//! Функции чистые: читают снимок, возвращают `Mutation`. Запись делает демон.

use serde_json::{Map, Value};

use crate::config::BoardRules;
use crate::model::{AcceptanceItem, AcceptanceState, Board, Status, Task};
use crate::mutation::{Diff, Mutation, Op, created};

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum KanbanError {
    #[error("карточка '{0}' не найдена")]
    NotFound(String),
    #[error("{0}")]
    Rejected(String),
    #[error("конфиг доски: {0}")]
    Config(String),
}

type Result<T> = std::result::Result<T, KanbanError>;

fn reject<T>(message: impl Into<String>) -> Result<T> {
    Err(KanbanError::Rejected(message.into()))
}

fn find<'a>(board: &'a Board, id: &str) -> Result<&'a Task> {
    board
        .get(id)
        .ok_or_else(|| KanbanError::NotFound(id.to_owned()))
}

fn mutation(op: Op, summary: String, changes: Vec<crate::mutation::Change>) -> Mutation {
    Mutation {
        op,
        summary,
        changes,
    }
}

pub fn take(board: &Board, id: &str) -> Result<Mutation> {
    let t = find(board, id)?;
    if t.status != Status::Todo {
        return reject(format!(
            "{id}: status='{}', взять можно только 'todo'",
            t.status
        ));
    }
    if !t.blocked_by.is_empty() {
        return reject(format!("{id}: заблокирована ({})", t.blocked_by.join(", ")));
    }
    let changes = Diff::new(t).status(Status::InProgress).finish();
    Ok(mutation(Op::Take, format!("take {id}"), changes))
}

/// `in_progress` → `to_merge`. Блокеры зависимых снимает только `done`, после мержа.
pub fn ready(board: &Board, rules: &BoardRules, id: &str, branch: &str) -> Result<Mutation> {
    let t = find(board, id)?;
    if t.status != Status::InProgress {
        return reject(format!(
            "{id}: status='{}', в to_merge едет только 'in_progress'",
            t.status
        ));
    }
    let integration = rules
        .integration_branch(t.repo())
        .map_err(KanbanError::Config)?;
    if branch.is_empty() || branch == integration {
        return reject(format!("{id}: ветка '{branch}' не годится для мержа"));
    }
    let items = t.acceptance.as_deref().unwrap_or_default();
    if items.is_empty() {
        return reject(format!(
            "{id}: acceptance пуст — критерии готовности заводятся до кода (kanban acceptance-add {id} --text '…')"
        ));
    }
    let unmet = unmet_labels(items);
    if !unmet.is_empty() {
        return reject(format!(
            "{id}: пункты acceptance не закрыты: {} — либо доделать, либо вынести решение пользователю \
             (карточкой пункт не закрывается)",
            unmet.join(", ")
        ));
    }
    let changes = Diff::new(t)
        .status(Status::ToMerge)
        .branch(Some(branch))
        .finish();
    Ok(mutation(
        Op::Ready,
        format!("ready {id} ({branch})"),
        changes,
    ))
}

/// `to_merge` → `in_progress`: мерж не прошёл. `branch` сохраняется.
pub fn unready(board: &Board, id: &str) -> Result<Mutation> {
    let t = find(board, id)?;
    if t.status != Status::ToMerge {
        return reject(format!(
            "{id}: status='{}', unready снимает только 'to_merge'",
            t.status
        ));
    }
    let changes = Diff::new(t).status(Status::InProgress).finish();
    Ok(mutation(Op::Unready, format!("unready {id}"), changes))
}

/// `in_progress`/`to_merge` → `todo`: ветка затирается, закрытия acceptance снимаются, тексты остаются.
pub fn reset(board: &Board, id: &str) -> Result<Mutation> {
    let t = find(board, id)?;
    if !matches!(t.status, Status::InProgress | Status::ToMerge) {
        return reject(format!(
            "{id}: status='{}', вернуть в todo можно из in_progress/to_merge",
            t.status
        ));
    }
    let reopened: Option<Vec<AcceptanceItem>> = t.acceptance.as_ref().map(|items| {
        items
            .iter()
            .map(|item| AcceptanceItem::open(item.text.clone()))
            .collect()
    });
    let changes = Diff::new(t)
        .status(Status::Todo)
        .branch(None)
        .acceptance(reopened.as_deref())
        .finish();
    Ok(mutation(Op::Reset, format!("reset {id}"), changes))
}

/// Закрыть карточку и снять её id из `blocked_by` всех зависимых.
pub fn done(board: &Board, id: &str) -> Result<Mutation> {
    let t = find(board, id)?;
    if t.status.is_closed() {
        return reject(format!("{id}: уже закрыта (status='{}')", t.status));
    }
    let mut changes = Diff::new(t).status(Status::Done).finish();
    changes.extend(remove_label(board, id));
    Ok(mutation(Op::Done, format!("close {id}"), changes))
}

/// `todo`/`in_progress` → `divergence`. Зависимых не разблокирует: кода, которого они ждут, не будет.
pub fn diverge(board: &Board, rules: &BoardRules, id: &str, note: &str) -> Result<Mutation> {
    let t = find(board, id)?;
    if !matches!(t.status, Status::Todo | Status::InProgress) {
        return reject(format!(
            "{id}: status='{}', в divergence уходит только 'todo'/'in_progress'",
            t.status
        ));
    }
    if note.trim().is_empty() {
        return reject(format!(
            "{id}: --note обязателен — divergence без обоснования не заводим"
        ));
    }
    let dependents: Vec<&str> = board.dependents(id).map(|d| d.id.as_str()).collect();
    if !dependents.is_empty() {
        return reject(format!(
            "{id}: блокирует {} — divergence зависимые не разблокирует, снимите метку явно (unblock {id})",
            dependents.join(", ")
        ));
    }
    let mut diff = Diff::new(t);
    diff.status(Status::Divergence).branch(None).note(note);
    for (name, value) in &rules.on_diverge.set_fields {
        diff.custom(name, value.clone());
    }
    Ok(mutation(
        Op::Diverge,
        format!("diverge {id}"),
        diff.finish(),
    ))
}

pub fn block(board: &Board, id: &str, label: &str) -> Result<Mutation> {
    let t = find(board, id)?;
    if !label.starts_with("epic:") {
        find(board, label)?;
    }
    if t.blocked_by.iter().any(|b| b == label) {
        return reject(format!("{id}: уже заблокирована меткой '{label}'"));
    }
    let mut blocked_by = t.blocked_by.clone();
    blocked_by.push(label.to_owned());
    let changes = Diff::new(t).blocked_by(&blocked_by).finish();
    Ok(mutation(
        Op::Block,
        format!("block {id} by {label}"),
        changes,
    ))
}

pub fn unblock(board: &Board, label: &str) -> Result<Mutation> {
    let changes = remove_label(board, label);
    if changes.is_empty() {
        return reject(format!("'{label}' не встречается ни в одном blocked_by"));
    }
    Ok(mutation(Op::Unblock, format!("unblock {label}"), changes))
}

fn remove_label(board: &Board, label: &str) -> Vec<crate::mutation::Change> {
    board
        .dependents(label)
        .flat_map(|t| {
            let kept: Vec<String> = t
                .blocked_by
                .iter()
                .filter(|b| *b != label)
                .cloned()
                .collect();
            Diff::new(t).blocked_by(&kept).finish()
        })
        .collect()
}

/// Черновик acceptance правится только до `ready`: дальше список — предмет вердикта мерж-агента.
fn acceptance_draft<'a>(board: &'a Board, id: &str) -> Result<(&'a Task, Vec<AcceptanceItem>)> {
    let t = find(board, id)?;
    if !matches!(t.status, Status::Todo | Status::InProgress) {
        return reject(format!(
            "{id}: status='{}', acceptance правится только в todo/in_progress",
            t.status
        ));
    }
    Ok((t, t.acceptance.clone().unwrap_or_default()))
}

pub fn acceptance_add(board: &Board, id: &str, texts: &[String]) -> Result<Mutation> {
    let (t, mut items) = acceptance_draft(board, id)?;
    let clean: Vec<&str> = texts.iter().map(|s| s.trim()).collect();
    if clean.is_empty() || clean.iter().any(|s| s.is_empty()) {
        return reject(format!("{id}: пустой критерий — формулировка обязательна"));
    }
    let mut dupes: Vec<&str> = clean
        .iter()
        .copied()
        .filter(|s| items.iter().any(|i| i.text == *s))
        .collect();
    dupes.sort_unstable();
    dupes.dedup();
    if !dupes.is_empty() {
        return reject(format!("{id}: критерий уже заведён: {}", dupes.join("; ")));
    }
    items.extend(clean.iter().map(|s| AcceptanceItem::open(*s)));
    let changes = Diff::new(t).acceptance(Some(&items)).finish();
    Ok(mutation(
        Op::AcceptanceAdd,
        format!("acceptance {id} (+{})", clean.len()),
        changes,
    ))
}

/// Закрыть пункт доказательством: nodeid теста или `file:line`. `index` — с 1.
pub fn acceptance_met(board: &Board, id: &str, index: usize, check: &str) -> Result<Mutation> {
    let t = find(board, id)?;
    let mut items = t.acceptance.clone().unwrap_or_default();
    if items.is_empty() {
        return reject(format!("{id}: acceptance пуст — нечего закрывать"));
    }
    if !(1..=items.len()).contains(&index) {
        return reject(format!(
            "{id}: критерия #{index} нет (всего {})",
            items.len()
        ));
    }
    let check = check.trim();
    if check.is_empty() {
        return reject(format!(
            "{id}: --check обязателен — критерий закрывается доказательством, не словом"
        ));
    }
    let item = &mut items[index - 1];
    item.check = Some(check.to_owned());
    item.state = AcceptanceState::Met;
    let changes = Diff::new(t).acceptance(Some(&items)).finish();
    Ok(mutation(
        Op::AcceptanceMet,
        format!("acceptance {id} (#{index} met)"),
        changes,
    ))
}

pub fn acceptance_clear(board: &Board, id: &str) -> Result<Mutation> {
    let (t, items) = acceptance_draft(board, id)?;
    if items.is_empty() {
        return reject(format!("{id}: acceptance уже пуст"));
    }
    let changes = Diff::new(t).acceptance(Some(&[])).finish();
    Ok(mutation(
        Op::AcceptanceClear,
        format!("acceptance {id} (clear)"),
        changes,
    ))
}

#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct NewTask {
    pub domain: String,
    pub title: String,
    pub status: Option<Status>,
    pub note: String,
    pub blocked_by: Vec<String>,
    pub fields: Map<String, Value>,
}

/// Новая карточка с id `<domain>-<max+1>`. Поля доски — по схеме: default, required, choices.
pub fn add(board: &Board, rules: &BoardRules, new: NewTask) -> Result<Mutation> {
    if new.domain.trim().is_empty() || new.title.trim().is_empty() {
        return reject("add: --domain и --title обязательны");
    }
    let specs = rules
        .fields
        .specs()
        .map_err(|e| KanbanError::Config(e.to_string()))?;
    if let Some(unknown) = new
        .fields
        .keys()
        .find(|k| !specs.iter().any(|(n, _)| n == *k))
    {
        return reject(format!("add: поле '{unknown}' не объявлено в fields доски"));
    }
    for label in &new.blocked_by {
        if !label.starts_with("epic:") {
            find(board, label)?;
        }
    }
    let mut fields = Map::new();
    for (name, spec) in &specs {
        let value = match new.fields.get(name) {
            Some(v) => v.clone(),
            None if spec.required => return reject(format!("add: поле '{name}' обязательно")),
            None => spec.default.clone().unwrap_or(Value::Null),
        };
        check_choice(name, &value, spec.choices.as_deref())?;
        fields.insert(name.clone(), value);
    }
    let id = format!("{}-{}", new.domain, next_number(board, &new.domain));
    let task = Task {
        id: id.clone(),
        domain: new.domain,
        title: new.title,
        status: new.status.unwrap_or(Status::Todo),
        blocked_by: new.blocked_by,
        branch: None,
        note: new.note,
        acceptance: Some(Vec::new()),
        fields,
    };
    Ok(mutation(Op::Add, format!("add {id}"), vec![created(&task)]))
}

fn next_number(board: &Board, domain: &str) -> u64 {
    board
        .tasks
        .iter()
        .filter(|t| t.domain == domain)
        .filter_map(|t| {
            t.id.rsplit_once('-')
                .and_then(|(_, n)| n.parse::<u64>().ok())
        })
        .max()
        .map_or(1, |n| n + 1)
}

fn check_choice(name: &str, value: &Value, choices: Option<&[String]>) -> Result<()> {
    match (choices, value) {
        (Some(choices), Value::String(s)) if !choices.iter().any(|c| c == s) => {
            reject(format!("поле '{name}': '{s}' не из {}", choices.join("/")))
        }
        _ => Ok(()),
    }
}

#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Edit {
    pub title: Option<String>,
    pub note: Option<String>,
    /// Поля доски. Пустая строка у `nullable` поля — `null`.
    pub fields: Map<String, Value>,
}

/// Правка полей, кроме id/domain/status/blocked_by: у них свои переходы.
pub fn edit(board: &Board, rules: &BoardRules, id: &str, edit: Edit) -> Result<Mutation> {
    let t = find(board, id)?;
    let specs = rules
        .fields
        .specs()
        .map_err(|e| KanbanError::Config(e.to_string()))?;
    let mut names: Vec<&str> = Vec::new();
    let mut diff = Diff::new(t);
    if let Some(title) = &edit.title {
        diff.title(title);
        names.push("title");
    }
    if let Some(note) = &edit.note {
        diff.note(note);
        names.push("note");
    }
    for (name, value) in &edit.fields {
        let spec = specs
            .iter()
            .find(|(n, s)| n == name && s.editable)
            .map(|(_, s)| s)
            .ok_or_else(|| {
                KanbanError::Rejected(format!("{id}: поле не редактируется через edit: {name}"))
            })?;
        let value = match value {
            Value::String(s) if s.is_empty() && spec.nullable => Value::Null,
            v => v.clone(),
        };
        check_choice(name, &value, spec.choices.as_deref())?;
        diff.custom(name, value);
        names.push(name);
    }
    if names.is_empty() {
        return reject(format!("{id}: нечего править — не передано ни одного поля"));
    }
    names.sort_unstable();
    let shown = names.iter().take(3).copied().collect::<Vec<_>>().join(", ");
    let more = if names.len() > 3 { " …" } else { "" };
    Ok(mutation(
        Op::Edit,
        format!("edit {id} ({shown}{more})"),
        diff.finish(),
    ))
}

pub(crate) fn unmet_labels(items: &[AcceptanceItem]) -> Vec<String> {
    items
        .iter()
        .enumerate()
        .filter(|(_, item)| item.state != AcceptanceState::Met)
        .map(|(n, _)| format!("#{}", n + 1))
        .collect()
}
