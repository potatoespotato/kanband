//! `kanband` — единственный писатель хранилищ kanban (D26). Протокол — `kanban_core::api`.

pub mod state;
pub mod validators;

use std::sync::Arc;
use std::time::Duration;

use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use axum::{Json, Router};
use kanban_core::KanbanError;
use kanban_core::api::{
    ApiError, BoardDump, BoardRequest, CreateRequest, ErrorKind, Events, EventsRequest, Exported,
    ImportRequest, MutateRequest, Mutated, TaskRequest, TasksRequest, Validated,
};
use kanban_core::config::BoardConfig;
use kanban_core::dump;
use kanban_core::store::{Committed, Filter, Store, StoreError};
use kanban_core::validate::validate;
use serde_json::{Value, json};

pub use state::AppState;
use state::{Storage, error};

/// Сколько раз повторить мутацию, если затронутые карточки изменились после валидации (D26).
pub const MAX_RETRIES: usize = 8;
const EVENTS_PAGE: usize = 500;
const MAX_WAIT: Duration = Duration::from_secs(30);

pub struct Failure(ApiError);

impl From<ApiError> for Failure {
    fn from(e: ApiError) -> Self {
        Self(e)
    }
}

impl IntoResponse for Failure {
    fn into_response(self) -> Response {
        let status = match self.0.kind {
            ErrorKind::NotFound => StatusCode::NOT_FOUND,
            ErrorKind::Rejected | ErrorKind::Invalid | ErrorKind::Validator => {
                StatusCode::UNPROCESSABLE_ENTITY
            }
            ErrorKind::Conflict => StatusCode::CONFLICT,
            ErrorKind::Config | ErrorKind::BadRequest => StatusCode::BAD_REQUEST,
            ErrorKind::Internal => StatusCode::INTERNAL_SERVER_ERROR,
        };
        (status, Json(self.0)).into_response()
    }
}

type Reply<T> = Result<Json<T>, Failure>;

pub fn router(state: Arc<AppState>) -> Router {
    Router::new()
        .route("/health", post(|| async { Json(json!({ "ok": true })) }))
        .route("/mutate", post(mutate))
        .route("/board", post(board))
        .route("/task", post(task))
        .route("/tasks", post(tasks))
        .route("/events", post(events))
        .route("/create", post(create))
        .route("/import", post(import))
        .route("/export", post(export))
        .route("/validate", post(validate_board))
        .with_state(state)
}

/// Ошибка хранилища → ошибка API: предусловие, инвариант, отсутствие — по своим видам.
fn store_error(e: StoreError) -> ApiError {
    match e {
        StoreError::NoBoard(_) => error(ErrorKind::NotFound, e.to_string()),
        StoreError::Kanban(k) => match k {
            KanbanError::NotFound(_) => error(ErrorKind::NotFound, k.to_string()),
            KanbanError::Rejected(_) => error(ErrorKind::Rejected, k.to_string()),
            KanbanError::Config(_) => error(ErrorKind::Config, k.to_string()),
            KanbanError::Invariant(_) => error(ErrorKind::Invalid, k.to_string()),
        },
        other => error(ErrorKind::Internal, other.to_string()),
    }
}

/// Запись вне async-потока: rusqlite блокирующий; писатель один.
async fn with_writer<T: Send + 'static>(
    storage: &Arc<Storage>,
    f: impl FnOnce(&mut Store) -> Result<T, StoreError> + Send + 'static,
) -> Result<T, ApiError> {
    let storage = storage.clone();
    tokio::task::spawn_blocking(move || storage.write(f).map_err(store_error))
        .await
        .map_err(|e| error(ErrorKind::Internal, e.to_string()))?
}

/// Чтение отдельным соединением: не ждёт писателя; запросы внутри `f` — один снимок.
async fn with_reader<T: Send + 'static>(
    storage: &Arc<Storage>,
    f: impl FnOnce(&Store) -> Result<T, StoreError> + Send + 'static,
) -> Result<T, ApiError> {
    let storage = storage.clone();
    tokio::task::spawn_blocking(move || storage.read(f).map_err(store_error))
        .await
        .map_err(|e| error(ErrorKind::Internal, e.to_string()))?
}

fn notify(storage: &Storage, seq: i64) {
    storage.seq.send_if_modified(|current| {
        let changed = seq > *current;
        *current = (*current).max(seq);
        changed
    });
}

/// `actor` событий, которые пишет сам демон, а не клиент.
const DAEMON_ACTOR: &str = "kanband";

/// Отпечаток набора `default` полей доски: смена `.kanban` с новым `default` — новый отпечаток.
fn defaults_fingerprint(config: &BoardConfig) -> Result<String, ApiError> {
    let specs = config
        .rules
        .fields
        .specs()
        .map_err(|e| error(ErrorKind::Config, e.to_string()))?;
    let defaults: Vec<(String, Value)> = specs
        .into_iter()
        .filter_map(|(name, spec)| spec.default.map(|d| (name, d)))
        .collect();
    Ok(json!(defaults).to_string())
}

