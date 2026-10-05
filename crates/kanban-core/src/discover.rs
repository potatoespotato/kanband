//! Поиск досок для cwd (D11, D14, D16, D20–D22).
//!
//! 1. Корень проекта: из worktree — main-checkout через `git rev-parse --git-common-dir`.
//! 2. `.kanban` в корне и ниже на `discovery.depth` уровней, кроме `discovery.skip`.
//! 3. `.kanban`, у которого `folder` не совпадает с его папкой, — копия: пропуск.
//! 4. `discovery.include` глобального конфига: доска, чей `folder` или `repos.*.path`
//!    содержит корень. Так мета-доска видна из checkout-ов своих репозиториев.
//! 5. Ни одной доски — доски глобального конфига, чей `folder` содержит корень.

use std::path::{Path, PathBuf};
use std::process::Command;

use crate::config::{BoardConfig, ConfigError, Discovery, GlobalConfig};

pub const FILE_NAME: &str = ".kanban";

#[derive(Debug, Clone)]
pub struct Found {
    pub config: BoardConfig,
    /// `.kanban` или глобальный конфиг, откуда взята доска.
    pub source: PathBuf,
}

#[derive(Debug, Default)]
pub struct Discovered {
    pub boards: Vec<Found>,
    /// Пропущенные `.kanban`: копии и файлы с ошибкой. Клиент показывает их как предупреждения.
    pub skipped: Vec<(PathBuf, String)>,
}

pub struct Env<'a> {
    pub home: Option<&'a Path>,
    pub global_config: Option<&'a Path>,
}

pub fn discover(cwd: &Path, env: &Env<'_>) -> Result<Discovered, ConfigError> {
    let global = match env.global_config {
        Some(path) if path.exists() => GlobalConfig::load(path, env.home)?,
        _ => GlobalConfig::default(),
    };
    let root = project_root(cwd);
    let mut found = Discovered::default();
    for path in kanban_files(&root, &global.discovery) {
        match BoardConfig::load(&path, env.home) {
            Ok(config) => match owner_mismatch(&config, &path) {
                None if found
                    .boards
                    .iter()
                    .any(|f| f.config.board_id == config.board_id) =>
                {
                    found.skipped.push((
                        path,
                        format!("board_id {} уже найден выше", config.board_id),
                    ))
                }
                None => found.boards.push(Found {
                    config,
                    source: path,
                }),
                Some(reason) => found.skipped.push((path, reason)),
            },
            Err(e) => found.skipped.push((path, e.to_string())),
        }
    }
    for path in &global.discovery.include {
        include(&mut found, path, &root, env.home);
    }
    if found.boards.is_empty() {
        let source = env.global_config.map(Path::to_owned).unwrap_or_default();
        found.boards = global
            .boards
            .into_iter()
            .filter(|b| canonical(&root).starts_with(canonical(&b.folder)))
            .map(|config| Found {
                config,
                source: source.clone(),
            })
            .collect();
    }
    Ok(found)
}

/// Доска из `discovery.include`, если корень лежит в её `folder` или в одном из `repos`.
fn include(found: &mut Discovered, path: &Path, root: &Path, home: Option<&Path>) {
    if !path.is_file() {
        found
            .skipped
            .push((path.to_owned(), "include: файла нет".into()));
        return;
    }
    let config = match BoardConfig::load(path, home) {
        Ok(config) => config,
        Err(e) => return found.skipped.push((path.to_owned(), e.to_string())),
    };
    if let Some(reason) = owner_mismatch(&config, path) {
        return found.skipped.push((path.to_owned(), reason));
    }
    let root = canonical(root);
    let covers = std::iter::once(&config.folder)
        .chain(config.rules.repos.values().map(|r| &r.path))
        .any(|dir| root.starts_with(canonical(dir)));
    let known = found
        .boards
        .iter()
        .any(|f| f.config.board_id == config.board_id);
    if covers && !known {
        found.boards.push(Found {
            config,
            source: path.to_owned(),
        });
    }
}

