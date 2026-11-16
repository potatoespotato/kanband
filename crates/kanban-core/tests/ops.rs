//! Контракт переходов — предусловия и эффекты `apply_*` из `scripts/kanban.py`,
//! теперь на операциях хранилища. После каждой записи `validate` подтверждает,
//! что схема и инварианты в Rust согласны.

#![cfg(feature = "store")]

use kanban_core::command::Command;
use kanban_core::config::BoardRules;
use kanban_core::dump::Snapshot;
use kanban_core::fields::{Edit, NewTask};
use kanban_core::store::{Committed, Store, StoreError};
use kanban_core::validate::validate;
use kanban_core::{AcceptanceItem, AcceptanceState, Board, KanbanError, Status, Task};
use serde_json::{Value, json};

fn task(id: &str, status: Status) -> Task {
    Task {
        id: id.into(),
        domain: id.rsplit_once('-').unwrap().0.into(),
        title: format!("title {id}"),
        status,
        blocked_by: vec![],
        branch: (status == Status::ToMerge).then(|| "feat/x".into()),
        note: String::new(),
        acceptance: Some(vec![]),
        fields: [("repo".to_owned(), json!("back"))].into_iter().collect(),
    }
}

fn met(text: &str) -> AcceptanceItem {
    AcceptanceItem {
        text: text.into(),
        check: Some("tests/x.py::t".into()),
        state: AcceptanceState::Met,
    }
}

fn rules() -> BoardRules {
    serde_norway::from_str(
        r#"
repos:
  back: { path: /p, integration_branch: qa }
  front: { path: /f, integration_branch: feat/front-admin }
fields:
  repo: { default: back }
  layer: { default: "" }
  kind: { default: todo, choices: [todo, stub, divergence] }
  severity: { nullable: true, choices: [HIGH, MEDIUM, LOW] }
  locked: { editable: false }
on_diverge:
  set_fields: { kind: divergence, layer: divergence }
"#,
    )
    .unwrap()
}

struct B {
    store: Store,
}

impl B {
    fn new(tasks: Vec<Task>) -> Self {
        let mut store = Store::open_in_memory().unwrap();
        let board = Board {
            tasks,
            epics: [("epic:users".to_owned(), "users".to_owned())].into(),
        };
        store
            .import(
                "b",
                &Snapshot {
                    board,
                    ..Snapshot::default()
                },
                "test",
            )
            .unwrap();
        Self { store }
    }

    fn run(&mut self, cmd: Command) -> Result<String, KanbanError> {
        match self.store.commit("b", &cmd, &rules(), "agent", None) {
            Ok(Committed::Applied { summary, .. }) => {
                let board = self.store.board("b").unwrap();
                assert!(
                    validate(&board).is_empty(),
                    "инварианты после {cmd:?}: {:?}",
                    validate(&board)
                );
                Ok(summary)
            }
            Ok(Committed::Conflict) => panic!("конфликт без checked"),
            Err(StoreError::Kanban(e)) => Err(e),
            Err(e) => panic!("сбой хранилища: {e}"),
        }
    }

    fn ok(&mut self, cmd: Command) -> String {
        self.run(cmd).unwrap()
    }

    fn rejected(&mut self, cmd: Command) -> String {
        match self.run(cmd) {
            Err(KanbanError::Rejected(msg)) => msg,
            other => panic!("ожидался отказ, получено {other:?}"),
        }
    }

    fn get(&self, id: &str) -> Task {
        self.store.task("b", id).unwrap().unwrap()
    }
}

fn id(s: &str) -> String {
    s.into()
}

#[test]
fn take_moves_free_todo_to_in_progress() {
    let mut b = B::new(vec![task("a-1", Status::Todo)]);
    assert_eq!(b.ok(Command::Take { id: id("a-1") }), "take a-1");
    assert_eq!(b.get("a-1").status, Status::InProgress);
}

#[test]
fn take_rejects_non_todo_blocked_and_missing() {
    let mut blocked = task("a-2", Status::Todo);
    blocked.blocked_by = vec!["epic:users".into()];
    let mut b = B::new(vec![task("a-1", Status::InProgress), blocked]);
    assert!(
        b.rejected(Command::Take { id: id("a-1") })
            .contains("взять можно только 'todo'")
    );
    assert!(
        b.rejected(Command::Take { id: id("a-2") })
            .contains("заблокирована (epic:users)")
    );
    assert_eq!(
        b.run(Command::Take { id: id("zz-1") }),
        Err(KanbanError::NotFound("zz-1".into()))
    );
}

