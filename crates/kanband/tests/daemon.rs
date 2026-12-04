//! Демон на настоящем Unix socket: контракт D26/D27 и acceptance спецификации.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use kanban_core::api::{
    BoardDump, BoardRef, BoardRequest, ErrorKind, Events, EventsRequest, Exported, ImportRequest,
    MutateRequest, Mutated, TasksRequest, Validated,
};
use kanban_core::client::{Client, ClientError};
use kanban_core::command::Command;
use kanban_core::fields::Edit;
use kanband::{AppState, router};

const BOARD: &str = r#"{
  "meta": { "title": "test", "epics": {} },
  "domains": [],
  "tasks": [
    { "id": "s-1", "domain": "s", "title": "shared", "status": "todo", "blocked_by": [], "note": "", "acceptance": [] },
    { "id": "c-1", "domain": "c", "title": "own 1", "status": "todo", "blocked_by": [], "note": "", "acceptance": [] },
    { "id": "c-2", "domain": "c", "title": "own 2", "status": "todo", "blocked_by": [], "note": "", "acceptance": [] },
    { "id": "c-3", "domain": "c", "title": "own 3", "status": "todo", "blocked_by": [], "note": "", "acceptance": [] },
    { "id": "c-4", "domain": "c", "title": "own 4", "status": "todo", "blocked_by": [], "note": "", "acceptance": [] },
    { "id": "c-5", "domain": "c", "title": "own 5", "status": "todo", "blocked_by": [], "note": "", "acceptance": [] },
    { "id": "c-6", "domain": "c", "title": "own 6", "status": "todo", "blocked_by": [], "note": "", "acceptance": [] }
  ]
}"#;

struct Harness {
    _dir: tempfile::TempDir,
    socket: PathBuf,
    board: BoardRef,
    app: Arc<AppState>,
}

impl Harness {
    fn start(extra_config: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("proj");
        std::fs::create_dir(&folder).unwrap();
        let config = folder.join(".kanban");
        let text = format!(
            "board_id: t\nfolder: {}\nstorage: {}\nexport: docs/kanban/tasks.json\n{extra_config}",
            folder.display(),
            dir.path().join("k.db").display()
        );
        std::fs::write(&config, text).unwrap();
        let socket = dir.path().join("k.sock");
        let listener_path = socket.clone();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let app = Arc::new(AppState::new(None));
        let served = app.clone();
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async move {
                let listener = tokio::net::UnixListener::bind(&listener_path).unwrap();
                ready_tx.send(()).unwrap();
                axum::serve(listener, router(served)).await.unwrap();
            });
        });
        ready_rx.recv().unwrap();
        let h = Self {
            _dir: dir,
            socket,
            board: BoardRef {
                config,
                board_id: "t".into(),
            },
            app,
        };
        let imported: Mutated = h
            .client()
            .call(
                "/import",
                &ImportRequest {
                    board: h.board.clone(),
                    actor: "test".into(),
                    text: BOARD.into(),
                },
            )
            .unwrap();
        assert_eq!(imported.last_seq, 1);
        h
    }

    fn client(&self) -> Client {
        Client::new(&self.socket)
    }

    fn mutate(&self, actor: &str, command: Command) -> Result<Mutated, ClientError> {
        self.client().call(
            "/mutate",
            &MutateRequest {
                board: self.board.clone(),
                actor: actor.into(),
                command,
            },
        )
    }

    fn board(&self) -> BoardDump {
        self.client()
            .call(
                "/board",
                &BoardRequest {
                    board: self.board.clone(),
                },
            )
            .unwrap()
    }

    fn events(&self, since: i64, timeout_ms: u64) -> Events {
        self.client()
            .call(
                "/events",
                &EventsRequest {
                    board: self.board.clone(),
                    since,
                    timeout_ms,
                },
            )
            .unwrap()
    }
}

fn note(id: &str, text: &str) -> Command {
    Command::Edit {
        id: id.into(),
        edit: Edit {
            note: Some(text.into()),
            ..Edit::default()
        },
    }
}

fn kind(r: Result<Mutated, ClientError>) -> ErrorKind {
    match r {
        Err(ClientError::Api(e)) => e.kind,
        other => panic!("ожидалась ошибка API, получено {other:?}"),
    }
}