/// Корень проекта для cwd. Вне git — сам cwd.
pub fn project_root(cwd: &Path) -> PathBuf {
    let git = |args: &[&str]| -> Option<PathBuf> {
        let out = Command::new("git")
            .arg("-C")
            .arg(cwd)
            .args(args)
            .output()
            .ok()?;
        out.status
            .success()
            .then(|| PathBuf::from(String::from_utf8_lossy(&out.stdout).trim()))
    };
    let common = git(&["rev-parse", "--path-format=absolute", "--git-common-dir"]);
    match common {
        // Обычный checkout и worktree: общий `.git` лежит в main-checkout.
        Some(dir) if dir.file_name().is_some_and(|n| n == ".git") => {
            dir.parent().map_or_else(|| cwd.to_owned(), Path::to_owned)
        }
        // Submodule и прочие раскладки: верх рабочего дерева.
        Some(_) => git(&["rev-parse", "--show-toplevel"]).unwrap_or_else(|| cwd.to_owned()),
        None => cwd.to_owned(),
    }
}

fn kanban_files(root: &Path, discovery: &Discovery) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut level = vec![root.to_owned()];
    for depth in 0..=discovery.depth {
        let mut next = Vec::new();
        for dir in level {
            let candidate = dir.join(FILE_NAME);
            if candidate.is_file() {
                files.push(candidate);
            }
            if depth == discovery.depth {
                continue;
            }
            let Ok(entries) = std::fs::read_dir(&dir) else {
                continue;
            };
            let mut children: Vec<PathBuf> = entries
                .filter_map(Result::ok)
                .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
                .map(|e| e.path())
                .filter(|p| !is_skipped(root, p, &discovery.skip))
                .collect();
            children.sort();
            next.extend(children);
        }
        level = next;
    }
    files
}

fn is_skipped(root: &Path, dir: &Path, skip: &[String]) -> bool {
    let rel = dir.strip_prefix(root).unwrap_or(dir);
    skip.iter().any(|s| {
        let s = Path::new(s);
        rel.ends_with(s) || dir.file_name().is_some_and(|n| Path::new(n) == s)
    })
}

fn owner_mismatch(config: &BoardConfig, path: &Path) -> Option<String> {
    let dir = path.parent()?;
    (canonical(&config.folder) != canonical(dir)).then(|| {
        format!(
            "копия: folder={} не совпадает с {}",
            config.folder.display(),
            dir.display()
        )
    })
}

