//! Конфиг доски: `.kanban` в корне проекта (D14, D21) или запись в
//! `~/.config/kanban/config.yaml` (D11).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("{path}: {source}")]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("{path}: {source}")]
    Parse {
        path: PathBuf,
        source: serde_norway::Error,
    },
    #[error("{0}")]
    Invalid(String),
}

/// Одна доска. Поля `.kanban` и элемента `boards:` глобального конфига совпадают.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BoardConfig {
    pub board_id: String,
    /// Папка-владелец. `.kanban`, лежащий не в ней, — копия и игнорируется (D21).
    pub folder: PathBuf,
    /// Файл SQLite. В одном файле может быть несколько досок (D15).
    pub storage: PathBuf,
    #[serde(default)]
    pub title: Option<String>,
    /// Куда пишет `kanban export`, относительно `folder`.
    #[serde(default)]
    pub export: Option<PathBuf>,
    #[serde(flatten)]
    pub rules: BoardRules,
}

/// Правила доски, которые читают переходы и инварианты.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct BoardRules {
    /// Репозитории доски. Карточка выбирает свой полем `repo`; при одном репозитории поле не нужно.
    #[serde(default)]
    pub repos: BTreeMap<String, Repo>,
    /// Поля карточки сверх ядра (D5), в порядке объявления.
    #[serde(default)]
    pub fields: FieldSchema,
    #[serde(default)]
    pub on_diverge: OnDiverge,
    #[serde(default)]
    pub validators: Vec<Validator>,
    #[serde(default)]
    pub dump: DumpRules,
}

/// Форма дампа `tasks.json` (D2, D24).
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DumpRules {
    /// Порядок ключей карточки. Ключи вне списка идут следом, в порядке `fields`.
    #[serde(default)]
    pub key_order: Vec<String>,
    #[serde(default)]
    pub domains: DomainRules,
}

/// Как считать `domains[].counts`: «закрыто/всего» по значению поля `group_by`.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DomainRules {
    #[serde(default = "default_group_by")]
    pub group_by: String,
    /// Группы, которые идут первыми; остальные — по алфавиту, `empty_label` — последней.
    #[serde(default)]
    pub order: Vec<String>,
    #[serde(default = "default_empty_label")]
    pub empty_label: String,
    /// Путь хаба нового домена относительно `folder`, `{key}` — ключ домена.
    /// Хаб ставится, только если файл существует.
    #[serde(default)]
    pub hub_pattern: Option<String>,
}

fn default_group_by() -> String {
    "layer".to_owned()
}

fn default_empty_label() -> String {
    "без слоя".to_owned()
}

impl Default for DomainRules {
    fn default() -> Self {
        Self {
            group_by: default_group_by(),
            order: Vec::new(),
            empty_label: default_empty_label(),
            hub_pattern: None,
        }
    }
}

/// Репозиторий доски. Поля после `integration_branch` читают skills `/task` и
/// `/merge-train` (D29): ядро их не исполняет.
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Repo {
    pub path: PathBuf,
    /// Ветка, в которую вливает merge-train; `ready` с неё не принимается.
    pub integration_branch: String,
    /// Shell-команды до `take` (`/task`) и до мержей репозитория (`/merge-train`);
    /// ненулевой exit — стоп.
    #[serde(default)]
    pub preflight: Vec<String>,
    /// Shell-команды в новом worktree до первой правки.
    #[serde(default)]
    pub setup: Vec<String>,
    /// Гейты `/task` перед `ready`; `{domain}` — поле `domain` карточки.
    #[serde(default)]
    pub gates: Vec<String>,
    /// Регресс-чек `/merge-train` после очереди репозитория; пусто — репозиторий не мержится.
    #[serde(default)]
    pub regression: Vec<String>,
    /// Файлы проектной процедуры относительно `path`, BLOCKING для обоих skills.
    #[serde(default)]
    pub procedure: Vec<PathBuf>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(transparent)]
pub struct FieldSchema(pub serde_norway::Mapping);

#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FieldSpec {
    #[serde(default)]
    pub default: Option<Value>,
    #[serde(default)]
    pub nullable: bool,
    #[serde(default)]
    pub required: bool,
    #[serde(default = "yes")]
    pub editable: bool,
    #[serde(default)]
    pub choices: Option<Vec<String>>,
}