fn write_script(dir: &Path, name: &str, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let path = dir.join(name);
    std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    path
}

#[test]
fn mutate_reports_result_and_error_kinds() {
    let h = Harness::start("");
    let done = h.mutate("a", Command::Take { id: "c-1".into() }).unwrap();
    assert_eq!(done.summary, "take c-1");
    let board = h.board();
    let task = &board.dump["tasks"][1];
    assert_eq!(
        (task["id"].as_str(), task["status"].as_str()),
        (Some("c-1"), Some("in_progress"))
    );
    let times = &board.times["c-1"];
    assert!(times.updated_at >= times.created_at && !times.created_at.is_empty());
    assert!(task.get("updated_at").is_none(), "время не попадает в дамп");
    assert_eq!(
        kind(h.mutate("a", Command::Take { id: "c-1".into() })),
        ErrorKind::Rejected
    );
    assert_eq!(
        kind(h.mutate("a", Command::Take { id: "zz-1".into() })),
        ErrorKind::NotFound
    );
    let wrong = Client::new(&h.socket).call::<_, BoardDump>(
        "/board",
        &BoardRequest {
            board: BoardRef {
                config: h.board.config.clone(),
                board_id: "nope".into(),
            },
        },
    );
    assert!(matches!(wrong, Err(ClientError::Api(e)) if e.kind == ErrorKind::Config));
}

/// Строки `/tasks` несут время карточки (сортировка в mod); дамп `/board` — нет.
#[test]
fn tasks_rows_carry_created_and_updated_at() {
    let h = Harness::start("");
    h.mutate("a", note("c-2", "later")).unwrap();
    let rows: Vec<serde_json::Value> = h
        .client()
        .call(
            "/tasks",
            &TasksRequest {
                board: h.board.clone(),
                status: None,
                domain: None,
                fields: Vec::new(),
            },
        )
        .unwrap();
    let board = h.board();
    for row in &rows {
        let id = row["id"].as_str().unwrap();
        let times = &board.times[id];
        assert_eq!(
            row["created_at"].as_str(),
            Some(times.created_at.as_str()),
            "{id}"
        );
        assert_eq!(
            row["updated_at"].as_str(),
            Some(times.updated_at.as_str()),
            "{id}"
        );
    }
    assert_eq!(rows.len(), 7);
    assert!(
        board.dump["tasks"][2].get("created_at").is_none(),
        "время не попадает в дамп"
    );
}

/// Acceptance: 6 клиентов × 100 мутаций — все в `events`, `seq` без дыр, инварианты держатся.
#[test]
fn six_clients_hundred_mutations_each() {
    let h = Arc::new(Harness::start(""));
    let threads: Vec<_> = (1..=6)
        .map(|i| {
            let h = h.clone();
            std::thread::spawn(move || {
                for k in 0..100 {
                    // Агенты работают параллельно над разными карточками.
                    let id = format!("c-{i}");
                    h.mutate(&format!("agent-{i}"), note(&id, &format!("{i}:{k}")))
                        .unwrap();
                }
            })
        })
        .collect();
    for t in threads {
        t.join().unwrap();
    }
    let mut all = Vec::new();
    let mut since = 0;
    loop {
        let page = h.events(since, 0);
        if page.events.is_empty() {
            break;
        }
        since = page.last_seq;
        all.extend(page.events);
    }
    let seqs: Vec<i64> = all.iter().map(|e| e["seq"].as_i64().unwrap()).collect();
    assert_eq!(
        seqs,
        (1..=601).collect::<Vec<_>>(),
        "import + 600 мутаций, подряд"
    );
    let dump = h.board().dump;
    for i in 1..=6 {
        assert_eq!(
            dump["tasks"][i]["note"],
            format!("{i}:99"),
            "c-{i}: последняя правка"
        );
    }
    let errors: Validated = h
        .client()
        .call(
            "/validate",
            &BoardRequest {
                board: h.board.clone(),
            },
        )
        .unwrap();
    assert!(errors.errors.is_empty(), "{:?}", errors.errors);
}

