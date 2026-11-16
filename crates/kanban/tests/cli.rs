//! CLI end-to-end: бинарник `kanban` против демона на временном сокете.

use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::sync::Arc;

const FIXTURE: &str = r#"{
  "meta": { "title": "fixture", "epics": {} },
  "domains": [],
  "tasks": [
    { "id": "c-1", "domain": "c", "title": "first", "status": "todo", "blocked_by": [], "note": "", "acceptance": [] },
    { "id": "c-2", "domain": "c", "title": "second", "status": "todo", "blocked_by": ["c-1"], "note": "", "acceptance": [] }
  ]
}"#;

struct World {
    dir: tempfile::TempDir,
    socket: PathBuf,
}

impl World {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let socket = dir.path().join("k.sock");
        let path = socket.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let rt = tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .unwrap();
            rt.block_on(async move {
                let listener = tokio::net::UnixListener::bind(&path).unwrap();
                tx.send(()).unwrap();
                let app = kanband::router(Arc::new(kanband::AppState::new(None)));
                axum::serve(listener, app).await.unwrap();
            });
        });
        rx.recv().unwrap();
        Self { dir, socket }
    }

    fn home(&self) -> PathBuf {
        self.dir.path().join("home")
    }

    fn kanban(&self, cwd: &Path, args: &[&str]) -> Output {
        self.command(cwd, args).output().unwrap()
    }

    /// `HC_TERMINAL_ID` снят: тест, запущенный из herdr, не метит настоящий терминал (D33).
    fn command(&self, cwd: &Path, args: &[&str]) -> Command {
        let mut cmd = Command::new(env!("CARGO_BIN_EXE_kanban"));
        cmd.args(args)
            .current_dir(cwd)
            .env("KANBAN_SOCKET", &self.socket)
            .env("HOME", self.home())
            .env("XDG_CONFIG_HOME", self.home().join(".config"))
            .env("CLAUDE_CODE_SESSION_ID", "sess-1")
            .env_remove("HC_TERMINAL_ID");
        cmd
    }

    fn ok(&self, cwd: &Path, args: &[&str]) -> String {
        let out = self.kanban(cwd, args);
        assert!(
            out.status.success(),
            "kanban {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8(out.stdout).unwrap()
    }
}

fn git(cwd: &Path, args: &[&str]) {
    let out = Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(args)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
}