fn yes() -> bool {
    true
}

impl FieldSchema {
    /// Поля в порядке объявления. Ошибка формы — `ConfigError::Invalid`.
    pub fn specs(&self) -> Result<Vec<(String, FieldSpec)>, ConfigError> {
        self.0
            .iter()
            .map(|(key, value)| {
                let name = key.as_str().ok_or_else(|| {
                    ConfigError::Invalid(format!("fields: ключ {key:?} не строка"))
                })?;
                let spec = if value.is_null() {
                    FieldSpec {
                        editable: true,
                        ..FieldSpec::default()
                    }
                } else {
                    serde_norway::from_value(value.clone())
                        .map_err(|e| ConfigError::Invalid(format!("fields.{name}: {e}")))?
                };
                Ok((name.to_owned(), spec))
            })
            .collect()
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OnDiverge {
    /// Поля, которые `diverge` выставляет вместе со статусом.
    #[serde(default)]
    pub set_fields: Map<String, Value>,
}

/// Проверка, которую демон вызывает на каждую мутацию (D23, D26).
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Validator {
    pub command: Vec<String>,
    #[serde(default = "default_validator_timeout")]
    pub timeout_ms: u64,
}

fn default_validator_timeout() -> u64 {
    5_000
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Discovery {
    #[serde(default = "default_depth")]
    pub depth: usize,
    #[serde(default = "default_skip")]
    pub skip: Vec<String>,
    /// `.kanban` вне обхода: доска многорепного мета-репозитория, видимая из её `repos`.
    #[serde(default)]
    pub include: Vec<PathBuf>,
}

fn default_depth() -> usize {
    2
}

fn default_skip() -> Vec<String> {
    [".git", "node_modules", "target", ".claude/worktrees"]
        .map(String::from)
        .to_vec()
}

impl Default for Discovery {
    fn default() -> Self {
        Self {
            depth: default_depth(),
            skip: default_skip(),
            include: Vec::new(),
        }
    }
}

/// `~/.config/kanban/config.yaml`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct GlobalConfig {
    #[serde(default)]
    pub boards: Vec<BoardConfig>,
    #[serde(default)]
    pub discovery: Discovery,
}

impl BoardConfig {
    pub fn load(path: &Path, home: Option<&Path>) -> Result<Self, ConfigError> {
        let mut config: Self = read_yaml(path)?;
        config.expand(home);
        config.rules.fields.specs()?;
        Ok(config)
    }

    fn expand(&mut self, home: Option<&Path>) {
        self.folder = expand_home(&self.folder, home);
        self.storage = expand_home(&self.storage, home);
        for repo in self.rules.repos.values_mut() {
            repo.path = expand_home(&repo.path, home);
        }
    }
}

impl GlobalConfig {
    pub fn load(path: &Path, home: Option<&Path>) -> Result<Self, ConfigError> {
        let mut config: Self = read_yaml(path)?;
        for include in &mut config.discovery.include {
            *include = expand_home(include, home);
        }
        for board in &mut config.boards {
            board.expand(home);
            board.rules.fields.specs()?;
        }
        Ok(config)
    }
}

impl BoardRules {
    /// Интеграционная ветка репозитория карточки.
    pub fn integration_branch(&self, repo: Option<&str>) -> Result<&str, String> {
        let found = match repo {
            Some(name) => self.repos.get(name),
            None if self.repos.len() == 1 => self.repos.values().next(),
            None => None,
        };
        match (found, repo) {
            (Some(r), _) => Ok(&r.integration_branch),
            (None, Some(name)) => Err(format!("репозиторий '{name}' не объявлен в repos доски")),
            (None, None) => Err(format!(
                "у карточки нет repo, а в доске {} репозиториев",
                self.repos.len()
            )),
        }
    }
}

fn read_yaml<T: serde::de::DeserializeOwned>(path: &Path) -> Result<T, ConfigError> {
    let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Read {
        path: path.to_owned(),
        source,
    })?;
    serde_norway::from_str(&text).map_err(|source| ConfigError::Parse {
        path: path.to_owned(),
        source,
    })
}

pub fn expand_home(path: &Path, home: Option<&Path>) -> PathBuf {
    match (path.strip_prefix("~"), home) {
        (Ok(rest), Some(home)) => home.join(rest),
        _ => path.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const META: &str = r#"
board_id: 6f1c2e0a-0000-0000-0000-000000000001
folder: ~/gitlab-biocad/repka
storage: ~/.local/share/kanban/repka.db
export: docs/kanban/tasks.json
repos:
  front: { path: ~/gitlab-biocad/repka-front, integration_branch: feat/front-admin }
  back: { path: ~/gitlab-biocad/repka-back-fastapi, integration_branch: qa }
fields:
  repo: { required: true, editable: false, choices: [front, back] }
  layer: { default: "" }
  kind: { default: todo }
  severity: { nullable: true }
  back_ref: { nullable: true }
on_diverge:
  set_fields: { kind: divergence, layer: divergence }
"#;

    fn load(text: &str) -> BoardConfig {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".kanban");
        std::fs::write(&path, text).unwrap();
        BoardConfig::load(&path, Some(Path::new("/home/u"))).unwrap()
    }

    #[test]
    fn expands_home_in_all_paths() {
        let config = load(META);
        assert_eq!(config.folder, Path::new("/home/u/gitlab-biocad/repka"));
        assert_eq!(
            config.storage,
            Path::new("/home/u/.local/share/kanban/repka.db")
        );
        assert_eq!(
            config.rules.repos["back"].path,
            Path::new("/home/u/gitlab-biocad/repka-back-fastapi")
        );
    }

    #[test]
    fn keeps_field_declaration_order() {
        let names: Vec<_> = load(META)
            .rules
            .fields
            .specs()
            .unwrap()
            .into_iter()
            .map(|(n, _)| n)
            .collect();
        assert_eq!(names, ["repo", "layer", "kind", "severity", "back_ref"]);
    }

    #[test]
    fn integration_branch_follows_task_repo() {
        let rules = load(META).rules;
        assert_eq!(
            rules.integration_branch(Some("front")).unwrap(),
            "feat/front-admin"
        );
        assert!(rules.integration_branch(None).is_err());
        assert!(rules.integration_branch(Some("docs")).is_err());
    }

    #[test]
    fn single_repo_board_needs_no_repo_field() {
        let config = load(
            "board_id: b\nfolder: /p\nstorage: /s.db\nrepos:\n  back: { path: /p, integration_branch: qa }\n",
        );
        assert_eq!(config.rules.integration_branch(None).unwrap(), "qa");
    }

    #[test]
    fn repo_skill_keys_default_to_empty() {
        let back = &load(META).rules.repos["back"];
        assert!(back.preflight.is_empty() && back.setup.is_empty() && back.gates.is_empty());
        assert!(back.regression.is_empty() && back.procedure.is_empty());
    }

    #[test]
    fn reads_repo_skill_keys() {
        let config = load(
            r#"
board_id: b
folder: /p
storage: /s.db
repos:
  back:
    path: ~/back
    integration_branch: qa
    preflight: ["git -C ../django rev-parse HEAD"]
    setup: ["uv sync"]
    gates: ["just parity test tests/parity/{domain}", "just lint"]
    regression: ["just parity test"]
    procedure: [.claude/kanban-procedure.md]
"#,
        );
        let back = &config.rules.repos["back"];
        assert_eq!(back.path, Path::new("/home/u/back"));
        assert_eq!(back.preflight, ["git -C ../django rev-parse HEAD"]);
        assert_eq!(back.setup, ["uv sync"]);
        assert_eq!(
            back.gates,
            ["just parity test tests/parity/{domain}", "just lint"]
        );
        assert_eq!(back.regression, ["just parity test"]);
        assert_eq!(back.procedure, [Path::new(".claude/kanban-procedure.md")]);
    }

    #[test]
    fn rejects_unknown_repo_keys() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".kanban");
        std::fs::write(
            &path,
            "board_id: b\nfolder: /p\nstorage: /s.db\nrepos:\n  back: { path: /p, integration_branch: qa, gate: [x] }\n",
        )
        .unwrap();
        assert!(BoardConfig::load(&path, None).is_err());
    }

    #[test]
    fn rejects_unknown_keys() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(".kanban");
        std::fs::write(
            &path,
            "board_id: b\nfolder: /p\nstorage: /s.db\nlaunch: /rtask\n",
        )
        .unwrap();
        assert!(BoardConfig::load(&path, None).is_err());
    }
}
