//! Переходы доски — операции в транзакции (порт `apply_*` из `scripts/kanban.py`).
//!
//! Операция читает строки нужных карточек, проверяет предусловия (тексты — как в
//! Python), пишет `UPDATE`/`INSERT`/`DELETE` и копит `Change` для `events`.
//! Ограничения схемы — страховка поверх предусловий.
//!
//! D26: `prepare` выполняет операцию и откатывает её — валидаторы получают
//! «до/после»; `commit` выполняет её снова, если `version` карточек не ушла.

use std::collections::BTreeMap;

use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};
use serde::Serialize;
use serde_json::{Map, Value};

use super::{
    Filter, NOW, Result, Store, StoreError, insert_acceptance, insert_blocker, insert_event,
    insert_links, insert_task_row, json, load_tasks,
};
use crate::command::Command;
use crate::config::BoardRules;
use crate::error::KanbanError;
use crate::fields::{self, Edit, NewTask};
use crate::model::{AcceptanceItem, AcceptanceState, Status, Task};
use crate::mutation::{Change, Field, Op};
use crate::validate::unmet_labels;

/// Результат пробного выполнения: что изменится и состояния «до/после» затронутых карточек.
#[derive(Debug, Clone, PartialEq)]
pub struct Prepared {
    pub op: Op,
    pub summary: String,
    pub changes: Vec<Change>,
    /// `None` — карточку создаёт `add`.
    pub before: BTreeMap<String, Option<Task>>,
    pub after: BTreeMap<String, Task>,
    versions: BTreeMap<String, i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Committed {
    Applied {
        summary: String,
        first_seq: i64,
        last_seq: i64,
    },
    /// Затронутые карточки изменились после `prepare`: повторить (D26).
    Conflict,
}

impl Store {
    /// Выполнить и откатить. Ошибка предусловия — `StoreError::Kanban`.
    pub fn prepare(
        &mut self,
        board_id: &str,
        command: &Command,
        rules: &BoardRules,
    ) -> Result<Prepared> {
        let tx = self.conn.transaction()?;
        let mut ctx = Ctx::new(&tx, board_id, rules)?;
        let (op, summary) = constraint_as_invariant(run(&mut ctx, command))?;
        let ids: Vec<String> = ctx.before.keys().cloned().collect();
        let after = load_tasks(
            &tx,
            board_id,
            &Filter {
                ids: Some(ids),
                ..Filter::default()
            },
        )?
        .into_iter()
        .map(|t| (t.id.clone(), t))
        .collect();
        let Ctx {
            changes,
            before,
            versions,
            ..
        } = ctx;
        drop(tx);
        Ok(Prepared {
            op,
            summary,
            changes,
            before,
            after,
            versions,
        })
    }

