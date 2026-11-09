use super::*;
use crate::command::Command;
use crate::config::BoardRules;
use crate::dump;
use crate::fields::Edit;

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

fn store() -> (Store, Snapshot) {
    let snapshot = dump::parse(DOC).unwrap();
    let mut store = Store::open_in_memory().unwrap();
    store.import("b", &snapshot, "test").unwrap();
    (store, snapshot)
}

fn rules() -> BoardRules {
    serde_norway::from_str("repos:\n  r: { path: /p, integration_branch: qa }\n").unwrap()
}

#[test]
fn import_then_read_round_trips() {
    let (store, snapshot) = store();
    assert_eq!(store.board("b").unwrap(), snapshot.board);
    assert_eq!(store.board_ids().unwrap(), ["b"]);
    assert_eq!(
        store.meta("b").unwrap()["epics"],
        serde_json::json!({ "epic:a": "A" })
    );
}

#[test]
fn reimport_replaces_board_and_boards_are_separate() {
    let (mut store, snapshot) = store();
    store.import("c", &snapshot, "test").unwrap();
    let mut smaller = snapshot.clone();
    smaller.board.tasks.retain(|t| t.id == "x-3");
    store.import("b", &smaller, "test").unwrap();
    assert_eq!(store.tasks("b", &Filter::default()).unwrap().len(), 1);
    assert_eq!(store.tasks("c", &Filter::default()).unwrap().len(), 3);
    assert!(matches!(store.meta("zz"), Err(StoreError::NoBoard(_))));
}

#[test]
fn filter_runs_in_sql() {
    let (store, _) = store();
    let by_status = Filter {
        status: Some(Status::Todo),
        ..Filter::default()
    };
    let ids: Vec<String> = store
        .tasks("b", &by_status)
        .unwrap()
        .into_iter()
        .map(|t| t.id)
        .collect();
    assert_eq!(ids, ["x-2", "x-3"]);
    let by_field = Filter {
        fields: vec![("layer".into(), "".into())],
        ..Filter::default()
    };
    assert_eq!(store.tasks("b", &by_field).unwrap()[0].id, "x-2");
    assert_eq!(
        store
            .task("b", "x-1")
            .unwrap()
            .unwrap()
            .acceptance
            .unwrap()
            .len(),
        2
    );
    assert!(store.task("b", "nope").unwrap().is_none());
}

#[test]
fn domains_counted_by_group_by() {
    let (store, _) = store();
    let rules = crate::config::DomainRules::default();
    let d = store.domains("b", &rules, None).unwrap();
    assert_eq!(d[0]["counts"], serde_json::json!({ "без слоя": "0/3" }));
    assert_eq!(d[0]["gaps"], 3);
    assert_eq!(d[0]["key_gap"], "g");
}

#[test]
fn schema_rejects_broken_invariants_even_without_ops() {
    let (store, _) = store();
    let tx = |sql: &str| {
        store
            .conn
            .execute(sql, [])
            .map(|_| ())
            .unwrap_err()
            .to_string()
    };
    assert!(tx("UPDATE tasks SET status = 'done' WHERE id = 'x-1'").contains("чужом blocked_by"));
    assert!(
        tx("UPDATE tasks SET status = 'to_merge' WHERE id = 'x-1'")
            .contains("незакрытым acceptance")
    );
    assert!(tx("UPDATE tasks SET status = 'todo' WHERE id = 'x-1'").contains("закрытыми пунктами"));
    assert!(tx("UPDATE tasks SET status = 'wat' WHERE id = 'x-1'").contains("CHECK"));
    assert!(tx("INSERT INTO blockers (board_id, task_id, position, blocker_task) VALUES ('b', 'x-3', 0, 'ghost')").contains("FOREIGN KEY"));
    assert!(tx("INSERT INTO blockers (board_id, task_id, position, epic) VALUES ('b', 'x-3', 0, 'epic:ghost')").contains("FOREIGN KEY"));
    assert!(
        tx("UPDATE acceptance SET state = 'met' WHERE task_id = 'x-1' AND idx = 2")
            .contains("CHECK")
    );
}

