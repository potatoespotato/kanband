//! Состояние демона: кеш конфигов досок и по одному писателю на хранилище.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::SystemTime;

use kanban_core::api::{ApiError, BoardRef, ErrorKind};
use kanban_core::config::{BoardConfig, GlobalConfig};
use kanban_core::store::Store;
use tokio::sync::watch;

pub struct Storage {
    /// Один писатель (D26): транзакции хранилища идут строго по очереди.
    pub store: Mutex<Store>,
    /// Последний `seq` хранилища; long-poll ждёт его изменения.
    pub seq: watch::Sender<i64>,
}

/// Конфиги файла и mtime, при котором они прочитаны.
type ConfigCache = HashMap<PathBuf, (SystemTime, Arc<Vec<BoardConfig>>)>;

#[derive(Default)]
pub struct AppState {
    configs: Mutex<ConfigCache>,
    storages: Mutex<HashMap<PathBuf, Arc<Storage>>>,
    home: Option<PathBuf>,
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
            store: Mutex::new(store),
            seq,
        });
        storages.insert(path.to_owned(), storage.clone());
        Ok(storage)
    }
}
