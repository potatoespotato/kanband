//! Контракт переходов — предусловия и эффекты `apply_*` из `scripts/kanban.py`.

use kanban_core::config::{BoardRules, Repo};
use kanban_core::transitions::{self as tr, Edit, NewTask};
use kanban_core::validate::validate;
use kanban_core::{AcceptanceItem, AcceptanceState, Board, KanbanError, Mutation, Status, Task};
use serde_json::{Map, Value, json};

fn task(id: &str, status: Status) -> Task {
    Task {
        id: id.into(),
        domain: id.rsplit_once('-').unwrap().0.into(),
        title: format!("title {id}"),
        status,
        blocked_by: vec![],
        branch: None,
        note: String::new(),
        acceptance: Some(vec![]),
        fields: Map::new(),
    }
}

fn met(text: &str) -> AcceptanceItem {
    AcceptanceItem {
        text: text.into(),
        check: Some("tests/x.py::t".into()),
        state: AcceptanceState::Met,
    }
}

fn board(tasks: Vec<Task>) -> Board {
    Board {
        tasks,
        epics: [("epic:users".to_owned(), "users".to_owned())].into(),
    }
}

fn rules() -> BoardRules {
    let yaml = r#"
repos:
  back: { path: /p, integration_branch: qa }
fields:
  layer: { default: "" }
  kind: { default: todo, choices: [todo, stub, divergence] }
  severity: { nullable: true, choices: [HIGH, MEDIUM, LOW] }
  locked: { editable: false }
on_diverge:
  set_fields: { kind: divergence, layer: divergence }
"#;
    serde_norway::from_str(yaml).unwrap()
}

fn after(mut b: Board, m: &Mutation) -> Board {
    b.apply(m).unwrap();
    assert!(
        validate(&b).is_empty(),
        "инварианты после {:?}: {:?}",
        m.op,
        validate(&b)
    );
    b
}

fn rejected(r: Result<Mutation, KanbanError>) -> String {
    match r {
        Err(KanbanError::Rejected(msg)) => msg,
        other => panic!("ожидался отказ, получено {other:?}"),
    }
}

#[test]
fn take_moves_free_todo_to_in_progress() {
    let b = board(vec![task("a-1", Status::Todo)]);
    let b = after(b.clone(), &tr::take(&b, "a-1").unwrap());
    assert_eq!(b.get("a-1").unwrap().status, Status::InProgress);
}

#[test]
fn take_rejects_non_todo_and_blocked() {
    let mut blocked = task("a-2", Status::Todo);
    blocked.blocked_by = vec!["epic:users".into()];
    let b = board(vec![task("a-1", Status::InProgress), blocked]);
    assert!(rejected(tr::take(&b, "a-1")).contains("взять можно только 'todo'"));
    assert!(rejected(tr::take(&b, "a-2")).contains("заблокирована (epic:users)"));
    assert_eq!(
        tr::take(&b, "zz-1"),
        Err(KanbanError::NotFound("zz-1".into()))
    );
}

#[test]
fn ready_requires_closed_acceptance_and_feature_branch() {
    let mut t = task("a-1", Status::InProgress);
    let b = board(vec![t.clone()]);
    assert!(rejected(tr::ready(&b, &rules(), "a-1", "feat/x")).contains("acceptance пуст"));

    t.acceptance = Some(vec![met("one"), AcceptanceItem::open("two")]);
    let b = board(vec![t.clone()]);
    assert!(rejected(tr::ready(&b, &rules(), "a-1", "feat/x")).contains("не закрыты: #2"));

    t.acceptance = Some(vec![met("one")]);
    let b = board(vec![t]);
    assert!(rejected(tr::ready(&b, &rules(), "a-1", "qa")).contains("не годится"));
    assert!(rejected(tr::ready(&b, &rules(), "a-1", "")).contains("не годится"));

    let b = after(
        b.clone(),
        &tr::ready(&b, &rules(), "a-1", "feat/x").unwrap(),
    );
    let t = b.get("a-1").unwrap();
    assert_eq!(
        (t.status, t.branch.as_deref()),
        (Status::ToMerge, Some("feat/x"))
    );
}

#[test]
fn ready_uses_integration_branch_of_task_repo() {
    let mut rules = rules();
    rules.repos.insert(
        "front".into(),
        Repo {
            path: "/f".into(),
            integration_branch: "feat/front-admin".into(),
        },
    );
    let mut t = task("a-1", Status::InProgress);
    t.acceptance = Some(vec![met("one")]);
    t.fields.insert("repo".into(), json!("front"));
    let b = board(vec![t]);
    assert!(rejected(tr::ready(&b, &rules, "a-1", "feat/front-admin")).contains("не годится"));
    assert!(tr::ready(&b, &rules, "a-1", "qa").is_ok());
}