/// Acceptance: событие приходит в long-poll ≤ 100 ms после commit.
#[test]
fn long_poll_wakes_on_commit() {
    let h = Arc::new(Harness::start(""));
    let since = h.board().seq;
    let waiter = {
        let h = h.clone();
        std::thread::spawn(move || {
            let page = h.events(since, 5_000);
            (page, Instant::now())
        })
    };
    std::thread::sleep(Duration::from_millis(300));
    h.mutate("a", Command::Take { id: "c-2".into() }).unwrap();
    let committed = Instant::now();
    let (page, woke) = waiter.join().unwrap();
    assert_eq!(page.events.len(), 1);
    assert_eq!(page.events[0]["task_id"], "c-2");
    let lag = woke.saturating_duration_since(committed);
    assert!(
        lag <= Duration::from_millis(100),
        "long-poll проснулся через {lag:?}"
    );
}

/// Остановка демона не ждёт `MAX_WAIT` ожидающих long-poll.
#[test]
fn long_poll_returns_on_close() {
    let h = Arc::new(Harness::start(""));
    let since = h.board().seq;
    let waiter = {
        let h = h.clone();
        std::thread::spawn(move || h.events(since, 20_000))
    };
    std::thread::sleep(Duration::from_millis(300));
    let closed = Instant::now();
    h.app.close();
    let page = waiter.join().unwrap();
    assert!(page.events.is_empty());
    assert_eq!(page.last_seq, since);
    let lag = closed.elapsed();
    assert!(
        lag <= Duration::from_millis(500),
        "long-poll ответил через {lag:?}"
    );
}

