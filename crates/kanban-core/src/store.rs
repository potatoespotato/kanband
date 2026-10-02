//! Хранилище SQLite (D1, D15). Пишет в него только демон (D26); здесь —
//! схема, импорт и чтение снимка.

use std::path::Path;

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::{Map, Value};

use std::collections::HashMap;

use crate::dump::Snapshot;
use crate::model::{AcceptanceItem, AcceptanceState, Board, Task};
use crate::mutation::{Change, Field, Mutation, Op};
use crate::validate::validate;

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
}

type Result<T> = std::result::Result<T, StoreError>;

/// Миграции по порядку; `PRAGMA user_version` = число применённых.
const MIGRATIONS: &[&str] = &[r#"
CREATE TABLE boards (
  id TEXT PRIMARY KEY,
  meta TEXT NOT NULL,
  domains TEXT NOT NULL,
  updated_at TEXT NOT NULL
);
CREATE TABLE tasks (
  board_id TEXT NOT NULL REFERENCES boards(id) ON DELETE CASCADE,
  id TEXT NOT NULL,
  position INTEGER NOT NULL,
  domain TEXT NOT NULL,
  title TEXT NOT NULL,
  status TEXT NOT NULL,
  branch TEXT,
  note TEXT NOT NULL,
  fields TEXT NOT NULL,
  has_acceptance INTEGER NOT NULL,
  taken_by TEXT,
  taken_at TEXT,
  version INTEGER NOT NULL DEFAULT 0,
  updated_at TEXT NOT NULL,
  PRIMARY KEY (board_id, id)
);
CREATE INDEX tasks_board_status ON tasks(board_id, status);
CREATE TABLE blockers (
  board_id TEXT NOT NULL,
  task_id TEXT NOT NULL,
  position INTEGER NOT NULL,
  label TEXT NOT NULL,
  PRIMARY KEY (board_id, task_id, label),
  FOREIGN KEY (board_id, task_id) REFERENCES tasks(board_id, id) ON DELETE CASCADE
);
CREATE INDEX blockers_label ON blockers(board_id, label);
CREATE TABLE acceptance (
  board_id TEXT NOT NULL,
  task_id TEXT NOT NULL,
  idx INTEGER NOT NULL,
  text TEXT NOT NULL,
  check_ref TEXT,
  state TEXT NOT NULL CHECK (state IN ('open', 'met')),
  PRIMARY KEY (board_id, task_id, idx),
  FOREIGN KEY (board_id, task_id) REFERENCES tasks(board_id, id) ON DELETE CASCADE
);
CREATE TABLE events (
  seq INTEGER PRIMARY KEY AUTOINCREMENT,
  board_id TEXT NOT NULL,
  task_id TEXT,
  at TEXT NOT NULL,
  actor TEXT NOT NULL,
  op TEXT NOT NULL,
  field TEXT,
  old TEXT,
  new TEXT
);
CREATE INDEX events_board_seq ON events(board_id, seq);
"#];

const NOW: &str = "strftime('%Y-%m-%dT%H:%M:%fZ', 'now')";

pub struct Store {
    conn: Connection,
}

impl Store {
    pub fn open(path: &Path) -> Result<Self> {
        Self::init(Connection::open(path)?)
    }

    pub fn open_in_memory() -> Result<Self> {
        Self::init(Connection::open_in_memory()?)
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

    /// Заменяет доску снимком целиком (D3: восстановление и перенос). Одно событие `import`.
    pub fn import(&mut self, board_id: &str, snapshot: &Snapshot, actor: &str) -> Result<i64> {
        let tx = self.conn.transaction()?;
        tx.execute("DELETE FROM boards WHERE id = ?1", [board_id])?;
        tx.execute(
            &format!(
                "INSERT INTO boards (id, meta, domains, updated_at) VALUES (?1, ?2, ?3, {NOW})"
            ),
            params![board_id, json(&snapshot.meta), json(&snapshot.domains)],
        )?;
        for (position, task) in snapshot.board.tasks.iter().enumerate() {
            insert_task(&tx, board_id, position, task)?;
        }
        let summary = serde_json::json!({ "tasks": snapshot.board.tasks.len() });
        tx.execute(
            &format!(
                "INSERT INTO events (board_id, task_id, at, actor, op, field, old, new)
                 VALUES (?1, NULL, {NOW}, ?2, 'import', NULL, NULL, ?3)"
            ),
            params![board_id, actor, json(&summary)],
        )?;
        let seq = tx.last_insert_rowid();
        tx.commit()?;
        Ok(seq)
    }

    pub fn load(&self, board_id: &str) -> Result<Snapshot> {
        load_snapshot(&self.conn, board_id)
    }
}

fn load_snapshot(conn: &Connection, board_id: &str) -> Result<Snapshot> {
    let row: Option<(String, String)> = conn
        .query_row(
            "SELECT meta, domains FROM boards WHERE id = ?1",
            [board_id],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let (meta, domains) = row.ok_or_else(|| StoreError::NoBoard(board_id.to_owned()))?;
    let meta: Map<String, Value> = parse_json("boards.meta", &meta)?;
    let domains: Vec<Map<String, Value>> = parse_json("boards.domains", &domains)?;
    let mut tasks = load_tasks(conn, board_id)?;
    attach_blockers(conn, board_id, &mut tasks)?;
    attach_acceptance(conn, board_id, &mut tasks)?;
    let epics = match meta.get("epics") {
        Some(Value::Object(m)) => m
            .iter()
            .map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_owned()))
            .collect(),
        _ => Default::default(),
    };
    Ok(Snapshot {
        meta,
        domains,
        board: Board { tasks, epics },
    })
}

fn load_tasks(conn: &Connection, board_id: &str) -> Result<Vec<Task>> {
    let mut stmt = conn.prepare(
        "SELECT id, domain, title, status, branch, note, fields, has_acceptance
             FROM tasks WHERE board_id = ?1 ORDER BY position",
    )?;
    let rows = stmt.query_map([board_id], |r| {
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
    rows.map(|row| {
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
    .collect()
}

fn attach_blockers(conn: &Connection, board_id: &str, tasks: &mut [Task]) -> Result<()> {
    let mut stmt = conn.prepare(
        "SELECT task_id, label FROM blockers WHERE board_id = ?1 ORDER BY task_id, position",
    )?;
    let rows = stmt.query_map([board_id], |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    })?;
    let index = index_by_id(tasks);
    for row in rows {
        let (task_id, label) = row?;
        if let Some(&i) = index.get(task_id.as_str()) {
            tasks[i].blocked_by.push(label);
        }
    }
    Ok(())
}

fn attach_acceptance(conn: &Connection, board_id: &str, tasks: &mut [Task]) -> Result<()> {
    let mut stmt = conn.prepare(
            "SELECT task_id, text, check_ref, state FROM acceptance WHERE board_id = ?1 ORDER BY task_id, idx",
        )?;
    let rows = stmt.query_map([board_id], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, Option<String>>(2)?,
            r.get::<_, String>(3)?,
        ))
    })?;
    let index = index_by_id(tasks);
    for row in rows {
        let (task_id, text, check, state) = row?;
        let state = if state == "met" {
            AcceptanceState::Met
        } else {
            AcceptanceState::Open
        };
        if let Some(&i) = index.get(task_id.as_str()) {
            tasks[i]
                .acceptance
                .get_or_insert_with(Vec::new)
                .push(AcceptanceItem { text, check, state });
        }
    }
    Ok(())
}

fn index_by_id(tasks: &[Task]) -> std::collections::HashMap<String, usize> {
    tasks
        .iter()
        .enumerate()
        .map(|(i, t)| (t.id.clone(), i))
        .collect()
}

fn insert_task(tx: &Transaction<'_>, board_id: &str, position: usize, t: &Task) -> Result<()> {
    tx.execute(
        &format!(
            "INSERT INTO tasks (board_id, id, position, domain, title, status, branch, note, fields,
                                has_acceptance, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, {NOW})"
        ),
        params![
            board_id,
            t.id,
            position as i64,
            t.domain,
            t.title,
            t.status.as_str(),
            t.branch,
            t.note,
            json(&t.fields),
            t.acceptance.is_some(),
        ],
    )?;
    for (position, label) in t.blocked_by.iter().enumerate() {
        tx.execute(
            "INSERT INTO blockers (board_id, task_id, position, label) VALUES (?1, ?2, ?3, ?4)",
            params![board_id, t.id, position as i64, label],
        )?;
    }
    for (idx, item) in t.acceptance.iter().flatten().enumerate() {
        insert_acceptance(tx, board_id, &t.id, idx, item)?;
    }
    Ok(())
}

