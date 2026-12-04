//! Состояние демона: кеш конфигов досок; на хранилище — один писатель и пул читателей.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use kanban_core::api::{ApiError, BoardRef, ErrorKind};
use kanban_core::config::{BoardConfig, GlobalConfig};
use kanban_core::store::{Store, StoreError};
use tokio::sync::watch;

/// Сколько свободных читателей держать открытыми; занятые сверх этого открываются на запрос.
const IDLE_READERS: usize = 4;

pub struct Storage {
    path: PathBuf,
    /// Один писатель (D26): транзакции записи идут строго по очереди.
    writer: Mutex<Store>,
    /// Соединения `query_only`: в WAL чтение не ждёт писателя (этап 3, п. «неблокирующее чтение»).
    readers: Mutex<Vec<Store>>,
    /// Последний `seq` хранилища; long-poll ждёт его изменения.
    pub seq: watch::Sender<i64>,
    /// D32: набор `default` полей, по которому доска уже дозаполнена (board_id → отпечаток).
    defaults: Mutex<HashMap<String, String>>,
}

impl Storage {
    /// Набор `default` доски не тот, по которому она дозаполнена (или ещё не дозаполнялась).
    pub fn defaults_changed(&self, board_id: &str, fingerprint: &str) -> bool {
        self.defaults
            .lock()
            .expect("defaults lock")
            .get(board_id)
            .map(String::as_str)
            != Some(fingerprint)
    }

    pub fn mark_defaults(&self, board_id: &str, fingerprint: String) {
        self.defaults
            .lock()
            .expect("defaults lock")
            .insert(board_id.to_owned(), fingerprint);
    }

    /// После `import` карточки приходят из снимка: дозаполнить заново.
    pub fn forget_defaults(&self, board_id: &str) {
        self.defaults
            .lock()
            .expect("defaults lock")
            .remove(board_id);
    }

    pub fn write<T>(&self, f: impl FnOnce(&mut Store) -> T) -> T {
        f(&mut self.writer.lock().expect("writer lock"))
    }

    /// Читатель из пула (или новый) на время `f`; запросы внутри `f` видят один снимок.
    pub fn read<T>(
        &self,
        f: impl FnOnce(&Store) -> Result<T, StoreError>,
    ) -> Result<T, StoreError> {
        let pooled = self.readers.lock().expect("readers lock").pop();
        let reader = match pooled {
            Some(r) => r,
            None => Store::open_reader(&self.path)?,
        };
        let out = reader.read(f);
        let mut idle = self.readers.lock().expect("readers lock");
        if idle.len() < IDLE_READERS {
            idle.push(reader);
        }
        out
    }
}

/// Конфиги файла и mtime, при котором они прочитаны.
type ConfigCache = HashMap<PathBuf, (SystemTime, Arc<Vec<BoardConfig>>)>;

/// Флаг остановки демона: long-poll отвечает сразу, а не держит graceful shutdown до `MAX_WAIT`.
pub struct Closing(watch::Sender<bool>);

impl Default for Closing {
    fn default() -> Self {
        Self(watch::channel(false).0)
    }
}

#[derive(Default)]
pub struct AppState {
    configs: Mutex<ConfigCache>,
    storages: Mutex<HashMap<PathBuf, Arc<Storage>>>,
    home: Option<PathBuf>,
    closing: Closing,
}

pub fn error(kind: ErrorKind, message: impl Into<String>) -> ApiError {
    ApiError {
        kind,
        message: message.into(),
    }
}

impl AppState {
    pub fn new(home: Option<PathBuf>) -> Self {
        Self {
            home,
            ..Self::default()
        }
    }

    /// Демон останавливается: ожидающие long-poll отвечают тем, что есть.
    pub fn close(&self) {
        self.closing.0.send_replace(true);
    }

    pub fn closing(&self) -> watch::Receiver<bool> {
        self.closing.0.subscribe()
    }

    /// Конфиг доски из `.kanban` или глобального файла; перечитывается при смене mtime.
    pub fn board(&self, r: &BoardRef) -> Result<Arc<BoardConfig>, ApiError> {
        let boards = self.configs_at(&r.config)?;
        boards
            .iter()
            .find(|b| b.board_id == r.board_id)
            .cloned()
            .map(Arc::new)
            .ok_or_else(|| {
                error(
                    ErrorKind::Config,
                    format!("{}: нет доски {}", r.config.display(), r.board_id),
                )
            })
    }