    /// Выполнить и записать. `checked` — результат `prepare`, по которому прошли валидаторы.
    pub fn commit(
        &mut self,
        board_id: &str,
        command: &Command,
        rules: &BoardRules,
        actor: &str,
        checked: Option<&Prepared>,
    ) -> Result<Committed> {
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(p) = checked {
            for (id, version) in &p.versions {
                if version_of(&tx, board_id, id)? != Some(*version) {
                    return Ok(Committed::Conflict);
                }
            }
        }
        let mut ctx = Ctx::new(&tx, board_id, rules)?;
        let (op, summary) = constraint_as_invariant(run(&mut ctx, command))?;
        if checked.is_some_and(|p| !p.before.keys().eq(ctx.before.keys())) {
            return Ok(Committed::Conflict);
        }
        for (id, before) in &ctx.before {
            if before.is_some() {
                tx.execute(
                    &format!("UPDATE tasks SET version = version + 1, updated_at = {NOW} WHERE board_id = ?1 AND id = ?2"),
                    params![board_id, id],
                )?;
            }
        }
        let mut seqs = Vec::new();
        for c in &ctx.changes {
            // Правки domains и meta не относятся к карточке: task_id в журнале — NULL.
            let task_id = (!c.task_id.is_empty()).then_some(c.task_id.as_str());
            seqs.push(insert_event(
                &tx,
                board_id,
                task_id,
                actor,
                op.as_str(),
                Some(c.field.name()),
                &c.old,
                &c.new,
            )?);
        }
        if op == Op::Take
            && let Some(id) = ctx.before.keys().next()
        {
            tx.execute(
                &format!("UPDATE tasks SET taken_by = ?3, taken_at = {NOW} WHERE board_id = ?1 AND id = ?2"),
                params![board_id, id, actor],
            )?;
        }
        tx.execute(
            &format!("UPDATE boards SET updated_at = {NOW} WHERE id = ?1"),
            [board_id],
        )?;
        tx.commit()?;
        let (first_seq, last_seq) = (
            seqs.first().copied().unwrap_or(0),
            seqs.last().copied().unwrap_or(0),
        );
        Ok(Committed::Applied {
            summary,
            first_seq,
            last_seq,
        })
    }
}

/// Нарушение CHECK/FK/триггера — инвариант доски, а не сбой хранилища.
fn constraint_as_invariant<T>(r: Result<T>) -> Result<T> {
    r.map_err(|e| match e {
        StoreError::Sqlite(rusqlite::Error::SqliteFailure(f, msg))
            if f.code == rusqlite::ErrorCode::ConstraintViolation =>
        {
            KanbanError::Invariant(msg.unwrap_or_else(|| f.to_string())).into()
        }
        other => other,
    })
}

fn version_of(tx: &Transaction<'_>, board_id: &str, id: &str) -> Result<Option<i64>> {
    Ok(tx
        .query_row(
            "SELECT version FROM tasks WHERE board_id = ?1 AND id = ?2",
            params![board_id, id],
            |r| r.get(0),
        )
        .optional()?)
}

fn reject<T>(message: impl Into<String>) -> Result<T> {
    Err(KanbanError::Rejected(message.into()).into())
}

fn value<T: Serialize + ?Sized>(v: &T) -> Value {
    serde_json::to_value(v).expect("model types serialize to JSON")
}

struct Ctx<'t> {
    tx: &'t Transaction<'t>,
    board: &'t str,
    rules: &'t BoardRules,
    changes: Vec<Change>,
    before: BTreeMap<String, Option<Task>>,
    versions: BTreeMap<String, i64>,
}

impl<'t> Ctx<'t> {
    fn new(tx: &'t Transaction<'t>, board: &'t str, rules: &'t BoardRules) -> Result<Self> {
        let exists: Option<i64> = tx
            .query_row("SELECT 1 FROM boards WHERE id = ?1", [board], |r| r.get(0))
            .optional()?;
        if exists.is_none() {
            return Err(StoreError::NoBoard(board.to_owned()));
        }
        Ok(Self {
            tx,
            board,
            rules,
            changes: Vec::new(),
            before: BTreeMap::new(),
            versions: BTreeMap::new(),
        })
    }

    fn task(&self, id: &str) -> Result<Task> {
        let filter = Filter {
            ids: Some(vec![id.to_owned()]),
            ..Filter::default()
        };
        load_tasks(self.tx, self.board, &filter)?
            .pop()
            .ok_or_else(|| KanbanError::NotFound(id.to_owned()).into())
    }

    fn exists(&self, id: &str) -> Result<bool> {
        Ok(version_of(self.tx, self.board, id)?.is_some())
    }

    /// Запомнить состояние «до» и version карточки перед первой записью в неё.
    fn touch(&mut self, t: &Task) -> Result<()> {
        if !self.before.contains_key(&t.id) {
            let version = version_of(self.tx, self.board, &t.id)?
                .ok_or_else(|| KanbanError::NotFound(t.id.clone()))?;
            self.versions.insert(t.id.clone(), version);
            self.before.insert(t.id.clone(), Some(t.clone()));
        }
        Ok(())
    }

    fn record(&mut self, id: &str, field: Field, old: Value, new: Value) {
        if old != new {
            self.changes.push(Change {
                task_id: id.to_owned(),
                field,
                old,
                new,
            });
        }
    }

    fn update(&self, id: &str, column: &str, v: &dyn rusqlite::ToSql) -> Result<()> {
        let n = self.tx.execute(
            &format!("UPDATE tasks SET {column} = ?3 WHERE board_id = ?1 AND id = ?2"),
            params![self.board, id, v],
        )?;
        debug_assert_eq!(n, 1, "{id}.{column}");
        Ok(())
    }

    fn set_status(&mut self, t: &Task, status: Status) -> Result<()> {
        self.touch(t)?;
        self.update(&t.id, "status", &status.as_str())?;
        self.record(&t.id, Field::Status, value(&t.status), value(&status));
        Ok(())
    }