fn insert_acceptance(
    tx: &Transaction<'_>,
    board_id: &str,
    task_id: &str,
    idx: usize,
    item: &AcceptanceItem,
) -> Result<()> {
    let state = match item.state {
        AcceptanceState::Open => "open",
        AcceptanceState::Met => "met",
    };
    tx.execute(
        "INSERT INTO acceptance (board_id, task_id, idx, text, check_ref, state)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        params![
            board_id,
            task_id,
            idx as i64 + 1,
            item.text,
            item.check,
            state
        ],
    )?;
    Ok(())
}

fn json<T: serde::Serialize + ?Sized>(value: &T) -> String {
    serde_json::to_string(value).expect("JSON value serializes")
}

fn parse_json<T: serde::de::DeserializeOwned>(column: &'static str, text: &str) -> Result<T> {
    serde_json::from_str(text).map_err(|source| StoreError::Json { column, source })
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ApplyOutcome {
    /// Записано; `seq` — диапазон новых событий.
    Applied { first_seq: i64, last_seq: i64 },
    /// `version` карточки изменилась с момента снимка: снимок устарел, повторить (D26).
    Conflict,
    /// После записи доска нарушает инварианты: транзакция откатилась.
    Invalid(Vec<String>),
}

impl Store {
    /// `id → version` всех карточек доски.
    pub fn versions(&self, board_id: &str) -> Result<HashMap<String, i64>> {
        let mut stmt = self
            .conn
            .prepare("SELECT id, version FROM tasks WHERE board_id = ?1")?;
        let rows = stmt.query_map([board_id], |r| Ok((r.get(0)?, r.get(1)?)))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn last_seq(&self, board_id: &str) -> Result<i64> {
        Ok(self.conn.query_row(
            "SELECT COALESCE(MAX(seq), 0) FROM events WHERE board_id = ?1",
            [board_id],
            |r| r.get(0),
        )?)
    }

    pub fn events_since(&self, board_id: &str, since: i64, limit: usize) -> Result<Vec<EventRow>> {
        let mut stmt = self.conn.prepare(
            "SELECT seq, board_id, task_id, at, actor, op, field, old, new FROM events
             WHERE board_id = ?1 AND seq > ?2 ORDER BY seq LIMIT ?3",
        )?;
        let rows = stmt.query_map(params![board_id, since, limit as i64], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, Option<String>>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, String>(5)?,
                r.get::<_, Option<String>>(6)?,
                r.get::<_, Option<String>>(7)?,
                r.get::<_, Option<String>>(8)?,
            ))
        })?;
        rows.map(|row| {
            let (seq, board_id, task_id, at, actor, op, field, old, new) = row?;
            let value = |text: Option<String>, column| match text {
                Some(t) => parse_json(column, &t),
                None => Ok(Value::Null),
            };
            Ok(EventRow {
                seq,
                board_id,
                task_id,
                at,
                actor,
                op,
                field,
                old: value(old, "events.old")?,
                new: value(new, "events.new")?,
            })
        })
        .collect()
    }

    /// Пишет мутацию, если `version` изменяемых карточек равны `expected` (D26).
    ///
    /// В той же транзакции доска перечитывается и проверяется `validate`: так
    /// ловятся гонки по карточкам, которые переход только читал.
    pub fn apply(
        &mut self,
        board_id: &str,
        mutation: &Mutation,
        actor: &str,
        expected: &HashMap<String, i64>,
    ) -> Result<ApplyOutcome> {
        let tx = self.conn.transaction()?;
        let mut touched: Vec<&str> = mutation
            .changes
            .iter()
            .filter(|c| c.field != Field::Created)
            .map(|c| c.task_id.as_str())
            .collect();
        touched.sort_unstable();
        touched.dedup();
        for id in &touched {
            let current: Option<i64> = tx
                .query_row(
                    "SELECT version FROM tasks WHERE board_id = ?1 AND id = ?2",
                    params![board_id, id],
                    |r| r.get(0),
                )
                .optional()?;
            if current != expected.get(*id).copied() {
                return Ok(ApplyOutcome::Conflict);
            }
        }
        let mut first_seq = None;
        for change in &mutation.changes {
            if !write_change(&tx, board_id, change)? {
                return Ok(ApplyOutcome::Conflict);
            }
            let seq = insert_event(&tx, board_id, actor, mutation.op.as_str(), change)?;
            first_seq.get_or_insert(seq);
        }
        for id in &touched {
            tx.execute(
                &format!(
                    "UPDATE tasks SET version = version + 1, updated_at = {NOW}
                     WHERE board_id = ?1 AND id = ?2"
                ),
                params![board_id, id],
            )?;
        }
        if mutation.op == Op::Take {
            for id in &touched {
                tx.execute(
                    &format!(
                        "UPDATE tasks SET taken_by = ?3, taken_at = {NOW} WHERE board_id = ?1 AND id = ?2"
                    ),
                    params![board_id, id, actor],
                )?;
            }
        }
        let errors = validate(&load_snapshot(&tx, board_id)?.board);
        if !errors.is_empty() {
            return Ok(ApplyOutcome::Invalid(errors));
        }
        let last_seq = tx.last_insert_rowid();
        tx.execute(
            &format!("UPDATE boards SET updated_at = {NOW} WHERE id = ?1"),
            [board_id],
        )?;
        tx.commit()?;
        Ok(ApplyOutcome::Applied {
            first_seq: first_seq.unwrap_or(last_seq),
            last_seq,
        })
    }
}