fn canonical(path: &Path) -> PathBuf {
    std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn write_board(dir: &Path, id: &str, folder: &Path) {
        std::fs::create_dir_all(dir).unwrap();
        let text = format!(
            "board_id: {id}\nfolder: {}\nstorage: /tmp/k.db\n",
            folder.display()
        );
        std::fs::write(dir.join(FILE_NAME), text).unwrap();
    }

    fn git(dir: &Path, args: &[&str]) {
        let ok = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .unwrap()
            .status
            .success();
        assert!(ok, "git {args:?}");
    }

    fn ids(found: &Discovered) -> Vec<&str> {
        found
            .boards
            .iter()
            .map(|f| f.config.board_id.as_str())
            .collect()
    }

    const NO_ENV: Env<'static> = Env {
        home: None,
        global_config: None,
    };

    #[test]
    fn finds_root_board_and_children_within_depth() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write_board(root, "meta", root);
        write_board(&root.join("front"), "front", &root.join("front"));
        write_board(&root.join("a/b/c"), "deep", &root.join("a/b/c"));
        let found = discover(root, &NO_ENV).unwrap();
        assert_eq!(ids(&found), ["meta", "front"]);
    }

    #[test]
    fn skips_copy_whose_folder_points_elsewhere() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        write_board(root, "meta", root);
        write_board(&root.join("backup"), "meta-copy", root);
        let found = discover(root, &NO_ENV).unwrap();
        assert_eq!(ids(&found), ["meta"]);
        assert!(found.skipped[0].1.starts_with("копия"));
    }

    #[test]
    fn skips_configured_dirs() {
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path();
        let wt = root.join(".claude/worktrees");
        write_board(&wt, "wt", &wt);
        write_board(&root.join("node_modules"), "nm", &root.join("node_modules"));
        assert!(discover(root, &NO_ENV).unwrap().boards.is_empty());
    }

    #[test]
    fn worktree_resolves_to_main_checkout() {
        let tmp = tempfile::tempdir().unwrap();
        let main = tmp.path().join("main");
        std::fs::create_dir(&main).unwrap();
        git(&main, &["init", "-q"]);
        git(
            &main,
            &[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "i",
            ],
        );
        let wt = main.join(".claude/worktrees/feat");
        git(&main, &["worktree", "add", "-q", wt.to_str().unwrap()]);
        write_board(&main, "main-board", &main);
        assert_eq!(canonical(&project_root(&wt)), canonical(&main));
        std::fs::create_dir(wt.join("src")).unwrap();
        assert_eq!(
            ids(&discover(&wt.join("src"), &NO_ENV).unwrap()),
            ["main-board"]
        );
    }

    #[test]
    fn falls_back_to_global_config_by_folder() {
        let tmp = tempfile::tempdir().unwrap();
        let project = tmp.path().join("proj");
        std::fs::create_dir(&project).unwrap();
        let global = tmp.path().join("config.yaml");
        let text = format!(
            "boards:\n  - {{ board_id: g, folder: {}, storage: /tmp/g.db }}\n  - {{ board_id: other, folder: /nowhere, storage: /tmp/o.db }}\n",
            project.display()
        );
        std::fs::write(&global, text).unwrap();
        let env = Env {
            home: None,
            global_config: Some(&global),
        };
        assert_eq!(ids(&discover(&project, &env).unwrap()), ["g"]);
    }

    fn write_meta(meta: &Path, folder: &Path, front: &Path) {
        std::fs::create_dir_all(meta).unwrap();
        let text = format!(
            "board_id: meta\nfolder: {}\nstorage: /tmp/k.db\nrepos:\n  front: {{ path: {}, integration_branch: main }}\n",
            folder.display(),
            front.display()
        );
        std::fs::write(meta.join(FILE_NAME), text).unwrap();
    }

    fn include_env(tmp: &Path, include: &[&Path]) -> std::path::PathBuf {
        let global = tmp.join("config.yaml");
        let list: Vec<String> = include.iter().map(|p| p.display().to_string()).collect();
        let text = format!("discovery:\n  include: [{}]\n", list.join(", "));
        std::fs::write(&global, text).unwrap();
        global
    }

    #[test]
    fn include_board_is_visible_from_its_repo_checkout() {
        let tmp = tempfile::tempdir().unwrap();
        let (meta, front, back) = (
            tmp.path().join("meta"),
            tmp.path().join("front"),
            tmp.path().join("back"),
        );
        write_meta(&meta, &meta, &front);
        write_board(&back, "back", &back);
        std::fs::create_dir_all(front.join("src")).unwrap();
        let global = include_env(tmp.path(), &[&meta.join(FILE_NAME)]);
        let env = Env {
            home: None,
            global_config: Some(&global),
        };
        assert_eq!(ids(&discover(&front.join("src"), &env).unwrap()), ["meta"]);
        assert_eq!(ids(&discover(&meta, &env).unwrap()), ["meta"]);
        assert_eq!(ids(&discover(&back, &env).unwrap()), ["back"]);
    }

    #[test]
    fn include_board_joins_boards_found_by_walk() {
        let tmp = tempfile::tempdir().unwrap();
        let (meta, front) = (tmp.path().join("meta"), tmp.path().join("front"));
        write_meta(&meta, &meta, &front);
        write_board(&front, "front", &front);
        let global = include_env(tmp.path(), &[&meta.join(FILE_NAME)]);
        let env = Env {
            home: None,
            global_config: Some(&global),
        };
        let found = discover(&front, &env).unwrap();
        assert_eq!(ids(&found), ["front", "meta"]);
        assert!(found.skipped.is_empty());
    }

    #[test]
    fn include_skips_missing_file_and_copy() {
        let tmp = tempfile::tempdir().unwrap();
        let (meta, front, copy) = (
            tmp.path().join("meta"),
            tmp.path().join("front"),
            tmp.path().join("copy"),
        );
        write_meta(&copy, &meta, &front);
        std::fs::create_dir_all(&front).unwrap();
        let missing = tmp.path().join("nowhere/.kanban");
        let global = include_env(tmp.path(), &[&missing, &copy.join(FILE_NAME)]);
        let env = Env {
            home: None,
            global_config: Some(&global),
        };
        let found = discover(&front, &env).unwrap();
        assert!(found.boards.is_empty());
        let reasons: Vec<&str> = found.skipped.iter().map(|(_, r)| r.as_str()).collect();
        assert_eq!(reasons.len(), 2);
        assert!(reasons[0].starts_with("include: файла нет"));
        assert!(reasons[1].starts_with("копия"));
    }
}
