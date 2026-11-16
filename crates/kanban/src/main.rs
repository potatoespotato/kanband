//! `kanban` — CLI доски. Пишет только через демон `kanband` (D26), читает через него же.

mod daemon;
mod env;
mod output;

use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use kanban_core::api::{
    BoardRequest, CreateRequest, EventsRequest, Exported, ImportRequest, MutateRequest, Mutated,
    TaskRequest, TasksRequest, Validated,
};
use kanban_core::client::{Client, ClientError, default_socket};
use kanban_core::command::Command;
use kanban_core::fields::{Edit, NewTask};
use kanban_core::{Status, discover};
use serde_json::{Map, Value};

#[derive(Parser)]
#[command(name = "kanban", about = "Доска задач для агентов: CLI демона kanband")]
struct Cli {
    /// board_id или title доски, если для cwd их найдено несколько.
    #[arg(long, global = true)]
    board: Option<String>,
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// todo → in_progress; в терминале herdr — метки kanban.card/kanban.board (D33).
    Take { id: String },
    /// in_progress → to_merge; ветка — текущая ветка cwd.
    Ready {
        id: String,
        #[arg(long)]
        branch: Option<String>,
    },
    /// to_merge → in_progress.
    Unready { id: String },
    /// in_progress/to_merge → todo.
    Reset { id: String },
    /// Закрыть и разблокировать зависимые.
    Done { id: String },
    /// todo/in_progress → divergence.
    Diverge {
        id: String,
        #[arg(long)]
        note: String,
    },
    /// Добавить блокер (id или epic:*).
    Block {
        id: String,
        #[arg(long = "by")]
        label: String,
    },
    /// Снять метку из blocked_by всех карточек; с --id — только с этой карточки.
    Unblock {
        label: String,
        #[arg(long)]
        id: Option<String>,
    },
    /// Добавить критерии готовности.
    AcceptanceAdd {
        id: String,
        #[arg(long = "text", required = true)]
        texts: Vec<String>,
    },
    /// Закрыть критерий доказательством.
    AcceptanceMet {
        id: String,
        #[arg(long)]
        index: usize,
        #[arg(long)]
        check: String,
    },
    /// Стереть черновик критериев.
    AcceptanceClear { id: String },
    /// Новая карточка <domain>-<n>.
    Add {
        #[arg(long)]
        domain: String,
        #[arg(long)]
        title: String,
        #[arg(long)]
        status: Option<String>,
        #[arg(long, default_value = "")]
        note: String,
        #[arg(long = "blocked-by")]
        blocked_by: Vec<String>,
        /// Поле доски: --field key=value.
        #[arg(long = "field", value_parser = parse_field)]
        fields: Vec<(String, String)>,
    },
    /// Правка title, note и полей доски; '' у nullable-поля — null.
    Edit {
        id: String,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        note: Option<String>,
        #[arg(long = "field", value_parser = parse_field)]
        fields: Vec<(String, String)>,
    },
    /// Карточка JSON-ом.
    Show { id: String },
    /// Список карточек.
    List {
        #[arg(long)]
        status: Option<String>,
        #[arg(long)]
        domain: Option<String>,
        #[arg(long = "field", value_parser = parse_field)]
        fields: Vec<(String, String)>,
        #[arg(long)]
        json: bool,
    },
    /// Доски, найденные для cwd.
    Boards {
        /// JSON: board_id, title, config, socket — для mod; repos — для skills /task, /merge-train.
        #[arg(long)]
        json: bool,
    },
    /// Ручные поля записи domains[]: --set key_gap=… --set title=…
    Domain {
        #[command(subcommand)]
        action: DomainAction,
    },
    /// Ключи meta: --set note=… --set 'sources=["a.md"]'
    Meta {
        #[command(subcommand)]
        action: MetaAction,
    },
    /// Журнал событий.
    Events {
        #[arg(long, default_value_t = 0)]
        since: i64,
        #[arg(long)]
        task: Option<String>,
    },
    /// Глобальная проверка доски (D27); exit 1 при ошибках.
    Validate,
    /// Дамп в репозиторий доски (D2).
    Export {
        /// Закоммитить дамп отдельным коммитом.
        #[arg(long)]
        commit: bool,
        #[arg(long)]
        out: Option<PathBuf>,
    },
    /// Заменить доску содержимым tasks.json (D3).
    Import { file: PathBuf },
    /// Создать .kanban в корне проекта.
    Init {
        #[arg(long)]
        storage: Option<PathBuf>,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        export: Option<PathBuf>,
    },
    /// Управление демоном.
    Daemon {
        #[command(subcommand)]
        action: DaemonAction,
    },
}