#[test]
fn agent_flow_from_init_to_export() {
    let w = World::new();
    let proj = w.dir.path().join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    git(&proj, &["init", "-q", "-b", "qa"]);
    git(&proj, &["commit", "-q", "--allow-empty", "-m", "init"]);
    // HOME подменён: identity для `export --commit` — в конфиге самого репозитория.
    git(&proj, &["config", "user.name", "t"]);
    git(&proj, &["config", "user.email", "t@t"]);

    let storage = w.dir.path().join("k.db");
    let created = w.ok(
        &proj,
        &[
            "init",
            "--storage",
            storage.to_str().unwrap(),
            "--export",
            "docs/kanban/tasks.json",
        ],
    );
    let config = PathBuf::from(created.trim());
    assert_eq!(
        config,
        std::fs::canonicalize(&proj).unwrap().join(".kanban")
    );
    let repos = format!(
        "repos:\n  back: {{ path: {}, integration_branch: qa, gates: [\"cargo test\"] }}\n",
        proj.display()
    );
    std::fs::write(&config, std::fs::read_to_string(&config).unwrap() + &repos).unwrap();
    assert!(
        !w.kanban(&proj, &["init"]).status.success(),
        "второй init не затирает .kanban"
    );
    // init заводит доску сразу: пустой list без import.
    assert!(w.ok(&proj, &["list"]).is_empty());
    assert!(
        w.ok(&proj, &["events"]).contains(" create "),
        "событие create в журнале"
    );

    let fixture = w.dir.path().join("fixture.json");
    std::fs::write(&fixture, FIXTURE).unwrap();
    assert!(
        w.ok(&proj, &["import", fixture.to_str().unwrap()])
            .starts_with("import ")
    );

    let list = w.ok(&proj, &["list"]);
    assert!(
        list.contains("c-2") && list.contains("blocked_by=[\"c-1\"]"),
        "{list}"
    );
    assert_eq!(w.ok(&proj, &["take", "c-1"]).trim(), "take c-1");
    let again = w.kanban(&proj, &["take", "c-1"]);
    assert_eq!(again.status.code(), Some(1));
    assert!(String::from_utf8_lossy(&again.stderr).starts_with("error: c-1: status='in_progress'"));

    w.ok(&proj, &["acceptance-add", "c-1", "--text", "works"]);
    w.ok(
        &proj,
        &[
            "acceptance-met",
            "c-1",
            "--index",
            "1",
            "--check",
            "tests/t.py::ok",
        ],
    );

    // ready из worktree: корень проекта — main-checkout (D22), ветка — ветка worktree.
    let wt = proj.join(".claude/worktrees/c1");
    git(
        &proj,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "feat/c1",
            wt.to_str().unwrap(),
        ],
    );
    let on_qa = w.kanban(&proj, &["ready", "c-1"]);
    assert!(String::from_utf8_lossy(&on_qa.stderr).contains("ветка 'qa' не годится"));
    assert_eq!(w.ok(&wt, &["ready", "c-1"]).trim(), "ready c-1 (feat/c1)");
    let shown: serde_json::Value = serde_json::from_str(&w.ok(&wt, &["show", "c-1"])).unwrap();
    assert_eq!(
        (shown["status"].as_str(), shown["branch"].as_str()),
        (Some("to_merge"), Some("feat/c1"))
    );

    w.ok(&proj, &["done", "c-1"]);
    assert!(w.ok(&proj, &["list", "--status", "todo"]).contains("c-2"));
    let events = w.ok(&proj, &["events", "--task", "c-1"]);
    assert!(
        events.contains("sess-1@feat/c1"),
        "actor из сессии и ветки worktree: {events}"
    );
    assert!(w.kanban(&proj, &["validate"]).status.success());

    assert_eq!(
        w.ok(
            &proj,
            &[
                "domain",
                "edit",
                "c",
                "--set",
                "key_gap=остаток",
                "--set",
                "hub=null"
            ]
        )
        .trim(),
        "domain c (hub, key_gap)"
    );
    let boards: serde_json::Value =
        serde_json::from_str(&w.ok(&wt, &["boards", "--json"])).unwrap();
    assert_eq!(
        boards[0]["socket"].as_str(),
        w.socket.to_str(),
        "mod узнаёт сокет из CLI"
    );
    let back = &boards[0]["repos"]["back"];
    assert_eq!(back["integration_branch"], "qa");
    assert_eq!(
        back["gates"],
        serde_json::json!(["cargo test"]),
        "skills читают гейты из CLI"
    );
    assert_eq!(back["procedure"], serde_json::json!([]));
    let path = w.ok(&proj, &["export", "--commit"]);
    let dumped: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(path.trim()).unwrap()).unwrap();
    assert_eq!(dumped["tasks"][0]["status"], "done");
    assert_eq!(
        (
            dumped["domains"][0]["key_gap"].as_str(),
            dumped["domains"][0]["hub"].is_null()
        ),
        (Some("остаток"), true)
    );
    let second = w.kanban(&proj, &["export", "--commit"]);
    assert!(String::from_utf8_lossy(&second.stderr).contains("коммит пропущен"));
    let log = Command::new("git")
        .arg("-C")
        .arg(&proj)
        .args(["log", "--oneline"])
        .output()
        .unwrap();
    assert!(String::from_utf8_lossy(&log.stdout).contains("docs(kanban): export"));
}

#[test]
fn several_boards_need_explicit_choice() {
    let w = World::new();
    let meta = w.dir.path().join("meta");
    let child = meta.join("front");
    std::fs::create_dir_all(&child).unwrap();
    for (dir, id) in [(&meta, "meta"), (&child, "front")] {
        let text = format!(
            "board_id: {id}\nfolder: {}\nstorage: {}\n",
            dir.display(),
            w.dir.path().join("k.db").display()
        );
        std::fs::write(dir.join(".kanban"), text).unwrap();
    }
    let boards = w.ok(&meta, &["boards"]);
    assert_eq!(
        boards
            .lines()
            .map(|l| l.split('\t').next().unwrap())
            .collect::<Vec<_>>(),
        ["meta", "front"]
    );
    let ambiguous = w.kanban(&meta, &["list"]);
    assert!(String::from_utf8_lossy(&ambiguous.stderr).contains("укажи --board: meta, front"));
    let fixture = w.dir.path().join("fixture.json");
    std::fs::write(&fixture, FIXTURE).unwrap();
    w.ok(
        &meta,
        &["--board", "front", "import", fixture.to_str().unwrap()],
    );
    assert!(w.ok(&meta, &["--board", "front", "list"]).contains("c-1"));
}

