//! Хранилище SQLite (D1, D15). Пишет в него только демон (D26).
//!
//! Чтение — запросами с фильтрами; целиком доску читают только `export` и `/validate`.
//! Переходы — операции в транзакции (`ops`).

mod ops;
mod schema;

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use rusqlite::types::Value as SqlValue;
use rusqlite::{Connection, OptionalExtension, Transaction, params, params_from_iter};
use serde_json::{Map, Value};

pub use ops::{Committed, Prepared};

pub use crate::api::TaskTimes;
use crate::config::DomainRules;
use crate::dump::{self, Snapshot};
use crate::error::KanbanError;
use crate::model::{AcceptanceItem, AcceptanceState, Board, Status, Task};
use schema::MIGRATIONS;

#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("json в колонке {column}: {source}")]
    Json {
        column: &'static str,
        source: serde_json::Error,
    },
    #[error("доски '{0}' нет в хранилище")]
    NoBoard(String),
    #[error("схема хранилища v{found} новее этой сборки (v{known})")]
    TooNew { found: i64, known: i64 },
    #[error(transparent)]
    Kanban(#[from] KanbanError),
}

pub type Result<T> = std::result::Result<T, StoreError>;

pub(crate) const NOW: &str = "strftime('%Y-%m-%dT%H:%M:%fZ', 'now')";

pub struct Store {
    conn: Connection,
}

/// Фильтр `tasks`: все условия через И.
#[derive(Debug, Clone, Default)]
pub struct Filter {
    pub ids: Option<Vec<String>>,
    pub status: Option<Status>,
    pub domain: Option<String>,
    /// Значение поля доски: `json_extract(fields, '$.<key>') = value`.
    pub fields: Vec<(String, String)>,
}