#[test]
fn ready_requires_closed_acceptance_and_feature_branch() {
    let ready = |branch: &str| Command::Ready {
        id: id("a-1"),
        branch: branch.into(),
    };
    let mut b = B::new(vec![task("a-1", Status::InProgress)]);
    assert!(b.rejected(ready("feat/x")).contains("acceptance пуст"));

    let mut t = task("a-1", Status::InProgress);
    t.acceptance = Some(vec![met("one"), AcceptanceItem::open("two")]);
    let mut b = B::new(vec![t.clone()]);
    assert!(b.rejected(ready("feat/x")).contains("не закрыты: #2"));

    t.acceptance = Some(vec![met("one")]);
    let mut b = B::new(vec![t]);
    assert!(b.rejected(ready("qa")).contains("не годится"));
    assert!(b.rejected(ready("")).contains("не годится"));
    assert_eq!(b.ok(ready("feat/x")), "ready a-1 (feat/x)");
    let t = b.get("a-1");
    assert_eq!(
        (t.status, t.branch.as_deref()),
        (Status::ToMerge, Some("feat/x"))
    );
}

#[test]
fn ready_uses_integration_branch_of_task_repo() {
    let mut t = task("a-1", Status::InProgress);
    t.acceptance = Some(vec![met("one")]);
    t.fields.insert("repo".into(), json!("front"));
    let mut b = B::new(vec![t]);
    assert!(
        b.rejected(Command::Ready {
            id: id("a-1"),
            branch: "feat/front-admin".into()
        })
        .contains("не годится")
    );
    b.ok(Command::Ready {
        id: id("a-1"),
        branch: "qa".into(),
    });
}

#[test]
fn unready_keeps_branch() {
    let mut t = task("a-1", Status::ToMerge);
    t.acceptance = Some(vec![met("one")]);
    let mut b = B::new(vec![t, task("a-2", Status::Todo)]);
    assert!(
        b.rejected(Command::Unready { id: id("a-2") })
            .contains("только 'to_merge'")
    );
    b.ok(Command::Unready { id: id("a-1") });
    let t = b.get("a-1");
    assert_eq!(
        (t.status, t.branch.as_deref()),
        (Status::InProgress, Some("feat/x"))
    );
}

#[test]
fn reset_clears_branch_and_reopens_acceptance() {
    let mut t = task("a-1", Status::ToMerge);
    t.acceptance = Some(vec![met("one")]);
    let mut b = B::new(vec![t, task("a-2", Status::Done)]);
    assert!(
        b.rejected(Command::Reset { id: id("a-2") })
            .contains("из in_progress/to_merge")
    );
    b.ok(Command::Reset { id: id("a-1") });
    let t = b.get("a-1");
    assert_eq!((t.status, t.branch.as_deref()), (Status::Todo, None));
    assert_eq!(t.acceptance, Some(vec![AcceptanceItem::open("one")]));
}

#[test]
fn reset_keeps_missing_acceptance_missing() {
    let mut t = task("a-1", Status::InProgress);
    t.acceptance = None;
    let mut b = B::new(vec![t]);
    b.ok(Command::Reset { id: id("a-1") });
    assert_eq!(b.get("a-1").acceptance, None);
}

#[test]
fn done_unblocks_dependents_only_from_this_label() {
    let mut dep = task("b-1", Status::Todo);
    dep.blocked_by = vec!["a-1".into(), "epic:users".into()];
    let mut b = B::new(vec![
        task("a-1", Status::InProgress),
        dep,
        task("a-2", Status::Divergence),
    ]);
    assert!(
        b.rejected(Command::Done { id: id("a-2") })
            .contains("уже закрыта")
    );
    assert_eq!(b.ok(Command::Done { id: id("a-1") }), "close a-1");
    assert_eq!(b.get("b-1").blocked_by, ["epic:users"]);
}