    fn set_branch(&mut self, t: &Task, branch: Option<&str>) -> Result<()> {
        self.touch(t)?;
        self.update(&t.id, "branch", &branch)?;
        self.record(&t.id, Field::Branch, value(&t.branch), value(&branch));
        Ok(())
    }

    fn set_text(&mut self, t: &Task, field: Field, old: &str, new: &str) -> Result<()> {
        self.touch(t)?;
        self.update(&t.id, field.name(), &new)?;
        self.record(&t.id, field, value(old), value(new));
        Ok(())
    }

    fn set_field(&mut self, t: &Task, name: &str, new: Value) -> Result<()> {
        self.touch(t)?;
        let path = format!("$.\"{}\"", name.replace('"', ""));
        self.tx.execute(
            "UPDATE tasks SET fields = json_set(fields, ?3, json(?4)) WHERE board_id = ?1 AND id = ?2",
            params![self.board, t.id, path, json(&new)],
        )?;
        let old = t.fields.get(name).cloned().unwrap_or(Value::Null);
        self.record(&t.id, Field::Custom(name.to_owned()), old, new);
        Ok(())
    }

    /// Заменить `blocked_by` карточки списком `labels`.
    fn set_blockers(&mut self, t: &Task, labels: &[String]) -> Result<()> {
        self.touch(t)?;
        self.tx.execute(
            "DELETE FROM blockers WHERE board_id = ?1 AND task_id = ?2",
            params![self.board, t.id],
        )?;
        for (position, label) in labels.iter().enumerate() {
            insert_blocker(self.tx, self.board, &t.id, position as i64, label)?;
        }
        self.record(&t.id, Field::BlockedBy, value(&t.blocked_by), value(labels));
        Ok(())
    }

    /// Заменить acceptance карточки; `None` — поля нет.
    fn set_acceptance(&mut self, t: &Task, items: Option<&[AcceptanceItem]>) -> Result<()> {
        self.touch(t)?;
        self.tx.execute(
            "DELETE FROM acceptance WHERE board_id = ?1 AND task_id = ?2",
            params![self.board, t.id],
        )?;
        self.update(&t.id, "has_acceptance", &items.is_some())?;
        for (idx, item) in items.into_iter().flatten().enumerate() {
            insert_acceptance(self.tx, self.board, &t.id, idx as i64 + 1, item)?;
        }
        self.record(
            &t.id,
            Field::Acceptance,
            value(&t.acceptance),
            value(&items),
        );
        Ok(())
    }