/// Строка журнала (D4).
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct EventRow {
    pub seq: i64,
    pub board_id: String,
    pub task_id: Option<String>,
    pub at: String,
    pub actor: String,
    pub op: String,
    pub field: Option<String>,
    pub old: Value,
    pub new: Value,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        Self::init(Connection::open(path)?)
    }

    pub fn open_in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    /// Соединение только для чтения. В WAL оно не ждёт писателя и не мешает ему.
    /// Схему создаёт писатель: файл открывается после `open`.
    pub fn open_reader(path: &Path) -> Result<Self> {
        let conn = Connection::open(path)?;
        conn.pragma_update(None, "query_only", true)?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        Ok(Self { conn })
    }

    /// Несколько запросов в одном снимке: между ними чужой commit не виден.
    pub fn read<T>(&self, f: impl FnOnce(&Self) -> Result<T>) -> Result<T> {
        let tx = self.conn.unchecked_transaction()?;
        let out = f(self)?;
        tx.commit()?;
        Ok(out)
    }

    fn init(conn: Connection) -> Result<Self> {
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", true)?;
        conn.busy_timeout(std::time::Duration::from_secs(5))?;
        let mut store = Self { conn };
        store.migrate()?;
        Ok(store)
    }

    fn migrate(&mut self) -> Result<()> {
        let found: i64 = self
            .conn
            .pragma_query_value(None, "user_version", |r| r.get(0))?;
        let known = MIGRATIONS.len() as i64;
        if found > known {
            return Err(StoreError::TooNew { found, known });
        }
        let tx = self.conn.transaction()?;
        for sql in &MIGRATIONS[found as usize..] {
            tx.execute_batch(sql)?;
        }
        tx.pragma_update(None, "user_version", known)?;
        tx.commit()?;
        Ok(())
    }

    pub fn board_ids(&self) -> Result<Vec<String>> {
        let mut stmt = self.conn.prepare("SELECT id FROM boards ORDER BY id")?;
        let ids = stmt
            .query_map([], |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(ids)
    }

    /// Заводит пустую доску (`kanban init`). Доска уже есть — отказ, данные не трогаются.
    pub fn create(&mut self, board_id: &str, title: Option<&str>, actor: &str) -> Result<i64> {
        let tx = self.conn.transaction()?;
        let exists: Option<i64> = tx
            .query_row("SELECT 1 FROM boards WHERE id = ?1", [board_id], |r| {
                r.get(0)
            })
            .optional()?;
        if exists.is_some() {
            return Err(
                KanbanError::Rejected(format!("доска {board_id} уже есть в хранилище")).into(),
            );
        }
        let mut meta = Map::new();
        if let Some(title) = title {
            meta.insert("title".into(), title.into());
        }
        meta.insert("epics".into(), Value::Object(Map::new()));
        tx.execute(
            &format!("INSERT INTO boards (id, meta, updated_at) VALUES (?1, ?2, {NOW})"),
            params![board_id, json(&meta)],
        )?;
        let seq = insert_event(
            &tx,
            board_id,
            None,
            actor,
            "create",
            None,
            &Value::Null,
            &Value::Object(meta),
        )?;
        tx.commit()?;
        Ok(seq)
    }

    /// Заменяет доску снимком целиком (D3). Ограничения схемы проверяют снимок; одно событие `import`.
    pub fn import(&mut self, board_id: &str, snapshot: &Snapshot, actor: &str) -> Result<i64> {
        let tx = self.conn.transaction()?;
        tx.execute("DELETE FROM boards WHERE id = ?1", [board_id])?;
        tx.execute(
            &format!("INSERT INTO boards (id, meta, updated_at) VALUES (?1, ?2, {NOW})"),
            params![board_id, json(&snapshot.meta)],
        )?;
        for (position, (label, description)) in snapshot.board.epics.iter().enumerate() {
            tx.execute(
                "INSERT INTO epics (board_id, label, description, position) VALUES (?1, ?2, ?3, ?4)",
                params![board_id, label, description, position as i64],
            )?;
        }
        for (position, manual) in snapshot.domains.iter().enumerate() {
            let key = manual
                .get("key")
                .and_then(Value::as_str)
                .unwrap_or_default();
            tx.execute(
                "INSERT INTO domains (board_id, key, position, manual) VALUES (?1, ?2, ?3, ?4)",
                params![board_id, key, position as i64, json(manual)],
            )?;
        }
        // Сначала все карточки, потом связи: FK блокера требует, чтобы цель уже была.
        for (position, task) in snapshot.board.tasks.iter().enumerate() {
            insert_task_row(&tx, board_id, position as i64, task)?;
        }
        for task in &snapshot.board.tasks {
            insert_links(&tx, board_id, task)?;
        }
        let summary = serde_json::json!({ "tasks": snapshot.board.tasks.len() });
        let seq = insert_event(
            &tx,
            board_id,
            None,
            actor,
            "import",
            None,
            &Value::Null,
            &summary,
        )?;
        tx.commit()?;
        Ok(seq)
    }

    pub fn task(&self, board_id: &str, id: &str) -> Result<Option<Task>> {
        let filter = Filter {
            ids: Some(vec![id.to_owned()]),
            ..Filter::default()
        };
        Ok(load_tasks(&self.conn, board_id, &filter)?.pop())
    }

    pub fn tasks(&self, board_id: &str, filter: &Filter) -> Result<Vec<Task>> {
        load_tasks(&self.conn, board_id, filter)
    }

    pub fn epics(&self, board_id: &str) -> Result<BTreeMap<String, String>> {
        load_epics(&self.conn, board_id)
    }

    /// `meta` с эпиками на их месте — как в исходном `tasks.json`.
    pub fn meta(&self, board_id: &str) -> Result<Map<String, Value>> {
        let text: Option<String> = self
            .conn
            .query_row("SELECT meta FROM boards WHERE id = ?1", [board_id], |r| {
                r.get(0)
            })
            .optional()?;
        let mut meta: Map<String, Value> = parse_json(
            "boards.meta",
            &text.ok_or_else(|| StoreError::NoBoard(board_id.to_owned()))?,
        )?;
        let epics = self.epics(board_id)?;
        if meta.contains_key("epics") || !epics.is_empty() {
            let epics: Map<String, Value> = epics
                .into_iter()
                .map(|(k, v)| (k, Value::String(v)))
                .collect();
            meta.insert("epics".into(), Value::Object(epics));
        }
        Ok(meta)
    }

    /// `domains[]`: ручные записи + `counts`/`gaps` через `GROUP BY` (D24); новый домен — запись по умолчанию.
    pub fn domains(
        &self,
        board_id: &str,
        rules: &DomainRules,
        folder: Option<&Path>,
    ) -> Result<Vec<Value>> {
        let mut stmt = self.conn.prepare(
            "SELECT domain, json_extract(fields, '$.' || ?2) AS grp, count(*),
                    sum(status IN ('done', 'divergence'))
             FROM tasks WHERE board_id = ?1 GROUP BY domain, grp",
        )?;
        let rows = stmt.query_map(params![board_id, rules.group_by], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, i64>(2)?,
                r.get::<_, i64>(3)?,
            ))
        })?;
        let mut per_domain: BTreeMap<String, Vec<(String, i64, i64)>> = BTreeMap::new();
        for row in rows {
            let (domain, group, total, closed) = row?;
            let group = dump::group_of(group.as_deref(), rules).to_owned();
            let cells = per_domain.entry(domain).or_default();
            // `null` и `''` попадают в одну группу `empty_label`.
            match cells.iter_mut().find(|(g, _, _)| *g == group) {
                Some(cell) => {
                    cell.1 += total;
                    cell.2 += closed;
                }
                None => cells.push((group, total, closed)),
            }
        }
        let mut stmt = self
            .conn
            .prepare("SELECT key, manual FROM domains WHERE board_id = ?1 ORDER BY position")?;
        let mut manual: Vec<(String, Map<String, Value>)> = stmt
            .query_map([board_id], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
            })?
            .map(|row| {
                let (key, text) = row?;
                Ok((key, parse_json("domains.manual", &text)?))
            })
            .collect::<Result<_>>()?;
        for key in per_domain.keys() {
            if !manual.iter().any(|(k, _)| k == key) {
                manual.push((key.clone(), default_domain(key, rules, folder)));
            }
        }
        Ok(manual
            .into_iter()
            .map(|(key, entry)| {
                let mut groups = per_domain.remove(&key).unwrap_or_default();
                dump::sort_groups(&mut groups, rules);
                let gaps = groups.iter().map(|(_, total, closed)| total - closed).sum();
                dump::domain_entry(&entry, &groups, gaps)
            })
            .collect())
    }

    /// Дамп для `export` и `/board`: единственное место, где доска читается целиком.
    pub fn export(
        &self,
        board_id: &str,
        dump_rules: &crate::config::DumpRules,
        folder: Option<&Path>,
    ) -> Result<String> {
        let meta = self.meta(board_id)?;
        let domains = self.domains(board_id, &dump_rules.domains, folder)?;
        let tasks = self.tasks(board_id, &Filter::default())?;
        Ok(dump::render(&meta, &domains, &tasks, &dump_rules.key_order))
    }

    /// Доска в памяти — для `/validate` (D27).
    pub fn board(&self, board_id: &str) -> Result<Board> {
        self.meta(board_id)?;
        Ok(Board {
            tasks: self.tasks(board_id, &Filter::default())?,
            epics: self.epics(board_id)?,
        })
    }

    pub fn last_seq(&self, board_id: &str) -> Result<i64> {
        Ok(self.conn.query_row(
            "SELECT coalesce(max(seq), 0) FROM events WHERE board_id = ?1",
            [board_id],
            |r| r.get(0),
        )?)
    }

    /// `created_at`/`updated_at` карточек доски по id. После `import` (D3) у всех — время импорта.
    pub fn times(&self, board_id: &str) -> Result<BTreeMap<String, TaskTimes>> {
        let mut stmt = self
            .conn
            .prepare("SELECT id, created_at, updated_at FROM tasks WHERE board_id = ?1")?;
        let rows = stmt.query_map([board_id], |r| {
            Ok((
                r.get(0)?,
                TaskTimes {
                    created_at: r.get(1)?,
                    updated_at: r.get(2)?,
                },
            ))
        })?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn events_since(&self, board_id: &str, since: i64, limit: usize) -> Result<Vec<EventRow>> {
        let mut stmt = self.conn.prepare(
            "SELECT seq, board_id, task_id, at, actor, op, field, old, new FROM events
             WHERE board_id = ?1 AND seq > ?2 ORDER BY seq LIMIT ?3",
        )?;
        type Raw = (
            i64,
            String,
            Option<String>,
            String,
            String,
            String,
            Option<String>,
            Option<String>,
            Option<String>,
        );
        let rows = stmt.query_map(params![board_id, since, limit as i64], |r| {
            Ok::<Raw, _>((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
                r.get(8)?,
            ))
        })?;
        rows.map(|row| {
            let (seq, board_id, task_id, at, actor, op, field, old, new) = row?;
            let parse = |text: Option<String>, column| {
                text.map_or(Ok(Value::Null), |t| parse_json(column, &t))
            };
            Ok(EventRow {
                seq,
                board_id,
                task_id,
                at,
                actor,
                op,
                field,
                old: parse(old, "events.old")?,
                new: parse(new, "events.new")?,
            })
        })
        .collect()
    }
}

