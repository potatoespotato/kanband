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
    ApiError, BoardDump, BoardRequest, ErrorKind, Events, EventsRequest, Exported, ImportRequest,
    MutateRequest, Mutated, Validated,
};
use kanban_core::config::BoardConfig;
use kanban_core::dump::{self, Snapshot};
use kanban_core::store::{ApplyOutcome, Store};
use kanban_core::validate::validate;
use serde_json::{Value, json};

pub use state::AppState;
use state::{Storage, error};

/// Сколько раз пересчитать мутацию, если `version` карточки ушла вперёд (D26).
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
        .route("/events", post(events))
        .route("/import", post(import))
        .route("/export", post(export))
        .route("/validate", post(validate_board))
        .with_state(state)
}

fn internal(e: impl std::fmt::Display) -> ApiError {
    error(ErrorKind::Internal, e.to_string())
}

/// Работа с хранилищем вне async-потока: rusqlite блокирующий.
async fn with_store<T: Send + 'static>(
    storage: &Arc<Storage>,
    f: impl FnOnce(&mut Store) -> Result<T, ApiError> + Send + 'static,
) -> Result<T, ApiError> {
    let storage = storage.clone();
    tokio::task::spawn_blocking(move || {
        let mut store = storage.store.lock().expect("store lock");
        f(&mut store)
    })
    .await
    .map_err(internal)?
}

fn load(store: &Store, board_id: &str) -> Result<Snapshot, ApiError> {
    store.load(board_id).map_err(|e| match e {
        kanban_core::store::StoreError::NoBoard(_) => error(ErrorKind::NotFound, e.to_string()),
        other => internal(other),
    })
}

fn notify(storage: &Storage, seq: i64) {
    storage.seq.send_if_modified(|current| {
        let changed = seq > *current;
        *current = (*current).max(seq);
        changed
    });
}

fn kanban_error(e: KanbanError) -> ApiError {
    match e {
        KanbanError::NotFound(_) => error(ErrorKind::NotFound, e.to_string()),
        KanbanError::Rejected(_) => error(ErrorKind::Rejected, e.to_string()),
        KanbanError::Config(_) => error(ErrorKind::Config, e.to_string()),
    }
}

/// Поток D26: снимок → переход → валидаторы параллельно → запись при той же `version`.
async fn mutate(
    State(app): State<Arc<AppState>>,
    Json(req): Json<MutateRequest>,
) -> Reply<Mutated> {
    let config = app.board(&req.board)?;
    let storage = app.storage(&config.storage)?;
    for _ in 0..MAX_RETRIES {
        let board_id = config.board_id.clone();
        let (snapshot, versions) = with_store(&storage, move |store| {
            Ok((
                load(store, &board_id)?,
                store.versions(&board_id).map_err(internal)?,
            ))
        })
        .await?;
        let mutation = req
            .command
            .run(&snapshot.board, &config.rules)
            .map_err(kanban_error)?;
        validators::check_mutation(&config, &snapshot.board, &mutation)
            .await
            .map_err(|errors| error(ErrorKind::Validator, errors.join("\n")))?;
        let (board_id, actor, m) = (config.board_id.clone(), req.actor.clone(), mutation.clone());
        let outcome = with_store(&storage, move |store| {
            store
                .apply(&board_id, &m, &actor, &versions)
                .map_err(internal)
        })
        .await?;
        match outcome {
            ApplyOutcome::Applied {
                first_seq,
                last_seq,
            } => {
                notify(&storage, last_seq);
                return Ok(Json(Mutated {
                    summary: mutation.summary,
                    first_seq,
                    last_seq,
                }));
            }
            ApplyOutcome::Conflict => continue,
            ApplyOutcome::Invalid(errors) => {
                return Err(error(ErrorKind::Invalid, errors.join("\n")).into());
            }
        }
    }
    Err(error(
        ErrorKind::Conflict,
        format!("доска меняется слишком часто: {MAX_RETRIES} повторов"),
    )
    .into())
}

fn render(config: &BoardConfig, snapshot: &Snapshot) -> String {
    dump::render(snapshot, &config.rules.dump, Some(&config.folder))
}

async fn board(
    State(app): State<Arc<AppState>>,
    Json(req): Json<BoardRequest>,
) -> Reply<BoardDump> {
    let config = app.board(&req.board)?;
    let storage = app.storage(&config.storage)?;
    let board_id = config.board_id.clone();
    let (snapshot, seq) = with_store(&storage, move |store| {
        Ok((
            load(store, &board_id)?,
            store.last_seq(&board_id).map_err(internal)?,
        ))
    })
    .await?;
    let dump: Value = serde_json::from_str(&render(&config, &snapshot)).map_err(internal)?;
    Ok(Json(BoardDump { seq, dump }))
}

/// Long-poll: события после `since`; пусто — ждать до `timeout_ms` (не больше 30 с).
async fn events(State(app): State<Arc<AppState>>, Json(req): Json<EventsRequest>) -> Reply<Events> {
    let config = app.board(&req.board)?;
    let storage = app.storage(&config.storage)?;
    let mut changed = storage.seq.subscribe();
    let wait = Duration::from_millis(req.timeout_ms).min(MAX_WAIT);
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        let (board_id, since) = (config.board_id.clone(), req.since);
        let page = with_store(&storage, move |store| {
            store
                .events_since(&board_id, since, EVENTS_PAGE)
                .map_err(internal)
        })
        .await?;
        if !page.is_empty() || tokio::time::Instant::now() >= deadline {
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
        if tokio::time::timeout_at(deadline, changed.changed())
            .await
            .is_err()
        {
            continue;
        }
    }
}

async fn import(
    State(app): State<Arc<AppState>>,
    Json(req): Json<ImportRequest>,
) -> Reply<Mutated> {
    let config = app.board(&req.board)?;
    let storage = app.storage(&config.storage)?;
    let snapshot =
        dump::parse(&req.text).map_err(|e| error(ErrorKind::BadRequest, e.to_string()))?;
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
    let seq = with_store(&storage, move |store| {
        store
            .import(&board_id, &snapshot, &req.actor)
            .map_err(internal)
    })
    .await?;
    notify(&storage, seq);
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
    let config = app.board(&req.board)?;
    let storage = app.storage(&config.storage)?;
    let board_id = config.board_id.clone();
    let snapshot = with_store(&storage, move |store| load(store, &board_id)).await?;
    let path = config.export.as_ref().map(|p| config.folder.join(p));
    Ok(Json(Exported {
        text: render(&config, &snapshot),
        path,
    }))
}

/// D27: инварианты ядра + валидаторы доски в режиме `board`.
async fn validate_board(
    State(app): State<Arc<AppState>>,
    Json(req): Json<BoardRequest>,
) -> Reply<Validated> {
    let config = app.board(&req.board)?;
    let storage = app.storage(&config.storage)?;
    let board_id = config.board_id.clone();
    let snapshot = with_store(&storage, move |store| load(store, &board_id)).await?;
    let mut errors = validate(&snapshot.board);
    if let Err(more) = validators::check_board(&config, &snapshot.board).await {
        errors.extend(more);
    }
    Ok(Json(Validated { errors }))
}