/// D32: у карточек без ключа поля с `default` — дозаполнить. Один раз на набор `default`
/// доски: первый запрос после старта демона или после смены `.kanban`.
async fn ensure_defaults(
    config: &Arc<BoardConfig>,
    storage: &Arc<Storage>,
) -> Result<(), ApiError> {
    let fingerprint = defaults_fingerprint(config)?;
    if !storage.defaults_changed(&config.board_id, &fingerprint) {
        return Ok(());
    }
    let c = config.clone();
    let seq = with_writer(storage, move |s| {
        s.backfill_defaults(&c.board_id, &c.rules, DAEMON_ACTOR)
    })
    .await?;
    storage.mark_defaults(&config.board_id, fingerprint);
    if let Some(seq) = seq {
        notify(storage, seq);
    }
    Ok(())
}

async fn opened(
    app: &AppState,
    board: &kanban_core::api::BoardRef,
) -> Result<(Arc<BoardConfig>, Arc<Storage>), ApiError> {
    let config = app.board(board)?;
    let storage = app.storage(&config.storage)?;
    ensure_defaults(&config, &storage).await?;
    Ok((config, storage))
}

/// D26: без валидаторов — одна транзакция. С валидаторами — `prepare` (выполнить и
/// откатить) → валидаторы параллельно, без лока → `commit` при той же `version`.
async fn mutate(
    State(app): State<Arc<AppState>>,
    Json(req): Json<MutateRequest>,
) -> Reply<Mutated> {
    let (config, storage) = opened(&app, &req.board).await?;
    let req = Arc::new(req);
    for _ in 0..MAX_RETRIES {
        let checked = if config.rules.validators.is_empty() {
            None
        } else {
            let (c, r) = (config.clone(), req.clone());
            let prepared = with_writer(&storage, move |s| {
                s.prepare(&c.board_id, &r.command, &c.rules)
            })
            .await?;
            validators::check_mutation(&config, &prepared)
                .await
                .map_err(|errors| error(ErrorKind::Validator, errors.join("\n")))?;
            Some(prepared)
        };
        let (c, r) = (config.clone(), req.clone());
        let committed = with_writer(&storage, move |s| {
            s.commit(
                &c.board_id,
                &r.command,
                &c.rules,
                &r.actor,
                checked.as_ref(),
            )
        })
        .await?;
        match committed {
            Committed::Applied {
                summary,
                first_seq,
                last_seq,
            } => {
                notify(&storage, last_seq);
                return Ok(Json(Mutated {
                    summary,
                    first_seq,
                    last_seq,
                }));
            }
            Committed::Conflict => continue,
        }
    }
    Err(error(
        ErrorKind::Conflict,
        format!("карточки меняются слишком часто: {MAX_RETRIES} повторов"),
    )
    .into())
}

fn task_value(config: &BoardConfig, t: &kanban_core::Task) -> Value {
    Value::Object(dump::task_object(t, &config.rules.dump.key_order))
}

async fn task(State(app): State<Arc<AppState>>, Json(req): Json<TaskRequest>) -> Reply<Value> {
    let (config, storage) = opened(&app, &req.board).await?;
    let board_id = config.board_id.clone();
    let id = req.id.clone();
    let found = with_reader(&storage, move |s| s.task(&board_id, &id)).await?;
    let t = found.ok_or_else(|| {
        error(
            ErrorKind::NotFound,
            format!("карточка '{}' не найдена", req.id),
        )
    })?;
    Ok(Json(task_value(&config, &t)))
}

async fn tasks(
    State(app): State<Arc<AppState>>,
    Json(req): Json<TasksRequest>,
) -> Reply<Vec<Value>> {
    let (config, storage) = opened(&app, &req.board).await?;
    let board_id = config.board_id.clone();
    let filter = Filter {
        ids: None,
        status: req.status,
        domain: req.domain,
        fields: req.fields,
    };
    let (found, times) = with_reader(&storage, move |s| {
        Ok((s.tasks(&board_id, &filter)?, s.times(&board_id)?))
    })
    .await?;
    // Время — только в ответе `/tasks`, не в `Task`: иначе оно уйдёт в дамп (D2).
    Ok(Json(
        found
            .iter()
            .map(|t| {
                let mut v = task_value(&config, t);
                if let (Value::Object(o), Some(at)) = (&mut v, times.get(&t.id)) {
                    o.insert("created_at".into(), Value::String(at.created_at.clone()));
                    o.insert("updated_at".into(), Value::String(at.updated_at.clone()));
                }
                v
            })
            .collect(),
    ))
}