pub(crate) fn default_domain(
    key: &str,
    rules: &DomainRules,
    folder: Option<&Path>,
) -> Map<String, Value> {
    let hub = rules
        .hub_pattern
        .as_ref()
        .map(|p| p.replace("{key}", key))
        .filter(|p| folder.is_some_and(|f| f.join(p).is_file()));
    let mut entry = Map::new();
    entry.insert("key".into(), key.into());
    entry.insert("title".into(), key.into());
    entry.insert("key_gap".into(), "".into());
    entry.insert("hub".into(), hub.map_or(Value::Null, Value::String));
    entry
}

/// `WHERE` для фильтра и его параметры; `?1` — board_id.
fn filter_sql(board_id: &str, filter: &Filter) -> (String, Vec<SqlValue>) {
    let mut conds = vec!["board_id = ?1".to_owned()];
    let mut args = vec![SqlValue::Text(board_id.to_owned())];
    let bind = |args: &mut Vec<SqlValue>, value: String| {
        args.push(SqlValue::Text(value));
        format!("?{}", args.len())
    };
    if let Some(ids) = &filter.ids {
        let marks: Vec<String> = ids.iter().map(|id| bind(&mut args, id.clone())).collect();
        conds.push(if marks.is_empty() {
            "0".into()
        } else {
            format!("id IN ({})", marks.join(", "))
        });
    }
    if let Some(status) = filter.status {
        conds.push(format!(
            "status = {}",
            bind(&mut args, status.as_str().into())
        ));
    }
    if let Some(domain) = &filter.domain {
        conds.push(format!("domain = {}", bind(&mut args, domain.clone())));
    }
    for (key, value) in &filter.fields {
        let path = bind(&mut args, format!("$.\"{}\"", key.replace('"', "")));
        let value = bind(&mut args, value.clone());
        conds.push(format!("json_extract(fields, {path}) = {value}"));
    }
    (conds.join(" AND "), args)
}