/// D31: мета-доска из `discovery.include` видна из checkout-ов своих `repos`, `ready` проходит.
#[test]
fn include_board_takes_ready_from_repo_outside_folder() {
    let w = World::new();
    let meta = w.dir.path().join("meta");
    let (front, back) = (w.dir.path().join("front"), w.dir.path().join("back"));
    for repo in [&front, &back] {
        std::fs::create_dir_all(repo).unwrap();
        git(repo, &["init", "-q", "-b", "main"]);
        git(repo, &["commit", "-q", "--allow-empty", "-m", "init"]);
    }
    std::fs::create_dir_all(&meta).unwrap();
    let text = format!(
        "board_id: meta\nfolder: {}\nstorage: {}\nrepos:\n  front: {{ path: {}, integration_branch: main }}\n  back: {{ path: {}, integration_branch: main }}\nfields:\n  repo: {{ required: true, editable: false, choices: [front, back] }}\n",
        meta.display(),
        w.dir.path().join("k.db").display(),
        front.display(),
        back.display()
    );
    std::fs::write(meta.join(".kanban"), text).unwrap();
    let config_dir = w.home().join(".config/kanban");
    std::fs::create_dir_all(&config_dir).unwrap();
    std::fs::write(
        config_dir.join("config.yaml"),
        format!(
            "discovery:\n  include: [{}]\n",
            meta.join(".kanban").display()
        ),
    )
    .unwrap();
    let fixture = w.dir.path().join("fixture.json");
    std::fs::write(
        &fixture,
        FIXTURE.replace(
            "\"domain\": \"c\",",
            "\"domain\": \"c\", \"repo\": \"front\",",
        ),
    )
    .unwrap();
    w.ok(&meta, &["import", fixture.to_str().unwrap()]);

    let wt = front.join(".claude/worktrees/c1");
    git(
        &front,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "feat/c1",
            wt.to_str().unwrap(),
        ],
    );
    w.ok(&wt, &["take", "c-1"]);
    w.ok(&wt, &["acceptance-add", "c-1", "--text", "works"]);
    w.ok(
        &wt,
        &["acceptance-met", "c-1", "--index", "1", "--check", "cmd"],
    );
    git(&back, &["checkout", "-q", "-b", "feat/c1"]);
    let foreign = w.kanban(&back, &["ready", "c-1"]);
    assert!(
        String::from_utf8_lossy(&foreign.stderr).contains("чужой checkout"),
        "{}",
        String::from_utf8_lossy(&foreign.stderr)
    );
    assert_eq!(w.ok(&wt, &["ready", "c-1"]).trim(), "ready c-1 (feat/c1)");
}

/// D25: CLI сам поднимает демон, если сокет молчит. Нужен собранный `kanband` рядом с `kanban`.
#[test]
fn cli_starts_daemon_on_demand() {
    let sibling = PathBuf::from(env!("CARGO_BIN_EXE_kanban")).with_file_name("kanband");
    if !sibling.is_file() {
        eprintln!(
            "{} не собран — пропуск (cargo build -p kanband)",
            sibling.display()
        );
        return;
    }
    let dir = tempfile::tempdir().unwrap();
    let socket = dir.path().join("auto.sock");
    let run = |args: &[&str]| {
        Command::new(env!("CARGO_BIN_EXE_kanban"))
            .args(args)
            .env("KANBAN_SOCKET", &socket)
            .env("XDG_STATE_HOME", dir.path())
            .output()
            .unwrap()
    };
    assert_eq!(run(&["daemon", "status"]).status.code(), Some(1));
    assert_eq!(
        String::from_utf8_lossy(&run(&["daemon", "ensure"]).stdout).trim(),
        "запущен"
    );
    assert_eq!(
        String::from_utf8_lossy(&run(&["daemon", "ensure"]).stdout).trim(),
        "уже работает"
    );
    assert!(run(&["daemon", "status"]).status.success());
    let _ = Command::new("pkill")
        .arg("-f")
        .arg(socket.to_str().unwrap())
        .status();
}

#[test]
fn init_rolls_back_kanban_file_when_board_cannot_be_created() {
    let w = World::new();
    let proj = w.dir.path().join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let out = w.kanban(&proj, &["init", "--storage", "/proc/kanban-nope/k.db"]);
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("доска не заведена"));
    assert!(
        !proj.join(".kanban").exists(),
        ".kanban без доски не остаётся"
    );
}