    /// Карточки, у которых `label` в `blocked_by` — по индексу, без чтения доски.
    fn dependents(&self, label: &str) -> Result<Vec<Task>> {
        let mut stmt = self.tx.prepare(
            "SELECT task_id FROM blockers WHERE board_id = ?1 AND (blocker_task = ?2 OR epic = ?2)
             ORDER BY task_id",
        )?;
        let ids: Vec<String> = stmt
            .query_map(params![self.board, label], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        if ids.is_empty() {
            return Ok(Vec::new());
        }
        load_tasks(
            self.tx,
            self.board,
            &Filter {
                ids: Some(ids),
                ..Filter::default()
            },
        )
    }

    /// Снять `label` из `blocked_by` всех зависимых; число затронутых.
    fn remove_label(&mut self, label: &str) -> Result<usize> {
        let dependents = self.dependents(label)?;
        for t in &dependents {
            let kept: Vec<String> = t
                .blocked_by
                .iter()
                .filter(|b| *b != label)
                .cloned()
                .collect();
            self.set_blockers(t, &kept)?;
        }
        Ok(dependents.len())
    }
}

fn run(ctx: &mut Ctx<'_>, command: &Command) -> Result<(Op, String)> {
    let rules = ctx.rules;
    match command {
        Command::Take { id } => take(ctx, id).map(|s| (Op::Take, s)),
        Command::Ready { id, branch } => ready(ctx, rules, id, branch).map(|s| (Op::Ready, s)),
        Command::Unready { id } => unready(ctx, id).map(|s| (Op::Unready, s)),
        Command::Reset { id } => reset(ctx, id).map(|s| (Op::Reset, s)),
        Command::Done { id } => done(ctx, id).map(|s| (Op::Done, s)),
        Command::Diverge { id, note } => diverge(ctx, rules, id, note).map(|s| (Op::Diverge, s)),
        Command::Block { id, label } => block(ctx, id, label).map(|s| (Op::Block, s)),
        Command::Unblock { label, id } => {
            unblock(ctx, label, id.as_deref()).map(|s| (Op::Unblock, s))
        }
        Command::AcceptanceAdd { id, texts } => {
            acceptance_add(ctx, id, texts).map(|s| (Op::AcceptanceAdd, s))
        }
        Command::AcceptanceMet { id, index, check } => {
            acceptance_met(ctx, id, *index, check).map(|s| (Op::AcceptanceMet, s))
        }
        Command::AcceptanceClear { id } => {
            acceptance_clear(ctx, id).map(|s| (Op::AcceptanceClear, s))
        }
        Command::Add { task } => add(ctx, rules, task).map(|s| (Op::Add, s)),
        Command::Edit { id, edit } => edit_task(ctx, rules, id, edit).map(|s| (Op::Edit, s)),
        Command::DomainEdit { key, set } => {
            domain_edit(ctx, rules, key, set).map(|s| (Op::DomainEdit, s))
        }
        Command::MetaEdit { set } => meta_edit(ctx, set).map(|s| (Op::MetaEdit, s)),
    }
}

fn take(ctx: &mut Ctx<'_>, id: &str) -> Result<String> {
    let t = ctx.task(id)?;
    if t.status != Status::Todo {
        return reject(format!(
            "{id}: status='{}', взять можно только 'todo'",
            t.status
        ));
    }
    if !t.blocked_by.is_empty() {
        return reject(format!("{id}: заблокирована ({})", t.blocked_by.join(", ")));
    }
    ctx.set_status(&t, Status::InProgress)?;
    Ok(format!("take {id}"))
}

/// `in_progress` → `to_merge`. Блокеры зависимых снимает только `done`, после мержа.
fn ready(ctx: &mut Ctx<'_>, rules: &BoardRules, id: &str, branch: &str) -> Result<String> {
    let t = ctx.task(id)?;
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
    ctx.set_branch(&t, Some(branch))?;
    ctx.set_status(&t, Status::ToMerge)?;
    Ok(format!("ready {id} ({branch})"))
}

/// `to_merge` → `in_progress`: мерж не прошёл. `branch` сохраняется.
fn unready(ctx: &mut Ctx<'_>, id: &str) -> Result<String> {
    let t = ctx.task(id)?;
    if t.status != Status::ToMerge {
        return reject(format!(
            "{id}: status='{}', unready снимает только 'to_merge'",
            t.status
        ));
    }
    ctx.set_status(&t, Status::InProgress)?;
    Ok(format!("unready {id}"))
}

/// `in_progress`/`to_merge` → `todo`: ветка затирается, закрытия acceptance снимаются, тексты остаются.
fn reset(ctx: &mut Ctx<'_>, id: &str) -> Result<String> {
    let t = ctx.task(id)?;
    if !matches!(t.status, Status::InProgress | Status::ToMerge) {
        return reject(format!(
            "{id}: status='{}', вернуть в todo можно из in_progress/to_merge",
            t.status
        ));
    }
    let reopened: Option<Vec<AcceptanceItem>> = t.acceptance.as_ref().map(|items| {
        items
            .iter()
            .map(|i| AcceptanceItem::open(i.text.clone()))
            .collect()
    });
    // Сначала acceptance: триггер не пускает todo с закрытыми пунктами.
    if reopened != t.acceptance {
        ctx.set_acceptance(&t, reopened.as_deref())?;
    }
    ctx.set_status(&t, Status::Todo)?;
    ctx.set_branch(&t, None)?;
    Ok(format!("reset {id}"))
}

/// Закрыть карточку и снять её id из `blocked_by` всех зависимых.
fn done(ctx: &mut Ctx<'_>, id: &str) -> Result<String> {
    let t = ctx.task(id)?;
    if t.status.is_closed() {
        return reject(format!("{id}: уже закрыта (status='{}')", t.status));
    }
    // Сначала блокеры: триггер не пускает закрытие при живых зависимых.
    ctx.remove_label(id)?;
    ctx.set_status(&t, Status::Done)?;
    Ok(format!("close {id}"))
}

/// `todo`/`in_progress` → `divergence`. Зависимых не разблокирует: кода, которого они ждут, не будет.
fn diverge(ctx: &mut Ctx<'_>, rules: &BoardRules, id: &str, note: &str) -> Result<String> {
    let t = ctx.task(id)?;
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
    let dependents: Vec<String> = ctx.dependents(id)?.into_iter().map(|d| d.id).collect();
    if !dependents.is_empty() {
        return reject(format!(
            "{id}: блокирует {} — divergence зависимые не разблокирует, снимите метку явно (unblock {id})",
            dependents.join(", ")
        ));
    }
    ctx.set_status(&t, Status::Divergence)?;
    ctx.set_branch(&t, None)?;
    ctx.set_text(&t, Field::Note, &t.note, note)?;
    for (name, v) in &rules.on_diverge.set_fields {
        ctx.set_field(&t, name, v.clone())?;
    }
    Ok(format!("diverge {id}"))
}

fn check_label(ctx: &Ctx<'_>, label: &str) -> Result<()> {
    if label.starts_with("epic:") {
        let known: Option<i64> = ctx
            .tx
            .query_row(
                "SELECT 1 FROM epics WHERE board_id = ?1 AND label = ?2",
                params![ctx.board, label],
                |r| r.get(0),
            )
            .optional()?;
        if known.is_none() {
            return reject(format!("неизвестный эпик {label}"));
        }
    } else if !ctx.exists(label)? {
        return Err(KanbanError::NotFound(label.to_owned()).into());
    }
    Ok(())
}

fn block(ctx: &mut Ctx<'_>, id: &str, label: &str) -> Result<String> {
    let t = ctx.task(id)?;
    check_label(ctx, label)?;
    if t.blocked_by.iter().any(|b| b == label) {
        return reject(format!("{id}: уже заблокирована меткой '{label}'"));
    }
    let mut labels = t.blocked_by.clone();
    labels.push(label.to_owned());
    ctx.set_blockers(&t, &labels)?;
    Ok(format!("block {id} by {label}"))
}

fn unblock(ctx: &mut Ctx<'_>, label: &str, id: Option<&str>) -> Result<String> {
    if let Some(id) = id {
        let t = ctx.task(id)?;
        if !t.blocked_by.iter().any(|b| b == label) {
            return reject(format!("{id}: не заблокирована меткой '{label}'"));
        }
        let kept: Vec<String> = t
            .blocked_by
            .iter()
            .filter(|b| *b != label)
            .cloned()
            .collect();
        ctx.set_blockers(&t, &kept)?;
        return Ok(format!("unblock {id} from {label}"));
    }
    if ctx.remove_label(label)? == 0 {
        return reject(format!("'{label}' не встречается ни в одном blocked_by"));
    }
    Ok(format!("unblock {label}"))
}

/// Черновик acceptance правится только до `ready`: дальше список — предмет вердикта мерж-агента.
fn acceptance_draft(ctx: &Ctx<'_>, id: &str) -> Result<(Task, Vec<AcceptanceItem>)> {
    let t = ctx.task(id)?;
    if !matches!(t.status, Status::Todo | Status::InProgress) {
        return reject(format!(
            "{id}: status='{}', acceptance правится только в todo/in_progress",
            t.status
        ));
    }
    let items = t.acceptance.clone().unwrap_or_default();
    Ok((t, items))
}

fn acceptance_add(ctx: &mut Ctx<'_>, id: &str, texts: &[String]) -> Result<String> {
    let (t, mut items) = acceptance_draft(ctx, id)?;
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
    ctx.set_acceptance(&t, Some(&items))?;
    Ok(format!("acceptance {id} (+{})", clean.len()))
}

/// Закрыть пункт доказательством: nodeid теста или `file:line`. `index` — с 1.
fn acceptance_met(ctx: &mut Ctx<'_>, id: &str, index: usize, check: &str) -> Result<String> {
    let t = ctx.task(id)?;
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
    if t.status == Status::Todo {
        return reject(format!(
            "{id}: status=todo — сначала take, закрытые пункты в todo не держим"
        ));
    }
    let item = &mut items[index - 1];
    item.check = Some(check.to_owned());
    item.state = AcceptanceState::Met;
    ctx.touch(&t)?;
    ctx.tx.execute(
        "UPDATE acceptance SET state = 'met', check_ref = ?4 WHERE board_id = ?1 AND task_id = ?2 AND idx = ?3",
        params![ctx.board, id, index as i64, check],
    )?;
    ctx.record(
        id,
        Field::Acceptance,
        value(&t.acceptance),
        value(&Some(&items)),
    );
    Ok(format!("acceptance {id} (#{index} met)"))
}

fn acceptance_clear(ctx: &mut Ctx<'_>, id: &str) -> Result<String> {
    let (t, items) = acceptance_draft(ctx, id)?;
    if items.is_empty() {
        return reject(format!("{id}: acceptance уже пуст"));
    }
    ctx.set_acceptance(&t, Some(&[]))?;
    Ok(format!("acceptance {id} (clear)"))
}

/// Новая карточка `<domain>-<max+1>`; номер — по карточкам домена, а не по всей доске.
fn add(ctx: &mut Ctx<'_>, rules: &BoardRules, new: &NewTask) -> Result<String> {
    if new.domain.trim().is_empty() || new.title.trim().is_empty() {
        return reject("add: --domain и --title обязательны");
    }
    let fields = fields::for_new(rules, &new.fields)?;
    for label in &new.blocked_by {
        check_label(ctx, label)?;
    }
    let mut stmt = ctx
        .tx
        .prepare("SELECT id FROM tasks WHERE board_id = ?1 AND domain = ?2")?;
    let next = stmt
        .query_map(params![ctx.board, new.domain], |r| r.get::<_, String>(0))?
        .filter_map(|id| id.ok()?.rsplit_once('-')?.1.parse::<u64>().ok())
        .max()
        .map_or(1, |n| n + 1);
    let id = format!("{}-{next}", new.domain);
    let task = Task {
        id: id.clone(),
        domain: new.domain.clone(),
        title: new.title.clone(),
        status: new.status.unwrap_or(Status::Todo),
        blocked_by: new.blocked_by.clone(),
        branch: None,
        note: new.note.clone(),
        acceptance: Some(Vec::new()),
        fields,
    };
    let position: i64 = ctx.tx.query_row(
        "SELECT coalesce(max(position), -1) + 1 FROM tasks WHERE board_id = ?1",
        [ctx.board],
        |r| r.get(0),
    )?;
    insert_task_row(ctx.tx, ctx.board, position, &task)?;
    insert_links(ctx.tx, ctx.board, &task)?;
    ctx.before.insert(id.clone(), None);
    ctx.record(&id, Field::Created, Value::Null, value(&task));
    Ok(format!("add {id}"))
}

/// Правка полей, кроме id/domain/status/blocked_by: у них свои переходы.
fn edit_task(ctx: &mut Ctx<'_>, rules: &BoardRules, id: &str, edit: &Edit) -> Result<String> {
    let t = ctx.task(id)?;
    let values = fields::for_edit(rules, id, &edit.fields)?;
    let mut names: Vec<&str> = Vec::new();
    if let Some(title) = &edit.title {
        ctx.set_text(&t, Field::Title, &t.title, title)?;
        names.push("title");
    }
    if let Some(note) = &edit.note {
        ctx.set_text(&t, Field::Note, &t.note, note)?;
        names.push("note");
    }
    for (name, v) in values {
        ctx.set_field(&t, &name, v)?;
    }
    names.extend(edit.fields.keys().map(String::as_str));
    if names.is_empty() {
        return reject(format!("{id}: нечего править — не передано ни одного поля"));
    }
    names.sort_unstable();
    let shown = names.iter().take(3).copied().collect::<Vec<_>>().join(", ");
    let more = if names.len() > 3 { " …" } else { "" };
    Ok(format!("edit {id} ({shown}{more})"))
}

/// Ключи domains[], которые считает хранилище или задаёт сам ключ.
const DOMAIN_LOCKED: [&str; 3] = ["key", "counts", "gaps"];

/// Ручные поля записи домена. Записи ещё нет (домен появился с карточкой) — создаётся по умолчанию.
fn domain_edit(
    ctx: &mut Ctx<'_>,
    rules: &BoardRules,
    key: &str,
    set: &Map<String, Value>,
) -> Result<String> {
    if set.is_empty() {
        return reject(format!(
            "domain {key}: нечего править — не передано ни одного поля"
        ));
    }
    if let Some(locked) = set.keys().find(|k| DOMAIN_LOCKED.contains(&k.as_str())) {
        return reject(format!(
            "domain {key}: поле {locked} не правится — его считает доска"
        ));
    }
    let row: Option<String> = ctx
        .tx
        .query_row(
            "SELECT manual FROM domains WHERE board_id = ?1 AND key = ?2",
            params![ctx.board, key],
            |r| r.get(0),
        )
        .optional()?;
    let mut manual: Map<String, Value> = match row {
        Some(text) => super::parse_json("domains.manual", &text)?,
        None => {
            let used: Option<i64> = ctx
                .tx
                .query_row(
                    "SELECT 1 FROM tasks WHERE board_id = ?1 AND domain = ?2 LIMIT 1",
                    params![ctx.board, key],
                    |r| r.get(0),
                )
                .optional()?;
            if used.is_none() {
                return reject(format!(
                    "домена '{key}' нет: ни записи в domains, ни карточек"
                ));
            }
            super::default_domain(key, &rules.dump.domains, None)
        }
    };
    for (name, new) in set {
        let old = manual
            .insert(name.clone(), new.clone())
            .unwrap_or(Value::Null);
        ctx.record(
            "",
            Field::Domain(format!("domains.{key}.{name}")),
            old,
            new.clone(),
        );
    }
    ctx.tx.execute(
        "INSERT INTO domains (board_id, key, position, manual)
         VALUES (?1, ?2, (SELECT coalesce(max(position), -1) + 1 FROM domains WHERE board_id = ?1), ?3)
         ON CONFLICT (board_id, key) DO UPDATE SET manual = excluded.manual",
        params![ctx.board, key, json(&manual)],
    )?;
    let mut names: Vec<&str> = set.keys().map(String::as_str).collect();
    names.sort_unstable();
    Ok(format!("domain {key} ({})", names.join(", ")))
}

impl Store {
    /// Дозаполнить у карточек доски недостающие ключи полей с `default` (D32).
    ///
    /// `default` схемы применяется только в `add`: поле, объявленное позже, у
    /// существующих карточек отсутствует, и фильтр `--field` их не находит. Ключ с
    /// явным `null` не трогается. Одно событие на поле (`task_id` NULL): `new` —
    /// значение и число карточек. Дозаполнять нечего — `None`.
    pub fn backfill_defaults(
        &mut self,
        board_id: &str,
        rules: &BoardRules,
        actor: &str,
    ) -> Result<Option<i64>> {
        let specs = rules
            .fields
            .specs()
            .map_err(|e| KanbanError::Config(e.to_string()))?;
        let tx = self
            .conn
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut last = None;
        for (name, spec) in specs {
            let Some(default) = spec.default else {
                continue;
            };
            let path = format!("$.\"{name}\"");
            let count = tx.execute(
                &format!(
                    "UPDATE tasks SET fields = json_set(fields, ?2, json(?3)), version = version + 1,
                     updated_at = {NOW} WHERE board_id = ?1 AND json_type(fields, ?2) IS NULL"
                ),
                params![board_id, path, json(&default)],
            )?;
            if count > 0 {
                let new = serde_json::json!({ "value": default, "tasks": count });
                last = Some(insert_event(
                    &tx,
                    board_id,
                    None,
                    actor,
                    Op::Backfill.as_str(),
                    Some(&name),
                    &Value::Null,
                    &new,
                )?);
            }
        }
        if last.is_some() {
            tx.execute(
                &format!("UPDATE boards SET updated_at = {NOW} WHERE id = ?1"),
                [board_id],
            )?;
        }
        tx.commit()?;
        Ok(last)
    }
}

/// Ключи `meta`. `epics` — отдельная таблица, правится не здесь.
fn meta_edit(ctx: &mut Ctx<'_>, set: &Map<String, Value>) -> Result<String> {
    if set.is_empty() {
        return reject("meta: нечего править — не передано ни одного поля");
    }
    if set.contains_key("epics") {
        return reject("meta: epics не правится через meta edit");
    }
    let text: String =
        ctx.tx
            .query_row("SELECT meta FROM boards WHERE id = ?1", [ctx.board], |r| {
                r.get(0)
            })?;
    let mut meta: Map<String, Value> = super::parse_json("boards.meta", &text)?;
    for (name, new) in set {
        let old = meta
            .insert(name.clone(), new.clone())
            .unwrap_or(Value::Null);
        ctx.record("", Field::Meta(format!("meta.{name}")), old, new.clone());
    }
    ctx.tx.execute(
        "UPDATE boards SET meta = ?2 WHERE id = ?1",
        params![ctx.board, json(&meta)],
    )?;
    let mut names: Vec<&str> = set.keys().map(String::as_str).collect();
    names.sort_unstable();
    Ok(format!("meta ({})", names.join(", ")))
}