pub(crate) fn load_tasks(conn: &Connection, board_id: &str, filter: &Filter) -> Result<Vec<Task>> {
    let (cond, args) = filter_sql(board_id, filter);
    let mut stmt = conn.prepare(&format!(
        "SELECT id, domain, title, status, branch, note, fields, has_acceptance
         FROM tasks WHERE {cond} ORDER BY position"
    ))?;
    let rows = stmt.query_map(params_from_iter(&args), |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, String>(2)?,
            r.get::<_, String>(3)?,
            r.get::<_, Option<String>>(4)?,
            r.get::<_, String>(5)?,
            r.get::<_, String>(6)?,
            r.get::<_, bool>(7)?,
        ))
    })?;
    let mut tasks: Vec<Task> = rows
        .map(|row| {
            let (id, domain, title, status, branch, note, fields, has_acceptance) = row?;
            Ok(Task {
                id,
                domain,
                title,
                status: serde_json::from_value(Value::String(status)).map_err(|source| {
                    StoreError::Json {
                        column: "tasks.status",
                        source,
                    }
                })?,
                blocked_by: Vec::new(),
                branch,
                note,
                acceptance: has_acceptance.then(Vec::new),
                fields: parse_json("tasks.fields", &fields)?,
            })
        })
        .collect::<Result<_>>()?;
    let index: HashMap<String, usize> = tasks
        .iter()
        .enumerate()
        .map(|(i, t)| (t.id.clone(), i))
        .collect();
    let scope = format!("board_id = ?1 AND task_id IN (SELECT id FROM tasks WHERE {cond})");

    let mut stmt = conn.prepare(&format!(
        "SELECT task_id, label FROM blockers WHERE {scope} ORDER BY task_id, position"
    ))?;
    let rows = stmt.query_map(params_from_iter(&args), |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    })?;
    for row in rows {
        let (task_id, label) = row?;
        if let Some(&i) = index.get(&task_id) {
            tasks[i].blocked_by.push(label);
        }
    }

    let mut stmt = conn.prepare(&format!(
        "SELECT task_id, text, check_ref, state FROM acceptance WHERE {scope} ORDER BY task_id, idx"
    ))?;
    let rows = stmt.query_map(params_from_iter(&args), |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, Option<String>>(2)?,
            r.get::<_, String>(3)?,
        ))
    })?;
    for row in rows {
        let (task_id, text, check, state) = row?;
        let state = if state == "met" {
            AcceptanceState::Met
        } else {
            AcceptanceState::Open
        };
        if let Some(&i) = index.get(&task_id) {
            tasks[i]
                .acceptance
                .get_or_insert_with(Vec::new)
                .push(AcceptanceItem { text, check, state });
        }
    }
    Ok(tasks)
}

