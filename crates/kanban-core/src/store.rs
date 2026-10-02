//! Хранилище SQLite (D1, D15). Пишет в него только демон (D26); здесь —
//! схема, импорт и чтение снимка.

use std::path::Path;

use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde_json::{Map, Value};

use crate::dump::Snapshot;
use crate::model::{AcceptanceItem, AcceptanceState, Board, Task};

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
        let row: Option<(String, String)> = self
            .conn
            .query_row(
                "SELECT meta, domains FROM boards WHERE id = ?1",
                [board_id],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .optional()?;
        let (meta, domains) = row.ok_or_else(|| StoreError::NoBoard(board_id.to_owned()))?;
        let meta: Map<String, Value> = parse_json("boards.meta", &meta)?;
        let domains: Vec<Map<String, Value>> = parse_json("boards.domains", &domains)?;
        let mut tasks = self.load_tasks(board_id)?;
        self.attach_blockers(board_id, &mut tasks)?;
        self.attach_acceptance(board_id, &mut tasks)?;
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

    fn load_tasks(&self, board_id: &str) -> Result<Vec<Task>> {
        let mut stmt = self.conn.prepare(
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

    fn attach_blockers(&self, board_id: &str, tasks: &mut [Task]) -> Result<()> {
        let mut stmt = self.conn.prepare(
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

    fn attach_acceptance(&self, board_id: &str, tasks: &mut [Task]) -> Result<()> {
        let mut stmt = self.conn.prepare(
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
        tx.execute(
            "INSERT INTO acceptance (board_id, task_id, idx, text, check_ref, state)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                board_id,
                t.id,
                idx as i64 + 1,
                item.text,
                item.check,
                match item.state {
                    AcceptanceState::Open => "open",
                    AcceptanceState::Met => "met",
                }
            ],
        )?;
    }
    Ok(())
}

fn json<T: serde::Serialize + ?Sized>(value: &T) -> String {
    serde_json::to_string(value).expect("JSON value serializes")
}

fn parse_json<T: serde::de::DeserializeOwned>(column: &'static str, text: &str) -> Result<T> {
    serde_json::from_str(text).map_err(|source| StoreError::Json { column, source })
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
}