#[derive(Subcommand)]
enum DomainAction {
    Edit {
        key: String,
        /// key=value; value — JSON, если разбирается, иначе строка.
        #[arg(long = "set", value_parser = parse_field, required = true)]
        set: Vec<(String, String)>,
    },
}

#[derive(Subcommand)]
enum MetaAction {
    Edit {
        #[arg(long = "set", value_parser = parse_field, required = true)]
        set: Vec<(String, String)>,
    },
}

/// `value` как JSON (`null`, число, массив), иначе как строка.
fn json_map(pairs: Vec<(String, String)>) -> Map<String, Value> {
    pairs
        .into_iter()
        .map(|(k, v)| {
            let value = serde_json::from_str(&v).unwrap_or(Value::String(v));
            (k, value)
        })
        .collect()
}

/// `fields` доски для клиентов без парсера YAML (mod herdr, gui-2), в порядке объявления.
fn fields_json(schema: &kanban_core::config::FieldSchema) -> Result<Value, String> {
    let specs = schema.specs().map_err(|e| e.to_string())?;
    Ok(specs
        .into_iter()
        .map(|(name, s)| {
            serde_json::json!({
                "name": name,
                "default": s.default,
                "nullable": s.nullable,
                "required": s.required,
                "editable": s.editable,
                "choices": s.choices,
            })
        })
        .collect())
}

#[derive(Subcommand)]
enum DaemonAction {
    /// Запустить, если не отвечает.
    Ensure,
    /// Отвечает ли демон.
    Status,
}

fn parse_field(raw: &str) -> Result<(String, String), String> {
    raw.split_once('=')
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .ok_or_else(|| format!("ожидается key=value, получено '{raw}'"))
}

fn fields_map(fields: Vec<(String, String)>) -> Map<String, Value> {
    fields
        .into_iter()
        .map(|(k, v)| (k, Value::String(v)))
        .collect()
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    match run(cli) {
        Ok(code) => code,
        Err(message) => {
            eprintln!("error: {message}");
            ExitCode::FAILURE
        }
    }
}

struct Ctx {
    cwd: PathBuf,
    board: Option<String>,
    client: Client,
}

impl Ctx {
    fn select(&self) -> Result<env::Selected, String> {
        env::select(&self.cwd, self.board.as_deref())
    }

    fn call<Req: serde::Serialize, Resp: serde::de::DeserializeOwned>(
        &self,
        route: &str,
        body: &Req,
    ) -> Result<Resp, String> {
        daemon::ensure(&self.client)?;
        self.client.call(route, body).map_err(|e| match e {
            ClientError::Api(api) => api.message,
            other => other.to_string(),
        })
    }

    fn task(&self, selected: &env::Selected, id: &str) -> Result<Value, String> {
        let req = TaskRequest {
            board: selected.board_ref(),
            id: id.to_owned(),
        };
        self.call("/task", &req)
    }

    fn mutate(&self, command: Command) -> Result<ExitCode, String> {
        self.mutate_on(&self.select()?, command)
    }

    fn mutate_on(&self, selected: &env::Selected, command: Command) -> Result<ExitCode, String> {
        let req = MutateRequest {
            board: selected.board_ref(),
            actor: env::actor(&self.cwd),
            command,
        };
        let done: Mutated = self.call("/mutate", &req)?;
        println!("{}", done.summary);
        Ok(ExitCode::SUCCESS)
    }
}