fn load_epics(conn: &Connection, board_id: &str) -> Result<BTreeMap<String, String>> {
    let mut stmt =
        conn.prepare("SELECT label, description FROM epics WHERE board_id = ?1 ORDER BY position")?;
    let rows = stmt.query_map([board_id], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

pub(crate) fn insert_task_row(
    tx: &Transaction<'_>,
    board_id: &str,
    position: i64,
    t: &Task,
) -> Result<()> {
    tx.execute(
        &format!(
            "INSERT INTO tasks (board_id, id, position, domain, title, status, branch, note, fields,
                                has_acceptance, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, {NOW}, {NOW})"
        ),
        params![
            board_id,
            t.id,
            position,
            t.domain,
            t.title,
            t.status.as_str(),
            t.branch,
            t.note,
            json(&t.fields),
            t.acceptance.is_some(),
        ],
    )?;
    Ok(())
}

pub(crate) fn insert_links(tx: &Transaction<'_>, board_id: &str, t: &Task) -> Result<()> {
    for (position, label) in t.blocked_by.iter().enumerate() {
        insert_blocker(tx, board_id, &t.id, position as i64, label)?;
    }
    for (idx, item) in t.acceptance.iter().flatten().enumerate() {
        insert_acceptance(tx, board_id, &t.id, idx as i64 + 1, item)?;
    }
    Ok(())
}

pub(crate) fn insert_blocker(
    tx: &Transaction<'_>,
    board_id: &str,
    task_id: &str,
    position: i64,
    label: &str,
) -> Result<()> {
    let (task, epic) = if label.starts_with("epic:") {
        (None, Some(label))
    } else {
        (Some(label), None)
    };
    tx.execute(
        "INSERT INTO blockers (board_id, task_id, position, blocker_task, epic) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![board_id, task_id, position, task, epic],
    )?;
    Ok(())
}

pub(crate) fn insert_acceptance(
    tx: &Transaction<'_>,
    board_id: &str,
    task_id: &str,
    idx: i64,
    item: &AcceptanceItem,
) -> Result<()> {
    let state = match item.state {
        AcceptanceState::Open => "open",
        AcceptanceState::Met => "met",
    };
    tx.execute(
        "INSERT INTO acceptance (board_id, task_id, idx, text, check_ref, state) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![board_id, task_id, idx, item.text, item.check, state],
    )?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn insert_event(
    tx: &Transaction<'_>,
    board_id: &str,
    task_id: Option<&str>,
    actor: &str,
    op: &str,
    field: Option<&str>,
    old: &Value,
    new: &Value,
) -> Result<i64> {
    tx.execute(
        &format!(
            "INSERT INTO events (board_id, task_id, at, actor, op, field, old, new)
             VALUES (?1, ?2, {NOW}, ?3, ?4, ?5, ?6, ?7)"
        ),
        params![board_id, task_id, actor, op, field, json(old), json(new)],
    )?;
    Ok(tx.last_insert_rowid())
}

pub(crate) fn json<T: serde::Serialize + ?Sized>(value: &T) -> String {
    serde_json::to_string(value).expect("JSON value serializes")
}

pub(crate) fn parse_json<T: serde::de::DeserializeOwned>(
    column: &'static str,
    text: &str,
) -> Result<T> {
    serde_json::from_str(text).map_err(|source| StoreError::Json { column, source })
}

#[cfg(test)]
mod tests;