/// Дочерний демон теста: убивается и при панике, иначе сирота держит сокет и пайпы раннера.
struct Daemon(std::process::Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Старый демон в graceful shutdown, путь уже занял новый: выход старого не удаляет чужой сокет.
#[test]
fn exiting_daemon_keeps_successor_socket() {
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("k.sock");
    let spawn = || {
        Daemon(
            std::process::Command::new(env!("CARGO_BIN_EXE_kanband"))
                .arg("--socket")
                .arg(&socket)
                .env("HOME", dir.path())
                .stdout(std::process::Stdio::null())
                .stderr(std::process::Stdio::null())
                .spawn()
                .unwrap(),
        )
    };
    let wait_up = || {
        let started = Instant::now();
        while !Client::new(&socket).is_up() {
            assert!(
                started.elapsed() < Duration::from_secs(5),
                "демон не поднялся"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
    };
    let mut old = spawn();
    wait_up();
    std::fs::remove_file(&socket).unwrap();
    let _successor = spawn();
    wait_up();
    let status = std::process::Command::new("kill")
        .args(["-TERM", &old.0.id().to_string()])
        .status()
        .unwrap();
    assert!(status.success());
    assert!(old.0.wait().unwrap().success());
    assert!(socket.exists(), "старый демон удалил сокет преемника");
    assert!(Client::new(&socket).is_up());
}

#[test]
fn long_poll_times_out_empty() {
    let h = Harness::start("");
    let started = Instant::now();
    let page = h.events(h.board().seq, 300);
    assert!(page.events.is_empty());
    assert!(started.elapsed() >= Duration::from_millis(300));
}

#[test]
fn validators_reject_and_time_out() {
    let dir = tempfile::tempdir().unwrap();
    let reject = write_script(
        dir.path(),
        "reject.sh",
        r#"grep -q '"note":"bad"' && { echo "note bad запрещён" >&2; exit 1; }; exit 0"#,
    );
    let slow = write_script(
        dir.path(),
        "slow.sh",
        r#"grep -q '"note":"slow"' && sleep 5; exit 0"#,
    );
    let h = Harness::start(&format!(
        "validators:\n  - {{ command: [{}] }}\n  - {{ command: [{}], timeout_ms: 300 }}\n",
        reject.display(),
        slow.display()
    ));
    h.mutate("a", note("c-1", "ok")).unwrap();
    let bad = h.mutate("a", note("c-1", "bad"));
    assert!(
        matches!(&bad, Err(ClientError::Api(e)) if e.kind == ErrorKind::Validator && e.message.contains("c-1: note bad запрещён")),
        "{bad:?}"
    );
    let started = Instant::now();
    let timeout = h.mutate("a", note("c-1", "slow"));
    assert!(
        matches!(&timeout, Err(ClientError::Api(e)) if e.message.contains("не уложился в 300 ms")),
        "{timeout:?}"
    );
    assert!(
        started.elapsed() < Duration::from_secs(2),
        "таймаут не сработал: {:?}",
        started.elapsed()
    );
    assert_eq!(
        h.board().dump["tasks"][1]["note"],
        "ok",
        "отказ не пишет в БД"
    );
}

/// D26: валидаторы разных мутаций идут параллельно.
#[test]
fn validators_of_concurrent_mutations_run_in_parallel() {
    let dir = tempfile::tempdir().unwrap();
    let sleepy = write_script(dir.path(), "sleepy.sh", "sleep 0.4; exit 0");
    let h = Arc::new(Harness::start(&format!(
        "validators:\n  - {{ command: [{}] }}\n",
        sleepy.display()
    )));
    let started = Instant::now();
    let threads: Vec<_> = (1..=5)
        .map(|i| {
            let h = h.clone();
            std::thread::spawn(move || h.mutate("a", note(&format!("c-{i}"), "x")).unwrap())
        })
        .collect();
    for t in threads {
        t.join().unwrap();
    }
    let elapsed = started.elapsed();
    assert!(
        elapsed < Duration::from_millis(1200),
        "5 × 400 ms последовательно было бы 2 с, вышло {elapsed:?}"
    );
}

#[test]
fn validate_runs_board_mode_validators() {
    let dir = tempfile::tempdir().unwrap();
    let board = write_script(
        dir.path(),
        "board.sh",
        r#"grep -q '"mode":"board"' && { echo "ref x.py не найден" >&2; exit 1; }; exit 0"#,
    );
    let h = Harness::start(&format!(
        "validators:\n  - {{ command: [{}] }}\n",
        board.display()
    ));
    let result: Validated = h
        .client()
        .call(
            "/validate",
            &BoardRequest {
                board: h.board.clone(),
            },
        )
        .unwrap();
    assert_eq!(result.errors, ["*: ref x.py не найден"]);
}

#[test]
fn export_returns_dump_and_target_path() {
    let h = Harness::start("");
    let out: Exported = h
        .client()
        .call(
            "/export",
            &BoardRequest {
                board: h.board.clone(),
            },
        )
        .unwrap();
    let path = out.path.unwrap();
    assert!(
        path.ends_with("proj/docs/kanban/tasks.json"),
        "{}",
        path.display()
    );
    let dump: serde_json::Value = serde_json::from_str(&out.text).unwrap();
    let keys: Vec<&str> = dump["domains"]
        .as_array()
        .unwrap()
        .iter()
        .map(|d| d["key"].as_str().unwrap())
        .collect();
    assert_eq!(keys, ["c", "s"], "новые домены получили записи");
    assert!(out.text.ends_with("}\n"));
}

#[test]
fn new_field_default_is_backfilled_after_config_change() {
    let h = Harness::start("");
    let seq = h.events(0, 0).last_seq;
    // Поле объявлено после того, как карточки уже есть.
    std::thread::sleep(Duration::from_millis(20));
    let text = std::fs::read_to_string(&h.board.config).unwrap();
    std::fs::write(
        &h.board.config,
        format!("{text}fields:\n  repo: {{ default: back, choices: [back, docs] }}\n"),
    )
    .unwrap();

    let dump = h.board().dump;
    let repos: Vec<&serde_json::Value> = dump["tasks"]
        .as_array()
        .unwrap()
        .iter()
        .map(|t| &t["repo"])
        .collect();
    assert!(repos.iter().all(|r| *r == "back"), "{repos:?}");

    let events = h.events(seq, 0).events;
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(events[0]["op"], "backfill");
    assert_eq!(events[0]["actor"], "kanband");
    assert_eq!(
        events[0]["new"],
        serde_json::json!({ "value": "back", "tasks": 7 })
    );

    // Тот же конфиг — повторного дозаполнения нет.
    h.board();
    assert!(
        h.events(events[0]["seq"].as_i64().unwrap(), 0)
            .events
            .is_empty()
    );
}