#[test]
fn unready_keeps_branch() {
    let mut t = task("a-1", Status::ToMerge);
    t.branch = Some("feat/x".into());
    t.acceptance = Some(vec![met("one")]);
    let b = board(vec![t, task("a-2", Status::Todo)]);
    assert!(rejected(tr::unready(&b, "a-2")).contains("только 'to_merge'"));
    let b = after(b.clone(), &tr::unready(&b, "a-1").unwrap());
    let t = b.get("a-1").unwrap();
    assert_eq!(
        (t.status, t.branch.as_deref()),
        (Status::InProgress, Some("feat/x"))
    );
}

#[test]
fn reset_clears_branch_and_reopens_acceptance() {
    let mut t = task("a-1", Status::ToMerge);
    t.branch = Some("feat/x".into());
    t.acceptance = Some(vec![met("one")]);
    let b = board(vec![t, task("a-2", Status::Done)]);
    assert!(rejected(tr::reset(&b, "a-2")).contains("из in_progress/to_merge"));
    let b = after(b.clone(), &tr::reset(&b, "a-1").unwrap());
    let t = b.get("a-1").unwrap();
    assert_eq!((t.status, t.branch.as_deref()), (Status::Todo, None));
    assert_eq!(t.acceptance, Some(vec![AcceptanceItem::open("one")]));
}

#[test]
fn reset_keeps_missing_acceptance_missing() {
    let mut t = task("a-1", Status::InProgress);
    t.acceptance = None;
    let b = board(vec![t]);
    let b = after(b.clone(), &tr::reset(&b, "a-1").unwrap());
    assert_eq!(b.get("a-1").unwrap().acceptance, None);
}

#[test]
fn done_unblocks_dependents_only_from_this_label() {
    let mut dep = task("b-1", Status::Todo);
    dep.blocked_by = vec!["a-1".into(), "epic:users".into()];
    let b = board(vec![
        task("a-1", Status::InProgress),
        dep,
        task("a-2", Status::Divergence),
    ]);
    assert!(rejected(tr::done(&b, "a-2")).contains("уже закрыта"));
    let m = tr::done(&b, "a-1").unwrap();
    assert_eq!(m.summary, "close a-1");
    let b = after(b, &m);
    assert_eq!(b.get("b-1").unwrap().blocked_by, ["epic:users"]);
}

#[test]
fn diverge_requires_note_and_no_dependents() {
    let mut dep = task("b-1", Status::Todo);
    dep.blocked_by = vec!["a-1".into()];
    let b = board(vec![
        task("a-1", Status::Todo),
        dep.clone(),
        task("a-2", Status::Done),
    ]);
    assert!(
        rejected(tr::diverge(&b, &rules(), "a-2", "n")).contains("только 'todo'/'in_progress'")
    );
    assert!(rejected(tr::diverge(&b, &rules(), "a-1", "  ")).contains("--note обязателен"));
    assert!(rejected(tr::diverge(&b, &rules(), "a-1", "why")).contains("блокирует b-1"));

    let b = board(vec![task("a-1", Status::InProgress)]);
    let b = after(b.clone(), &tr::diverge(&b, &rules(), "a-1", "why").unwrap());
    let t = b.get("a-1").unwrap();
    assert_eq!(
        (t.status, t.note.as_str(), t.branch.as_deref()),
        (Status::Divergence, "why", None)
    );
    assert_eq!(t.fields["kind"], json!("divergence"));
    assert_eq!(t.fields["layer"], json!("divergence"));
}

#[test]
fn block_and_unblock() {
    let b = board(vec![task("a-1", Status::Todo), task("a-2", Status::Todo)]);
    assert_eq!(
        tr::block(&b, "a-1", "a-9"),
        Err(KanbanError::NotFound("a-9".into()))
    );
    let b = after(b.clone(), &tr::block(&b, "a-1", "a-2").unwrap());
    assert!(rejected(tr::block(&b, "a-1", "a-2")).contains("уже заблокирована"));
    let b = after(b.clone(), &tr::block(&b, "a-2", "epic:users").unwrap());
    let b = after(b.clone(), &tr::unblock(&b, "epic:users").unwrap());
    assert!(b.get("a-2").unwrap().blocked_by.is_empty());
    assert!(rejected(tr::unblock(&b, "epic:users")).contains("не встречается"));
}