    fn configs_at(&self, path: &Path) -> Result<Arc<Vec<BoardConfig>>, ApiError> {
        let config_err = |e: &dyn std::fmt::Display| error(ErrorKind::Config, e.to_string());
        let mtime = std::fs::metadata(path)
            .and_then(|m| m.modified())
            .map_err(|e| config_err(&format!("{}: {e}", path.display())))?;
        let mut cache = self.configs.lock().expect("config cache lock");
        if let Some((seen, boards)) = cache.get(path)
            && *seen == mtime
        {
            return Ok(boards.clone());
        }
        let home = self.home.as_deref();
        let boards = if path
            .file_name()
            .is_some_and(|n| n == kanban_core::discover::FILE_NAME)
        {
            vec![BoardConfig::load(path, home).map_err(|e| config_err(&e))?]
        } else {
            GlobalConfig::load(path, home)
                .map_err(|e| config_err(&e))?
                .boards
        };
        let boards = Arc::new(boards);
        cache.insert(path.to_owned(), (mtime, boards.clone()));
        Ok(boards)
    }

    pub fn storage(&self, path: &Path) -> Result<Arc<Storage>, ApiError> {
        let mut storages = self.storages.lock().expect("storages lock");
        if let Some(s) = storages.get(path) {
            return Ok(s.clone());
        }
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir)
                .map_err(|e| error(ErrorKind::Internal, format!("{}: {e}", dir.display())))?;
        }
        let store = Store::open(path)
            .map_err(|e| error(ErrorKind::Internal, format!("{}: {e}", path.display())))?;
        let (seq, _) = watch::channel(0);
        let storage = Arc::new(Storage {
            path: path.to_owned(),
            writer: Mutex::new(store),
            readers: Mutex::new(Vec::new()),
            seq,
            defaults: Mutex::new(HashMap::new()),
        });
        storages.insert(path.to_owned(), storage.clone());
        Ok(storage)
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use kanban_core::dump;
    use kanban_core::store::Filter;

    use super::*;

    const DOC: &str = r#"{ "meta": {}, "domains": [], "tasks": [
      { "id": "a-1", "domain": "a", "title": "t", "status": "todo", "blocked_by": [], "note": "" } ] }"#;

    #[test]
    fn reads_do_not_wait_for_writer() {
        let dir = tempfile::tempdir().unwrap();
        let state = Arc::new(AppState::default());
        let storage = state.storage(&dir.path().join("k.db")).unwrap();
        storage
            .write(|s| s.import("b", &dump::parse(DOC).unwrap(), "test"))
            .unwrap();

        let busy = storage.clone();
        let (held_tx, held_rx) = std::sync::mpsc::channel();
        let writer = std::thread::spawn(move || {
            busy.write(|_| {
                held_tx.send(()).unwrap();
                std::thread::sleep(Duration::from_millis(500));
            })
        });
        held_rx.recv().unwrap();
        let started = Instant::now();
        let tasks = storage.read(|s| s.tasks("b", &Filter::default())).unwrap();
        let waited = started.elapsed();
        writer.join().unwrap();
        assert_eq!(tasks.len(), 1);
        assert!(
            waited < Duration::from_millis(200),
            "чтение ждало писателя {waited:?}"
        );
    }

    #[test]
    fn reader_sees_writer_commit() {
        let dir = tempfile::tempdir().unwrap();
        let storage = AppState::default()
            .storage(&dir.path().join("k.db"))
            .unwrap();
        storage
            .write(|s| s.import("b", &dump::parse(DOC).unwrap(), "test"))
            .unwrap();
        assert_eq!(storage.read(|s| s.last_seq("b")).unwrap(), 1);
        storage
            .write(|s| s.import("b", &dump::parse(DOC).unwrap(), "test"))
            .unwrap();
        assert_eq!(
            storage.read(|s| s.last_seq("b")).unwrap(),
            2,
            "пул отдаёт читателя без устаревшего снимка"
        );
    }

    #[test]
    fn readers_are_query_only() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("k.db");
        AppState::default().storage(&path).unwrap();
        let mut reader = Store::open_reader(&path).unwrap();
        let err = reader
            .import("b", &dump::parse(DOC).unwrap(), "x")
            .unwrap_err();
        assert!(err.to_string().contains("readonly"), "{err}");
    }
}