/// D33: `take` в терминале herdr ставит метки через `hc label`; вне herdr `hc` не зовёт;
/// сбой `hc` не валит `take`.
#[test]
fn take_labels_herdr_terminal() {
    use std::os::unix::fs::PermissionsExt;

    let w = World::new();
    let proj = w.dir.path().join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let text = format!(
        "board_id: b-1\nfolder: {}\nstorage: {}\n",
        proj.display(),
        w.dir.path().join("k.db").display()
    );
    std::fs::write(proj.join(".kanban"), text).unwrap();
    let fixture = w.dir.path().join("fixture.json");
    std::fs::write(&fixture, FIXTURE).unwrap();
    w.ok(&proj, &["import", fixture.to_str().unwrap()]);
    w.ok(&proj, &["add", "--domain", "c", "--title", "third"]);

    // Поддельный hc: пишет аргументы в calls, exit — из файла code.
    let bin = w.dir.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    let calls = w.dir.path().join("calls");
    let code = w.dir.path().join("code");
    std::fs::write(&code, "0").unwrap();
    let hc = bin.join("hc");
    std::fs::write(
        &hc,
        format!(
            "#!/bin/sh\necho \"$@\" >> {}\nc=$(cat {}); [ \"$c\" = 0 ] || echo boom >&2; exit $c\n",
            calls.display(),
            code.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&hc, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
    let take = |id: &str, terminal: Option<&str>| {
        let mut cmd = w.command(&proj, &["take", id]);
        cmd.env("PATH", &path);
        if let Some(t) = terminal {
            cmd.env("HC_TERMINAL_ID", t);
        }
        cmd.output().unwrap()
    };
    let calls_text = || std::fs::read_to_string(&calls).unwrap_or_default();

    let out = take("c-1", None);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(calls_text(), "", "вне herdr hc не вызывается");

    let out = take("c-1", Some(""));
    assert_eq!(out.status.code(), Some(1), "второй take отказан демоном");
    assert_eq!(calls_text(), "", "пустой HC_TERMINAL_ID = вне herdr");

    std::fs::write(&code, "1").unwrap();
    let out = take("c-3", Some("t7"));
    assert!(out.status.success(), "сбой hc не валит take");
    assert!(
        String::from_utf8_lossy(&out.stderr).contains("warning: hc label: boom"),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(w.ok(&proj, &["show", "c-3"]).contains("\"in_progress\""));

    std::fs::write(&code, "0").unwrap();
    std::fs::write(&calls, "").unwrap();
    w.ok(&proj, &["reset", "c-3"]);
    let out = take("c-3", Some("t7"));
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
    assert_eq!(calls_text(), "label t7 kanban.card=c-3 kanban.board=b-1\n");

    // Отказ демона: метку не ставим.
    std::fs::write(&calls, "").unwrap();
    let out = take("c-3", Some("t7"));
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(calls_text(), "", "take отказан — hc не вызывается");

    // ready/done/reset метку не трогают: hc не вызывается.
    for args in [["reset", "c-3"], ["done", "c-1"]] {
        let mut cmd = w.command(&proj, &args);
        cmd.env("PATH", &path).env("HC_TERMINAL_ID", "t7");
        let out = cmd.output().unwrap();
        assert!(
            out.status.success(),
            "{args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }
    assert_eq!(calls_text(), "", "reset/done hc не вызывают");
}

/// mod herdr (gui-2): `boards --json` отдаёт `fields` доски; `unblock --id` снимает метку с одной карточки.
#[test]
fn boards_json_fields_and_unblock_one_card() {
    let w = World::new();
    let proj = w.dir.path().join("proj");
    std::fs::create_dir_all(&proj).unwrap();
    let text = format!(
        "board_id: b-1\nfolder: {}\nstorage: {}\nfields:\n  layer: {{ default: \"\", choices: [\"\", core] }}\n  severity: {{ nullable: true, choices: [HIGH, LOW] }}\n",
        proj.display(),
        w.dir.path().join("k.db").display()
    );
    std::fs::write(proj.join(".kanban"), text).unwrap();

    let boards: serde_json::Value =
        serde_json::from_str(&w.ok(&proj, &["boards", "--json"])).unwrap();
    assert_eq!(
        boards[0]["fields"],
        serde_json::json!([
            { "name": "layer", "default": "", "nullable": false, "required": false, "editable": true, "choices": ["", "core"] },
            { "name": "severity", "default": null, "nullable": true, "required": false, "editable": true, "choices": ["HIGH", "LOW"] }
        ])
    );

    let fixture = w.dir.path().join("fixture.json");
    std::fs::write(&fixture, FIXTURE).unwrap();
    w.ok(&proj, &["import", fixture.to_str().unwrap()]);
    w.ok(
        &proj,
        &[
            "add",
            "--domain",
            "c",
            "--title",
            "third",
            "--blocked-by",
            "c-1",
        ],
    );
    assert_eq!(
        w.ok(&proj, &["unblock", "c-1", "--id", "c-2"]).trim(),
        "unblock c-2 from c-1"
    );
    let show = |id: &str| -> serde_json::Value {
        serde_json::from_str(&w.ok(&proj, &["show", id])).unwrap()
    };
    assert_eq!(show("c-2")["blocked_by"], serde_json::json!([]));
    assert_eq!(show("c-3")["blocked_by"], serde_json::json!(["c-1"]));
}