#[test]
fn acceptance_add_met_clear() {
    let b = board(vec![
        task("a-1", Status::InProgress),
        task("a-2", Status::Done),
    ]);
    assert!(
        rejected(tr::acceptance_add(&b, "a-2", &["x".into()]))
            .contains("только в todo/in_progress")
    );
    assert!(rejected(tr::acceptance_add(&b, "a-1", &[" ".into()])).contains("пустой критерий"));

    let m = tr::acceptance_add(&b, "a-1", &["one".into(), "two".into()]).unwrap();
    assert_eq!(m.summary, "acceptance a-1 (+2)");
    let b = after(b, &m);
    assert!(rejected(tr::acceptance_add(&b, "a-1", &["one".into()])).contains("уже заведён: one"));

    assert!(rejected(tr::acceptance_met(&b, "a-1", 3, "c")).contains("#3 нет (всего 2)"));
    assert!(rejected(tr::acceptance_met(&b, "a-1", 1, " ")).contains("--check обязателен"));
    let b = after(
        b.clone(),
        &tr::acceptance_met(&b, "a-1", 2, " t.py::x ").unwrap(),
    );
    let items = b.get("a-1").unwrap().acceptance.clone().unwrap();
    assert_eq!(items[1].check.as_deref(), Some("t.py::x"));

    let b = after(b.clone(), &tr::acceptance_clear(&b, "a-1").unwrap());
    assert!(rejected(tr::acceptance_clear(&b, "a-1")).contains("уже пуст"));
}

#[test]
fn add_numbers_per_domain_and_fills_defaults() {
    let b = board(vec![
        task("a-1", Status::Done),
        task("a-7", Status::Todo),
        task("b-3", Status::Todo),
    ]);
    let new = NewTask {
        domain: "a".into(),
        title: "T".into(),
        ..NewTask::default()
    };
    let m = tr::add(&b, &rules(), new).unwrap();
    assert_eq!(m.summary, "add a-8");
    let b = after(b, &m);
    let t = b.get("a-8").unwrap();
    assert_eq!(t.fields["kind"], json!("todo"));
    assert_eq!(t.fields["severity"], Value::Null);
    assert_eq!(t.acceptance, Some(vec![]));
}

#[test]
fn add_validates_fields() {
    let b = board(vec![]);
    let with = |k: &str, v: Value| NewTask {
        domain: "a".into(),
        title: "T".into(),
        fields: [(k.to_owned(), v)].into_iter().collect(),
        ..NewTask::default()
    };
    assert!(rejected(tr::add(&b, &rules(), with("nope", json!(1)))).contains("не объявлено"));
    assert!(rejected(tr::add(&b, &rules(), with("kind", json!("bad")))).contains("не из"));
    let blocked = NewTask {
        domain: "a".into(),
        title: "T".into(),
        blocked_by: vec!["x-1".into()],
        ..NewTask::default()
    };
    assert_eq!(
        tr::add(&b, &rules(), blocked),
        Err(KanbanError::NotFound("x-1".into()))
    );
}

#[test]
fn edit_respects_schema() {
    let b = board(vec![task("a-1", Status::Todo)]);
    assert!(rejected(tr::edit(&b, &rules(), "a-1", Edit::default())).contains("нечего править"));
    let locked = Edit {
        fields: [("locked".to_owned(), json!("x"))].into_iter().collect(),
        ..Edit::default()
    };
    assert!(rejected(tr::edit(&b, &rules(), "a-1", locked)).contains("не редактируется"));

    let e = Edit {
        title: Some("New".into()),
        fields: [("severity".to_owned(), json!("HIGH"))]
            .into_iter()
            .collect(),
        ..Edit::default()
    };
    let m = tr::edit(&b, &rules(), "a-1", e).unwrap();
    assert_eq!(m.summary, "edit a-1 (severity, title)");
    let b = after(b, &m);
    let clear = Edit {
        fields: [("severity".to_owned(), json!(""))].into_iter().collect(),
        ..Edit::default()
    };
    let b = after(b.clone(), &tr::edit(&b, &rules(), "a-1", clear).unwrap());
    assert_eq!(b.get("a-1").unwrap().fields["severity"], Value::Null);
}

#[test]
fn validate_reports_broken_invariants() {
    let mut a = task("a-1", Status::ToMerge);
    a.acceptance = None;
    let mut b1 = task("b-1", Status::Todo);
    b1.blocked_by = vec!["epic:nope".into(), "a-2".into(), "z-1".into()];
    b1.acceptance = Some(vec![met("x")]);
    let errors = validate(&board(vec![
        a,
        b1,
        task("a-2", Status::Done),
        task("a-2", Status::Done),
    ]));
    for needle in [
        "дубль id: a-2",
        "a-1: status=to_merge без acceptance",
        "a-1: status=to_merge без branch",
        "b-1: неизвестный эпик epic:nope",
        "b-1: blocked_by содержит закрытую a-2",
        "b-1: blocked_by ссылается на несуществующий z-1",
        "b-1: status=todo, но acceptance содержит закрытые пункты",
    ] {
        assert!(
            errors.iter().any(|e| e.contains(needle)),
            "нет «{needle}» в {errors:#?}"
        );
    }
}