/// Одно изменение. `false` — карточка, которую создаёт `add`, уже есть (гонка нумерации).
fn write_change(tx: &Transaction<'_>, board_id: &str, change: &Change) -> Result<bool> {
    let id = change.task_id.as_str();
    let text = |column| -> Result<Option<String>> {
        serde_json::from_value(change.new.clone())
            .map_err(|source| StoreError::Json { column, source })
    };
    let set = |column: &str, value: &dyn rusqlite::ToSql| -> Result<()> {
        tx.execute(
            &format!("UPDATE tasks SET {column} = ?3 WHERE board_id = ?1 AND id = ?2"),
            params![board_id, id, value],
        )?;
        Ok(())
    };
    match &change.field {
        Field::Created => {
            let task: Task =
                serde_json::from_value(change.new.clone()).map_err(|source| StoreError::Json {
                    column: "events.new",
                    source,
                })?;
            let position: i64 = tx.query_row(
                "SELECT COALESCE(MAX(position), -1) + 1 FROM tasks WHERE board_id = ?1",
                [board_id],
                |r| r.get(0),
            )?;
            match insert_task(tx, board_id, position as usize, &task) {
                Err(StoreError::Sqlite(rusqlite::Error::SqliteFailure(e, _)))
                    if e.code == rusqlite::ErrorCode::ConstraintViolation =>
                {
                    return Ok(false);
                }
                other => other?,
            }
        }
        Field::Status => set("status", &change.new.as_str().unwrap_or_default())?,
        Field::Branch => set("branch", &text("tasks.branch")?)?,
        Field::Note => set("note", &text("tasks.note")?.unwrap_or_default())?,
        Field::Title => set("title", &text("tasks.title")?.unwrap_or_default())?,
        Field::Custom(name) => {
            let fields: String = tx.query_row(
                "SELECT fields FROM tasks WHERE board_id = ?1 AND id = ?2",
                params![board_id, id],
                |r| r.get(0),
            )?;
            let mut fields: Map<String, Value> = parse_json("tasks.fields", &fields)?;
            fields.insert(name.clone(), change.new.clone());
            set("fields", &json(&fields))?;
        }
        Field::BlockedBy => {
            let labels: Vec<String> =
                serde_json::from_value(change.new.clone()).map_err(|source| StoreError::Json {
                    column: "blockers",
                    source,
                })?;
            tx.execute(
                "DELETE FROM blockers WHERE board_id = ?1 AND task_id = ?2",
                params![board_id, id],
            )?;
            for (position, label) in labels.iter().enumerate() {
                tx.execute(
                    "INSERT INTO blockers (board_id, task_id, position, label) VALUES (?1, ?2, ?3, ?4)",
                    params![board_id, id, position as i64, label],
                )?;
            }
        }
        Field::Acceptance => {
            let items: Option<Vec<AcceptanceItem>> = serde_json::from_value(change.new.clone())
                .map_err(|source| StoreError::Json {
                    column: "acceptance",
                    source,
                })?;
            tx.execute(
                "DELETE FROM acceptance WHERE board_id = ?1 AND task_id = ?2",
                params![board_id, id],
            )?;
            set("has_acceptance", &items.is_some())?;
            for (idx, item) in items.iter().flatten().enumerate() {
                insert_acceptance(tx, board_id, id, idx, item)?;
            }
        }
    }
    Ok(true)
}