async fn board(
    State(app): State<Arc<AppState>>,
    Json(req): Json<BoardRequest>,
) -> Reply<BoardDump> {
    let (config, storage) = opened(&app, &req.board).await?;
    let c = config.clone();
    let (text, seq, times) = with_reader(&storage, move |s| {
        Ok((
            s.export(&c.board_id, &c.rules.dump, Some(&c.folder))?,
            s.last_seq(&c.board_id)?,
            s.times(&c.board_id)?,
        ))
    })
    .await?;
    let dump: Value =
        serde_json::from_str(&text).map_err(|e| error(ErrorKind::Internal, e.to_string()))?;
    Ok(Json(BoardDump { seq, dump, times }))
}

/// Long-poll: события после `since`; пусто — ждать до `timeout_ms` (не больше 30 с).
async fn events(State(app): State<Arc<AppState>>, Json(req): Json<EventsRequest>) -> Reply<Events> {
    let (config, storage) = opened(&app, &req.board).await?;
    let mut changed = storage.seq.subscribe();
    let mut closing = app.closing();
    let deadline =
        tokio::time::Instant::now() + Duration::from_millis(req.timeout_ms).min(MAX_WAIT);
    loop {
        let (board_id, since) = (config.board_id.clone(), req.since);
        let page = with_reader(&storage, move |s| {
            s.events_since(&board_id, since, EVENTS_PAGE)
        })
        .await?;
        if !page.is_empty() || tokio::time::Instant::now() >= deadline || *closing.borrow() {
            let last_seq = page.last().map_or(req.since, |e| e.seq);
            let events = page
                .into_iter()
                .map(|e| serde_json::to_value(e).expect("event serializes"));
            return Ok(Json(Events {
                events: events.collect(),
                last_seq,
            }));
        }
        // Изменение могло прийти от другой доски того же хранилища: перечитать и ждать дальше.
        tokio::select! {
            _ = tokio::time::timeout_at(deadline, changed.changed()) => {}
            _ = closing.wait_for(|c| *c) => {}
        }
    }
}

async fn create(
    State(app): State<Arc<AppState>>,
    Json(req): Json<CreateRequest>,
) -> Reply<Mutated> {
    let (config, storage) = opened(&app, &req.board).await?;
    let c = config.clone();
    let seq = with_writer(&storage, move |s| {
        s.create(&c.board_id, c.title.as_deref(), &req.actor)
    })
    .await?;
    notify(&storage, seq);
    let name = config
        .title
        .clone()
        .unwrap_or_else(|| config.board_id.clone());
    Ok(Json(Mutated {
        summary: format!("create {name}"),
        first_seq: seq,
        last_seq: seq,
    }))
}

async fn import(
    State(app): State<Arc<AppState>>,
    Json(req): Json<ImportRequest>,
) -> Reply<Mutated> {
    let (config, storage) = opened(&app, &req.board).await?;
    let snapshot =
        dump::parse(&req.text).map_err(|e| error(ErrorKind::BadRequest, e.to_string()))?;
    // Схема отклонит битый снимок и сама; проверка здесь даёт список всех ошибок, а не первую.
    let errors = validate(&snapshot.board);
    if !errors.is_empty() {
        return Err(error(ErrorKind::Invalid, errors.join("\n")).into());
    }
    let summary = format!(
        "import {} ({} карточек)",
        config.board_id,
        snapshot.board.tasks.len()
    );
    let board_id = config.board_id.clone();
    let seq = with_writer(&storage, move |s| {
        s.import(&board_id, &snapshot, &req.actor)
    })
    .await?;
    notify(&storage, seq);
    storage.forget_defaults(&config.board_id);
    ensure_defaults(&config, &storage).await?;
    Ok(Json(Mutated {
        summary,
        first_seq: seq,
        last_seq: seq,
    }))
}

async fn export(
    State(app): State<Arc<AppState>>,
    Json(req): Json<BoardRequest>,
) -> Reply<Exported> {
    let (config, storage) = opened(&app, &req.board).await?;
    let c = config.clone();
    let text = with_reader(&storage, move |s| {
        s.export(&c.board_id, &c.rules.dump, Some(&c.folder))
    })
    .await?;
    let path = config.export.as_ref().map(|p| config.folder.join(p));
    Ok(Json(Exported { text, path }))
}

/// D27: инварианты на всей доске + валидаторы доски в режиме `board`.
async fn validate_board(
    State(app): State<Arc<AppState>>,
    Json(req): Json<BoardRequest>,
) -> Reply<Validated> {
    let (config, storage) = opened(&app, &req.board).await?;
    let board_id = config.board_id.clone();
    let board = with_reader(&storage, move |s| s.board(&board_id)).await?;
    let mut errors = validate(&board);
    if let Err(more) = validators::check_board(&config, &board).await {
        errors.extend(more);
    }
    Ok(Json(Validated { errors }))
}