#[test]
fn commit_writes_events_versions_and_taken_by() {
    let (mut store, _) = store();
    let take = Command::Take { id: "x-3".into() };
    let done = store
        .commit("b", &take, &rules(), "sess-1@feat/a", None)
        .unwrap();
    assert!(matches!(done, Committed::Applied { ref summary, .. } if summary == "take x-3"));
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
    let (version, taken_by): (i64, String) = store
        .conn
        .query_row(
            "SELECT version, taken_by FROM tasks WHERE id = 'x-3'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!((version, taken_by.as_str()), (1, "sess-1@feat/a"));
}

#[test]
fn prepare_rolls_back_and_shows_before_after() {
    let (mut store, _) = store();
    let cmd = Command::Done { id: "x-1".into() };
    let p = store.prepare("b", &cmd, &rules()).unwrap();
    assert_eq!(
        p.before.keys().collect::<Vec<_>>(),
        ["x-1", "x-2"],
        "done трогает и зависимую"
    );
    assert_eq!(p.after["x-1"].status, Status::Done);
    assert_eq!(p.after["x-2"].blocked_by, ["epic:a"]);
    assert_eq!(
        store.task("b", "x-1").unwrap().unwrap().status,
        Status::InProgress,
        "prepare не пишет"
    );
    assert_eq!(store.last_seq("b").unwrap(), 1);
}

#[test]
fn commit_after_concurrent_write_conflicts() {
    let (mut store, _) = store();
    let note = |n: &str| Command::Edit {
        id: "x-3".into(),
        edit: Edit {
            note: Some(n.into()),
            ..Edit::default()
        },
    };
    let checked = store.prepare("b", &note("mine"), &rules()).unwrap();
    store
        .commit("b", &note("theirs"), &rules(), "other", None)
        .unwrap();
    let before = store.last_seq("b").unwrap();
    assert_eq!(
        store
            .commit("b", &note("mine"), &rules(), "me", Some(&checked))
            .unwrap(),
        Committed::Conflict
    );
    assert_eq!(
        store.last_seq("b").unwrap(),
        before,
        "конфликт ничего не пишет"
    );
    let fresh = store.prepare("b", &note("mine"), &rules()).unwrap();
    assert!(matches!(
        store
            .commit("b", &note("mine"), &rules(), "me", Some(&fresh))
            .unwrap(),
        Committed::Applied { .. }
    ));
}

#[test]
fn create_makes_empty_board_once() {
    let mut store = Store::open_in_memory().unwrap();
    store.create("n", Some("New"), "me").unwrap();
    assert!(store.tasks("n", &Filter::default()).unwrap().is_empty());
    assert_eq!(store.meta("n").unwrap()["title"], "New");
    assert!(matches!(
        store.create("n", None, "me"),
        Err(StoreError::Kanban(KanbanError::Rejected(_)))
    ));
    let take = Command::Take { id: "zz-1".into() };
    assert!(matches!(
        store.commit("n", &take, &rules(), "me", None),
        Err(StoreError::Kanban(KanbanError::NotFound(_)))
    ));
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

#[test]
fn edit_moves_updated_at_and_keeps_created_at() {
    let (mut store, _) = store();
    let before = store.times("b").unwrap();
    assert_eq!(
        before.keys().collect::<Vec<_>>(),
        ["x-1", "x-2", "x-3"],
        "время у каждой карточки"
    );
    assert!(
        before
            .values()
            .all(|t| t.created_at == t.updated_at && !t.created_at.is_empty())
    );
    // NOW — миллисекунды: пауза, чтобы правка легла в другое время.
    std::thread::sleep(std::time::Duration::from_millis(5));
    let note = Command::Edit {
        id: "x-3".into(),
        edit: Edit {
            note: Some("n".into()),
            ..Edit::default()
        },
    };
    store.commit("b", &note, &rules(), "me", None).unwrap();
    let after = store.times("b").unwrap();
    assert_eq!(after["x-3"].created_at, before["x-3"].created_at);
    assert!(after["x-3"].updated_at > before["x-3"].updated_at);
    assert_eq!(after["x-1"], before["x-1"], "чужая карточка не тронута");
}

#[test]
fn migration_backfills_created_at_from_updated_at() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("k.db");
    {
        let conn = Connection::open(&path).unwrap();
        conn.execute_batch(MIGRATIONS[0]).unwrap();
        conn.pragma_update(None, "user_version", 1).unwrap();
        conn.execute_batch(
            "INSERT INTO boards (id, meta, updated_at) VALUES ('b', '{}', '2026-01-01T00:00:00.000Z');
             INSERT INTO tasks (board_id, id, position, domain, title, status, note, fields,
                                has_acceptance, updated_at)
             VALUES ('b', 'x-1', 0, 'x', 't', 'todo', '', '{}', 0, '2026-01-02T00:00:00.000Z');",
        )
        .unwrap();
    }
    let store = Store::open(&path).unwrap();
    assert_eq!(
        store.times("b").unwrap()["x-1"],
        TaskTimes {
            created_at: "2026-01-02T00:00:00.000Z".into(),
            updated_at: "2026-01-02T00:00:00.000Z".into(),
        }
    );
}

fn rules_with_defaults() -> BoardRules {
    serde_norway::from_str(
        "repos:\n  r: { path: /p, integration_branch: qa }\n\
         fields:\n  layer: { default: \"\" }\n  repo: { default: back, choices: [back, docs] }\n  note2: { nullable: true }\n",
    )
    .unwrap()
}

#[test]
fn backfill_defaults_fills_only_missing_keys() {
    let (mut store, _) = store();
    // x-3: ключ есть с явным null — не трогается; x-2: layer "" уже есть.
    store
        .conn
        .execute(
            "UPDATE tasks SET fields = json_set(fields, '$.repo', json('null')) WHERE id = 'x-3'",
            [],
        )
        .unwrap();
    let before = store.last_seq("b").unwrap();

    let seq = store
        .backfill_defaults("b", &rules_with_defaults(), "kanband")
        .unwrap();

    let tasks = store.tasks("b", &Filter::default()).unwrap();
    let field = |id: &str, name: &str| {
        tasks
            .iter()
            .find(|t| t.id == id)
            .unwrap()
            .fields
            .get(name)
            .cloned()
    };
    assert_eq!(field("x-1", "repo"), Some(Value::from("back")));
    assert_eq!(field("x-2", "repo"), Some(Value::from("back")));
    assert_eq!(field("x-3", "repo"), Some(Value::Null));
    assert_eq!(field("x-1", "layer"), Some(Value::from("")));
    // Поле без default не дозаполняется.
    assert_eq!(field("x-1", "note2"), None);

    // Одно событие на поле: task_id NULL, op backfill, new — значение и число карточек.
    let events = store.events_since("b", before, 100).unwrap();
    assert_eq!(seq, events.last().map(|e| e.seq));
    let summary: Vec<(Option<String>, String, Option<String>, Value)> = events
        .into_iter()
        .map(|e| (e.task_id, e.op, e.field, e.new))
        .collect();
    assert_eq!(
        summary,
        [
            (
                None,
                "backfill".into(),
                Some("layer".into()),
                serde_json::json!({ "value": "", "tasks": 2 })
            ),
            (
                None,
                "backfill".into(),
                Some("repo".into()),
                serde_json::json!({ "value": "back", "tasks": 2 })
            ),
        ]
    );
}

#[test]
fn backfill_defaults_is_idempotent() {
    let (mut store, _) = store();
    let rules = rules_with_defaults();
    store.backfill_defaults("b", &rules, "kanband").unwrap();
    let seq = store.last_seq("b").unwrap();
    assert_eq!(
        store.backfill_defaults("b", &rules, "kanband").unwrap(),
        None
    );
    assert_eq!(store.last_seq("b").unwrap(), seq);
}