fn run(cli: Cli) -> Result<ExitCode, String> {
    let cwd = std::env::current_dir().map_err(|e| format!("cwd: {e}"))?;
    let ctx = Ctx {
        cwd,
        board: cli.board,
        client: Client::new(default_socket()),
    };
    match cli.cmd {
        Cmd::Take { id } => {
            let selected = ctx.select()?;
            let code = ctx.mutate_on(&selected, Command::Take { id: id.clone() })?;
            // Переход уже записан: сбой hc не откатывает take.
            if let Err(e) = env::terminal_label(&id, &selected.config.board_id) {
                eprintln!("warning: hc label: {e}");
            }
            Ok(code)
        }
        Cmd::Ready { id, branch } => {
            let branch = match branch {
                Some(b) => b,
                None => ready_branch(&ctx, &id)?,
            };
            ctx.mutate(Command::Ready { id, branch })
        }
        Cmd::Unready { id } => ctx.mutate(Command::Unready { id }),
        Cmd::Reset { id } => ctx.mutate(Command::Reset { id }),
        Cmd::Done { id } => ctx.mutate(Command::Done { id }),
        Cmd::Diverge { id, note } => ctx.mutate(Command::Diverge { id, note }),
        Cmd::Block { id, label } => ctx.mutate(Command::Block { id, label }),
        Cmd::Unblock { label, id } => ctx.mutate(Command::Unblock { label, id }),
        Cmd::AcceptanceAdd { id, texts } => ctx.mutate(Command::AcceptanceAdd { id, texts }),
        Cmd::AcceptanceMet { id, index, check } => {
            ctx.mutate(Command::AcceptanceMet { id, index, check })
        }
        Cmd::AcceptanceClear { id } => ctx.mutate(Command::AcceptanceClear { id }),
        Cmd::Add {
            domain,
            title,
            status,
            note,
            blocked_by,
            fields,
        } => {
            let status = status
                .map(|s| {
                    serde_json::from_value::<Status>(Value::String(s.clone()))
                        .map_err(|_| format!("статус '{s}' неизвестен"))
                })
                .transpose()?;
            let task = NewTask {
                domain,
                title,
                status,
                note,
                blocked_by,
                fields: fields_map(fields),
            };
            ctx.mutate(Command::Add { task })
        }
        Cmd::Edit {
            id,
            title,
            note,
            fields,
        } => ctx.mutate(Command::Edit {
            id,
            edit: Edit {
                title,
                note,
                fields: fields_map(fields),
            },
        }),
        Cmd::Show { id } => {
            let task = ctx.task(&ctx.select()?, &id)?;
            println!(
                "{}",
                serde_json::to_string_pretty(&task).expect("JSON serializes")
            );
            Ok(ExitCode::SUCCESS)
        }
        Cmd::List {
            status,
            domain,
            fields,
            json,
        } => {
            let status = status
                .map(|s| {
                    serde_json::from_value::<Status>(Value::String(s.clone()))
                        .map_err(|_| format!("статус '{s}' неизвестен"))
                })
                .transpose()?;
            let req = TasksRequest {
                board: ctx.select()?.board_ref(),
                status,
                domain,
                fields,
            };
            let rows: Vec<Value> = ctx.call("/tasks", &req)?;
            if json {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&rows).expect("JSON serializes")
                );
            } else {
                for t in &rows {
                    println!("{}", output::list_line(t));
                }
            }
            eprintln!("— {} задач", rows.len());
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Domain {
            action: DomainAction::Edit { key, set },
        } => ctx.mutate(Command::DomainEdit {
            key,
            set: json_map(set),
        }),
        Cmd::Meta {
            action: MetaAction::Edit { set },
        } => ctx.mutate(Command::MetaEdit { set: json_map(set) }),
        Cmd::Boards { json: true } => {
            let boards = env::boards(&ctx.cwd)?
                .iter()
                .map(|f| {
                    Ok(serde_json::json!({
                        "board_id": f.config.board_id,
                        "title": f.config.title,
                        "folder": f.config.folder,
                        "config": f.source,
                        "socket": ctx.client.socket(),
                        "repos": f.config.rules.repos,
                        "fields": fields_json(&f.config.rules.fields)?,
                    }))
                })
                .collect::<Result<Vec<Value>, String>>()?;
            println!(
                "{}",
                serde_json::to_string(&boards).expect("JSON serializes")
            );
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Boards { json: false } => {
            for found in env::boards(&ctx.cwd)? {
                let c = &found.config;
                println!(
                    "{}\t{}\t{}",
                    c.board_id,
                    c.title.as_deref().unwrap_or("-"),
                    found.source.display()
                );
            }
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Events { since, task } => {
            let selected = ctx.select()?;
            let mut since = since;
            loop {
                let page: kanban_core::api::Events = ctx.call(
                    "/events",
                    &EventsRequest {
                        board: selected.board_ref(),
                        since,
                        timeout_ms: 0,
                    },
                )?;
                if page.events.is_empty() {
                    break;
                }
                since = page.last_seq;
                for e in page
                    .events
                    .iter()
                    .filter(|e| task.as_deref().is_none_or(|t| e["task_id"] == t))
                {
                    println!("{}", output::event_line(e));
                }
            }
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Validate => {
            let selected = ctx.select()?;
            let result: Validated = ctx.call(
                "/validate",
                &BoardRequest {
                    board: selected.board_ref(),
                },
            )?;
            for e in &result.errors {
                println!("{e}");
            }
            eprintln!("— {} ошибок", result.errors.len());
            Ok(if result.errors.is_empty() {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            })
        }
        Cmd::Export { commit, out } => export(&ctx, commit, out),
        Cmd::Import { file } => {
            let selected = ctx.select()?;
            let text =
                std::fs::read_to_string(&file).map_err(|e| format!("{}: {e}", file.display()))?;
            let req = ImportRequest {
                board: selected.board_ref(),
                actor: env::actor(&ctx.cwd),
                text,
            };
            let done: Mutated = ctx.call("/import", &req)?;
            println!("{}", done.summary);
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Init {
            storage,
            title,
            export,
        } => init(&ctx, storage, title, export),
        Cmd::Daemon {
            action: DaemonAction::Ensure,
        } => {
            let started = daemon::ensure(&ctx.client)?;
            println!(
                "{}",
                if started {
                    "запущен"
                } else {
                    "уже работает"
                }
            );
            Ok(ExitCode::SUCCESS)
        }
        Cmd::Daemon {
            action: DaemonAction::Status,
        } => {
            let up = ctx.client.is_up();
            println!(
                "{} {}",
                if up {
                    "работает"
                } else {
                    "не отвечает"
                },
                ctx.client.socket().display()
            );
            Ok(if up {
                ExitCode::SUCCESS
            } else {
                ExitCode::FAILURE
            })
        }
    }
}

/// Ветка для `ready`: cwd обязан быть checkout-ом репозитория карточки.
fn ready_branch(ctx: &Ctx, id: &str) -> Result<String, String> {
    let selected = ctx.select()?;
    let task = ctx.task(&selected, id)?;
    let repo_name = task.get("repo").and_then(Value::as_str);
    let repos = &selected.config.rules.repos;
    let repo = match repo_name {
        Some(name) => repos.get(name),
        None if repos.len() == 1 => repos.values().next(),
        None => None,
    };
    if let Some(repo) = repo {
        let ours = env::common_dir(&ctx.cwd).ok_or_else(|| {
            format!(
                "cwd {} не git-checkout — ready зовут из feat-worktree",
                ctx.cwd.display()
            )
        })?;
        if env::common_dir(&repo.path) != Some(ours) {
            return Err(format!(
                "{id}: карточка репозитория {}, а cwd {} — чужой checkout",
                repo.path.display(),
                ctx.cwd.display()
            ));
        }
    }
    env::current_branch(&ctx.cwd)
        .ok_or_else(|| "detached HEAD: ветку не определить, передай --branch".into())
}

fn export(ctx: &Ctx, commit: bool, out: Option<PathBuf>) -> Result<ExitCode, String> {
    let selected = ctx.select()?;
    let exported: Exported = ctx.call(
        "/export",
        &BoardRequest {
            board: selected.board_ref(),
        },
    )?;
    let path = out
        .or(exported.path)
        .ok_or("у доски не задан export в конфиге — передай --out")?;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    std::fs::write(&path, &exported.text).map_err(|e| format!("{}: {e}", path.display()))?;
    println!("{}", path.display());
    if commit {
        let name = selected
            .config
            .title
            .as_deref()
            .unwrap_or(&selected.config.board_id);
        let message = format!("docs(kanban): export {name}");
        let committed = env::git_commit(&selected.config.folder, &path, &message)?;
        eprintln!(
            "{}",
            if committed {
                "закоммичено"
            } else {
                "дамп не изменился — коммит пропущен"
            }
        );
    }
    Ok(ExitCode::SUCCESS)
}

/// `.kanban` в корне проекта (D14) и пустая доска в хранилище. Доска не завелась — файл убирается.
fn init(
    ctx: &Ctx,
    storage: Option<PathBuf>,
    title: Option<String>,
    export: Option<PathBuf>,
) -> Result<ExitCode, String> {
    let root = env::project_root(&ctx.cwd);
    let path = root.join(discover::FILE_NAME);
    if path.exists() {
        return Err(format!("{} уже есть", path.display()));
    }
    let name = root
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "board".into());
    let storage =
        storage.unwrap_or_else(|| PathBuf::from(format!("~/.local/share/kanban/{name}.db")));
    let board_id = uuid::Uuid::new_v4().to_string();
    let mut text = format!(
        "board_id: {board_id}\nfolder: {}\nstorage: {}\n",
        root.display(),
        storage.display()
    );
    if let Some(title) = title {
        text.push_str(&format!("title: {title}\n"));
    }
    if let Some(export) = export {
        text.push_str(&format!("export: {}\n", export.display()));
    }
    std::fs::write(&path, text).map_err(|e| format!("{}: {e}", path.display()))?;
    let req = CreateRequest {
        board: kanban_core::api::BoardRef {
            config: path.clone(),
            board_id,
        },
        actor: env::actor(&ctx.cwd),
    };
    match ctx.call::<_, Mutated>("/create", &req) {
        Ok(done) => {
            println!("{}", path.display());
            eprintln!("{}", done.summary);
            Ok(ExitCode::SUCCESS)
        }
        Err(e) => {
            std::fs::remove_file(&path)
                .map_err(|rm| format!("{e}; {} не удалён: {rm}", path.display()))?;
            Err(format!("доска не заведена, {} убран: {e}", path.display()))
        }
    }
}