#[test]
fn diverge_requires_note_and_no_dependents() {
    let mut dep = task("b-1", Status::Todo);
    dep.blocked_by = vec!["a-1".into()];
    let mut b = B::new(vec![
        task("a-1", Status::Todo),
        dep,
        task("a-2", Status::Done),
    ]);
    let diverge = |i: &str, note: &str| Command::Diverge {
        id: id(i),
        note: note.into(),
    };
    assert!(
        b.rejected(diverge("a-2", "n"))
            .contains("только 'todo'/'in_progress'")
    );
    assert!(
        b.rejected(diverge("a-1", "  "))
            .contains("--note обязателен")
    );
    assert!(b.rejected(diverge("a-1", "why")).contains("блокирует b-1"));

    let mut b = B::new(vec![task("a-1", Status::InProgress)]);
    b.ok(diverge("a-1", "why"));
    let t = b.get("a-1");
    assert_eq!(
        (t.status, t.note.as_str(), t.branch.as_deref()),
        (Status::Divergence, "why", None)
    );
    assert_eq!(
        (t.fields["kind"].clone(), t.fields["layer"].clone()),
        (json!("divergence"), json!("divergence"))
    );
}

#[test]
fn block_and_unblock() {
    let mut b = B::new(vec![task("a-1", Status::Todo), task("a-2", Status::Todo)]);
    let block = |i: &str, l: &str| Command::Block {
        id: id(i),
        label: l.into(),
    };
    assert_eq!(
        b.run(block("a-1", "a-9")),
        Err(KanbanError::NotFound("a-9".into()))
    );
    assert!(
        b.rejected(block("a-1", "epic:nope"))
            .contains("неизвестный эпик")
    );
    b.ok(block("a-1", "a-2"));
    assert!(
        b.rejected(block("a-1", "a-2"))
            .contains("уже заблокирована")
    );
    b.ok(block("a-2", "epic:users"));
    b.ok(Command::Unblock {
        label: "epic:users".into(),
        id: None,
    });
    assert!(b.get("a-2").blocked_by.is_empty());
    assert!(
        b.rejected(Command::Unblock {
            label: "epic:users".into(),
            id: None,
        })
        .contains("не встречается")
    );
}

#[test]
fn unblock_one_card_keeps_label_on_others() {
    let mut b = B::new(vec![
        task("a-1", Status::Todo),
        task("a-2", Status::Todo),
        task("a-3", Status::Todo),
    ]);
    for i in ["a-1", "a-2"] {
        b.ok(Command::Block {
            id: id(i),
            label: "a-3".into(),
        });
    }
    let unblock = |i: &str| Command::Unblock {
        label: "a-3".into(),
        id: Some(id(i)),
    };
    b.ok(unblock("a-1"));
    assert!(b.get("a-1").blocked_by.is_empty());
    assert_eq!(b.get("a-2").blocked_by, ["a-3"]);
    assert!(b.rejected(unblock("a-1")).contains("не заблокирована"));
    assert_eq!(
        b.run(unblock("a-9")),
        Err(KanbanError::NotFound("a-9".into()))
    );
}

#[test]
fn acceptance_add_met_clear() {
    let mut b = B::new(vec![
        task("a-1", Status::InProgress),
        task("a-2", Status::Done),
        task("a-3", Status::Todo),
    ]);
    let add = |i: &str, texts: &[&str]| Command::AcceptanceAdd {
        id: id(i),
        texts: texts.iter().map(|s| s.to_string()).collect(),
    };
    let met = |i: &str, n: usize, c: &str| Command::AcceptanceMet {
        id: id(i),
        index: n,
        check: c.into(),
    };
    assert!(
        b.rejected(add("a-2", &["x"]))
            .contains("только в todo/in_progress")
    );
    assert!(b.rejected(add("a-1", &[" "])).contains("пустой критерий"));
    assert_eq!(b.ok(add("a-1", &["one", "two"])), "acceptance a-1 (+2)");
    assert!(
        b.rejected(add("a-1", &["one"]))
            .contains("уже заведён: one")
    );
    assert!(b.rejected(met("a-1", 3, "c")).contains("#3 нет (всего 2)"));
    assert!(
        b.rejected(met("a-1", 1, " "))
            .contains("--check обязателен")
    );
    b.ok(met("a-1", 2, " t.py::x "));
    assert_eq!(
        b.get("a-1").acceptance.unwrap()[1].check.as_deref(),
        Some("t.py::x")
    );
    b.ok(add("a-3", &["draft"]));
    assert!(b.rejected(met("a-3", 1, "c")).contains("status=todo"));
    b.ok(Command::AcceptanceClear { id: id("a-1") });
    assert!(
        b.rejected(Command::AcceptanceClear { id: id("a-1") })
            .contains("уже пуст")
    );
}