fn insert_event(
    tx: &Transaction<'_>,
    board_id: &str,
    actor: &str,
    op: &str,
    change: &Change,
) -> Result<i64> {
    tx.execute(
        &format!(
            "INSERT INTO events (board_id, task_id, at, actor, op, field, old, new)
             VALUES (?1, ?2, {NOW}, ?3, ?4, ?5, ?6, ?7)"
        ),
        params![
            board_id,
            change.task_id,
            actor,
            op,
            change.field.name(),
            json(&change.old),
            json(&change.new)
        ],
    )?;
    Ok(tx.last_insert_rowid())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dump;

    const DOC: &str = r#"{
  "meta": { "title": "t", "epics": { "epic:a": "A" } },
  "domains": [ { "key": "x", "title": "X", "key_gap": "g" } ],
  "tasks": [
    { "id": "x-2", "domain": "x", "title": "b", "status": "todo", "blocked_by": ["x-1", "epic:a"], "note": "", "layer": "" },
    { "id": "x-1", "domain": "x", "title": "a", "status": "in_progress", "blocked_by": [], "branch": "feat/a", "note": "n",
      "acceptance": [ { "text": "t1", "check": "c", "state": "met" }, { "text": "t2", "check": null, "state": "open" } ] },
    { "id": "x-3", "domain": "x", "title": "c", "status": "todo", "blocked_by": [], "note": "", "acceptance": [] }
  ]
}"#;

    #[test]
    fn import_then_load_round_trips() {
        let snapshot = dump::parse(DOC).unwrap();
        let mut store = Store::open_in_memory().unwrap();
        store.import("b", &snapshot, "test").unwrap();
        assert_eq!(store.load("b").unwrap(), snapshot);
        assert_eq!(store.board_ids().unwrap(), ["b"]);
    }

    #[test]
    fn reimport_replaces_board() {
        let snapshot = dump::parse(DOC).unwrap();
        let mut store = Store::open_in_memory().unwrap();
        store.import("b", &snapshot, "test").unwrap();
        let mut smaller = snapshot.clone();
        smaller.board.tasks.truncate(1);
        let seq = store.import("b", &smaller, "test").unwrap();
        assert_eq!(seq, 2);
        assert_eq!(store.load("b").unwrap().board.tasks.len(), 1);
    }

    #[test]
    fn boards_in_one_storage_are_separate() {
        let snapshot = dump::parse(DOC).unwrap();
        let mut store = Store::open_in_memory().unwrap();
        store.import("a", &snapshot, "test").unwrap();
        store.import("b", &snapshot, "test").unwrap();
        store
            .import("a", &dump::Snapshot::default(), "test")
            .unwrap();
        assert_eq!(store.load("b").unwrap().board.tasks.len(), 3);
        assert!(store.load("a").unwrap().board.tasks.is_empty());
        assert!(matches!(store.load("zz"), Err(StoreError::NoBoard(_))));
    }

    #[test]
    fn reopen_keeps_schema_version() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("k.db");
        Store::open(&path).unwrap();
        let store = Store::open(&path).unwrap();
        let v: i64 = store
            .conn
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(v, MIGRATIONS.len() as i64);
    }

    use crate::config::BoardRules;
    use crate::transitions as tr;

    fn store_with_doc() -> (Store, Snapshot) {
        let snapshot = dump::parse(DOC).unwrap();
        let mut store = Store::open_in_memory().unwrap();
        store.import("b", &snapshot, "test").unwrap();
        (store, snapshot)
    }

    fn rules() -> BoardRules {
        serde_norway::from_str("repos:\n  r: { path: /p, integration_branch: qa }\nfields:\n  layer: { default: \"\" }\n").unwrap()
    }

    type Step = Box<dyn Fn(&Board) -> Mutation>;

    #[test]
    fn apply_matches_in_memory_board() {
        let (mut store, snapshot) = store_with_doc();
        let mut expected = snapshot.board.clone();
        let steps: Vec<Step> = vec![
            Box::new(|b| tr::acceptance_met(b, "x-1", 2, "t.py::ok").unwrap()),
            Box::new(|b| tr::ready(b, &rules(), "x-1", "feat/a").unwrap()),
            Box::new(|b| tr::done(b, "x-1").unwrap()),
            Box::new(|b| tr::acceptance_add(b, "x-3", &["c1".into()]).unwrap()),
            Box::new(|b| {
                tr::add(
                    b,
                    &rules(),
                    tr::NewTask {
                        domain: "x".into(),
                        title: "new".into(),
                        ..Default::default()
                    },
                )
                .unwrap()
            }),
            Box::new(|b| tr::unblock(b, "epic:a").unwrap()),
            Box::new(|b| tr::take(b, "x-2").unwrap()),
        ];
        for step in steps {
            let m = step(&expected);
            let versions = store.versions("b").unwrap();
            let outcome = store.apply("b", &m, "agent", &versions).unwrap();
            assert!(
                matches!(outcome, ApplyOutcome::Applied { .. }),
                "{:?}: {outcome:?}",
                m.op
            );
            expected.apply(&m).unwrap();
            assert_eq!(store.load("b").unwrap().board, expected, "после {:?}", m.op);
        }
        assert_eq!(expected.get("x-4").unwrap().title, "new");
    }

    #[test]
    fn stale_version_conflicts_and_writes_nothing() {
        let (mut store, snapshot) = store_with_doc();
        let stale = store.versions("b").unwrap();
        let first = tr::acceptance_met(&snapshot.board, "x-1", 2, "a").unwrap();
        store.apply("b", &first, "agent-1", &stale).unwrap();
        let second = tr::acceptance_met(&snapshot.board, "x-1", 2, "b").unwrap();
        let before = store.last_seq("b").unwrap();
        assert_eq!(
            store.apply("b", &second, "agent-2", &stale).unwrap(),
            ApplyOutcome::Conflict
        );
        assert_eq!(store.last_seq("b").unwrap(), before);
    }

    #[test]
    fn invariant_violation_rolls_back() {
        let (mut store, snapshot) = store_with_doc();
        // done x-1 без снятия блокера с x-2: «blocked_by содержит закрытую».
        let mut m = tr::done(&snapshot.board, "x-1").unwrap();
        m.changes.retain(|c| c.task_id == "x-1");
        let versions = store.versions("b").unwrap();
        let outcome = store.apply("b", &m, "agent", &versions).unwrap();
        assert!(
            matches!(&outcome, ApplyOutcome::Invalid(e) if e[0].contains("закрытую x-1")),
            "{outcome:?}"
        );
        assert_eq!(store.load("b").unwrap().board, snapshot.board);
    }

    #[test]
    fn events_record_actor_field_old_new() {
        let (mut store, snapshot) = store_with_doc();
        let m = tr::take(&snapshot.board, "x-3").unwrap();
        let versions = store.versions("b").unwrap();
        store.apply("b", &m, "sess-1@feat/a", &versions).unwrap();
        let events = store.events_since("b", 1, 10).unwrap();
        assert_eq!(events.len(), 1);
        let e = &events[0];
        assert_eq!(
            (e.op.as_str(), e.field.as_deref(), e.actor.as_str()),
            ("take", Some("status"), "sess-1@feat/a")
        );
        assert_eq!(
            (e.old.clone(), e.new.clone()),
            (serde_json::json!("todo"), serde_json::json!("in_progress"))
        );
        assert_eq!(store.versions("b").unwrap()["x-3"], 1);
    }
}