#[test]
fn add_numbers_per_domain_and_fills_defaults() {
    let mut b = B::new(vec![
        task("a-1", Status::Done),
        task("a-7", Status::Todo),
        task("b-3", Status::Todo),
    ]);
    let new = NewTask {
        domain: "a".into(),
        title: "T".into(),
        blocked_by: vec!["a-7".into()],
        ..NewTask::default()
    };
    assert_eq!(b.ok(Command::Add { task: new }), "add a-8");
    let t = b.get("a-8");
    assert_eq!(
        (t.fields["kind"].clone(), t.fields["severity"].clone()),
        (json!("todo"), Value::Null)
    );
    assert_eq!(
        (t.acceptance, t.blocked_by),
        (Some(vec![]), vec!["a-7".to_owned()])
    );
}

#[test]
fn add_validates_fields_and_blockers() {
    let mut b = B::new(vec![task("a-1", Status::Done)]);
    let with = |k: &str, v: Value| Command::Add {
        task: NewTask {
            domain: "a".into(),
            title: "T".into(),
            fields: [(k.to_owned(), v)].into_iter().collect(),
            ..NewTask::default()
        },
    };
    assert!(b.rejected(with("nope", json!(1))).contains("не объявлено"));
    assert!(b.rejected(with("kind", json!("bad"))).contains("не из"));
    let blocked = |l: &str| Command::Add {
        task: NewTask {
            domain: "a".into(),
            title: "T".into(),
            blocked_by: vec![l.into()],
            ..NewTask::default()
        },
    };
    assert_eq!(
        b.run(blocked("x-1")),
        Err(KanbanError::NotFound("x-1".into()))
    );
    // Закрытая карточка не может быть блокером: держит триггер схемы.
    assert!(
        matches!(b.run(blocked("a-1")), Err(KanbanError::Invariant(m)) if m.contains("закрытую"))
    );
}

#[test]
fn edit_respects_schema() {
    let mut b = B::new(vec![task("a-1", Status::Todo)]);
    let edit = |e: Edit| Command::Edit {
        id: id("a-1"),
        edit: e,
    };
    let fields = |k: &str, v: Value| Edit {
        fields: [(k.to_owned(), v)].into_iter().collect(),
        ..Edit::default()
    };
    assert!(b.rejected(edit(Edit::default())).contains("нечего править"));
    assert!(
        b.rejected(edit(fields("locked", json!("x"))))
            .contains("не редактируется")
    );
    let e = Edit {
        title: Some("New".into()),
        ..fields("severity", json!("HIGH"))
    };
    assert_eq!(b.ok(edit(e)), "edit a-1 (severity, title)");
    assert_eq!(
        (b.get("a-1").title, b.get("a-1").fields["severity"].clone()),
        ("New".to_owned(), json!("HIGH"))
    );
    b.ok(edit(fields("severity", json!(""))));
    assert_eq!(b.get("a-1").fields["severity"], Value::Null);
}

#[test]
fn domain_and_meta_edit_keep_computed_parts_locked() {
    let mut b = B::new(vec![task("a-1", Status::Todo)]);
    let set = |pairs: &[(&str, Value)]| {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect()
    };
    let domain = |pairs: &[(&str, Value)]| Command::DomainEdit {
        key: "a".into(),
        set: set(pairs),
    };
    assert!(
        b.rejected(domain(&[("gaps", json!(1))]))
            .contains("считает доска")
    );
    assert!(
        b.rejected(Command::DomainEdit {
            key: "zz".into(),
            set: set(&[("title", json!("Z"))])
        })
        .contains("домена 'zz' нет")
    );
    assert_eq!(
        b.ok(domain(&[
            ("key_gap", json!("остаток")),
            ("title", json!("A"))
        ])),
        "domain a (key_gap, title)"
    );
    let d = b.store.domains("b", &rules().dump.domains, None).unwrap();
    assert_eq!(
        (
            d[0]["title"].clone(),
            d[0]["key_gap"].clone(),
            d[0]["gaps"].clone()
        ),
        (json!("A"), json!("остаток"), json!(1))
    );

    assert!(
        b.rejected(Command::MetaEdit {
            set: set(&[("epics", json!({}))])
        })
        .contains("epics")
    );
    b.ok(Command::MetaEdit {
        set: set(&[("sources", json!(["a.md", "b.md"]))]),
    });
    assert_eq!(
        b.store.meta("b").unwrap()["sources"],
        json!(["a.md", "b.md"])
    );
    let events = b.store.events_since("b", 0, 100).unwrap();
    let e = events.last().unwrap();
    assert_eq!(
        (e.task_id.clone(), e.field.as_deref()),
        (None, Some("meta.sources"))
    );
}
