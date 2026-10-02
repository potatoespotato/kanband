//! Дамп доски в формате `docs/kanban/tasks.json` (D2) и разбор его при `import` (D3).
//!
//! Формат — как у `_save` в `scripts/kanban.py`: JSON, отступ 2, UTF-8 без
//! экранирования, `\n` в конце. `index.html` и вьюеры читают дамп без правок.

use std::path::Path;

use serde_json::{Map, Value};

use crate::config::{DomainRules, DumpRules};
use crate::model::{Board, Task};

/// Всё, что хранит доска сверх карточек.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    /// `meta` целиком, включая `epics`.
    pub meta: Map<String, Value>,
    /// Ручная часть `domains`: всё, кроме вычисляемых `counts` и `gaps` (D24).
    pub domains: Vec<Map<String, Value>>,
    pub board: Board,
}

#[derive(Debug, thiserror::Error)]
pub enum DumpError {
    #[error("tasks.json не читается: {0}")]
    Json(#[from] serde_json::Error),
    #[error("tasks.json: {0}")]
    Shape(String),
}

const COMPUTED_DOMAIN_KEYS: [&str; 2] = ["counts", "gaps"];

pub fn parse(text: &str) -> Result<Snapshot, DumpError> {
    let mut doc: Map<String, Value> = serde_json::from_str(text)?;
    let meta = match doc.remove("meta") {
        Some(Value::Object(m)) => m,
        None => Map::new(),
        Some(_) => return Err(DumpError::Shape("meta не объект".into())),
    };
    let tasks: Vec<Task> =
        serde_json::from_value(doc.remove("tasks").unwrap_or(Value::Array(vec![])))?;
    let domains = match doc.remove("domains") {
        Some(Value::Array(items)) => items
            .into_iter()
            .map(|item| match item {
                Value::Object(mut m) => {
                    for key in COMPUTED_DOMAIN_KEYS {
                        m.shift_remove(key);
                    }
                    Ok(m)
                }
                _ => Err(DumpError::Shape("domains[] не объект".into())),
            })
            .collect::<Result<_, _>>()?,
        None => Vec::new(),
        Some(_) => return Err(DumpError::Shape("domains не список".into())),
    };
    if let Some(extra) = doc.keys().next() {
        return Err(DumpError::Shape(format!(
            "неизвестный ключ верхнего уровня: {extra}"
        )));
    }
    let epics = match meta.get("epics") {
        Some(Value::Object(m)) => m
            .iter()
            .map(|(k, v)| (k.clone(), v.as_str().unwrap_or_default().to_owned()))
            .collect(),
        _ => Default::default(),
    };
    Ok(Snapshot {
        meta,
        domains,
        board: Board { tasks, epics },
    })
}

/// Текст дампа. `folder` нужен, чтобы проверить хаб нового домена (`hub_pattern`).
pub fn render(snapshot: &Snapshot, rules: &DumpRules, folder: Option<&Path>) -> String {
    let mut doc = Map::new();
    doc.insert("meta".into(), Value::Object(snapshot.meta.clone()));
    doc.insert(
        "domains".into(),
        Value::Array(domains(snapshot, &rules.domains, folder)),
    );
    let tasks = snapshot
        .board
        .tasks
        .iter()
        .map(|t| Value::Object(task_object(t, &rules.key_order)));
    doc.insert("tasks".into(), Value::Array(tasks.collect()));
    let mut text =
        serde_json::to_string_pretty(&Value::Object(doc)).expect("JSON value serializes");
    text.push('\n');
    text
}

/// Карточка в порядке `key_order`. `branch: null` не пишется: поля нет — ветки нет.
fn task_object(task: &Task, key_order: &[String]) -> Map<String, Value> {
    let mut flat = match serde_json::to_value(task).expect("task serializes") {
        Value::Object(m) => m,
        _ => unreachable!("Task serializes to an object"),
    };
    if flat.get("branch").is_some_and(Value::is_null) {
        flat.shift_remove("branch");
    }
    let mut ordered = Map::new();
    for key in key_order {
        if let Some((k, v)) = flat.shift_remove_entry(key) {
            ordered.insert(k, v);
        }
    }
    ordered.extend(flat);
    ordered
}

/// `domains`: ручные записи + `counts`/`gaps` по карточкам; новый домен получает запись.
pub fn domains(snapshot: &Snapshot, rules: &DomainRules, folder: Option<&Path>) -> Vec<Value> {
    let tasks = &snapshot.board.tasks;
    let mut entries = snapshot.domains.clone();
    let mut new_keys: Vec<&str> = tasks
        .iter()
        .map(|t| t.domain.as_str())
        .filter(|d| {
            !entries
                .iter()
                .any(|e| e.get("key").and_then(Value::as_str) == Some(*d))
        })
        .collect();
    new_keys.sort_unstable();
    new_keys.dedup();
    for key in new_keys {
        let hub = rules
            .hub_pattern
            .as_ref()
            .map(|p| p.replace("{key}", key))
            .filter(|p| folder.is_some_and(|f| f.join(p).is_file()));
        let mut entry = Map::new();
        entry.insert("key".into(), key.into());
        entry.insert("title".into(), key.into());
        entry.insert("key_gap".into(), "".into());
        entry.insert("hub".into(), hub.map_or(Value::Null, Value::String));
        entries.push(entry);
    }
    entries
        .into_iter()
        .map(|manual| {
            let key = manual
                .get("key")
                .and_then(Value::as_str)
                .unwrap_or_default();
            let own: Vec<&Task> = tasks.iter().filter(|t| t.domain == key).collect();
            let gaps = own.iter().filter(|t| !t.status.is_closed()).count();
            // Порядок ключей как у `sync_domains`: counts и gaps после title.
            let mut entry = Map::new();
            for (k, v) in &manual {
                entry.insert(k.clone(), v.clone());
                if k == "title" {
                    entry.insert("counts".into(), Value::Object(counts(&own, rules)));
                    entry.insert("gaps".into(), gaps.into());
                }
            }
            if !entry.contains_key("counts") {
                entry.insert("counts".into(), Value::Object(counts(&own, rules)));
                entry.insert("gaps".into(), gaps.into());
            }
            Value::Object(entry)
        })
        .collect()
}

/// `{группа: "закрыто/всего"}` — порт `_layer_counts`.
fn counts(tasks: &[&Task], rules: &DomainRules) -> Map<String, Value> {
    let mut per: Vec<(String, usize, usize)> = Vec::new();
    for t in tasks {
        let group = t
            .fields
            .get(&rules.group_by)
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .unwrap_or(&rules.empty_label);
        let closed = usize::from(t.status.is_closed());
        match per.iter_mut().find(|(g, _, _)| g == group) {
            Some(cell) => {
                cell.1 += 1;
                cell.2 += closed;
            }
            None => per.push((group.to_owned(), 1, closed)),
        }
    }
    let rank = |g: &str| {
        if let Some(i) = rules.order.iter().position(|o| o == g) {
            (0, i, String::new())
        } else if g == rules.empty_label {
            (2, 0, String::new())
        } else {
            (1, 0, g.to_owned())
        }
    };
    per.sort_by_key(|(g, _, _)| rank(g));
    per.into_iter()
        .map(|(g, total, closed)| (g, Value::String(format!("{closed}/{total}"))))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOC: &str = r#"{
  "meta": { "title": "t", "epics": { "epic:a": "A" } },
  "domains": [ { "key": "x", "title": "X", "counts": {}, "gaps": 9, "key_gap": "manual" } ],
  "tasks": [
    { "id": "x-1", "domain": "x", "layer": "routers", "title": "a", "kind": "todo", "status": "done", "blocked_by": [], "note": "" },
    { "id": "x-2", "domain": "x", "layer": "", "title": "b", "kind": "todo", "status": "todo", "blocked_by": ["epic:a"], "branch": null, "note": "" },
    { "id": "y-1", "domain": "y", "layer": "aaa", "title": "c", "kind": "todo", "status": "todo", "blocked_by": [], "note": "", "acceptance": [] }
  ]
}"#;

    fn rules() -> DumpRules {
        DumpRules {
            key_order: [
                "id",
                "domain",
                "layer",
                "title",
                "kind",
                "status",
                "blocked_by",
                "branch",
                "note",
                "acceptance",
            ]
            .map(String::from)
            .to_vec(),
            domains: DomainRules {
                order: vec!["routers".into()],
                ..DomainRules::default()
            },
        }
    }

    #[test]
    fn parse_splits_meta_domains_tasks() {
        let s = parse(DOC).unwrap();
        assert_eq!(s.board.tasks.len(), 3);
        assert_eq!(s.board.epics["epic:a"], "A");
        assert!(!s.domains[0].contains_key("counts"));
        assert_eq!(s.domains[0]["key_gap"], "manual");
    }

    #[test]
    fn render_recomputes_domains_and_keeps_manual_fields() {
        let out: Value =
            serde_json::from_str(&render(&parse(DOC).unwrap(), &rules(), None)).unwrap();
        let d = &out["domains"];
        assert_eq!(
            d[0]["counts"],
            serde_json::json!({ "routers": "1/1", "без слоя": "0/1" })
        );
        assert_eq!(d[0]["gaps"], 1);
        assert_eq!(d[0]["key_gap"], "manual");
        assert_eq!(d[1]["key"], "y");
        assert_eq!(d[1]["hub"], Value::Null);
    }

    #[test]
    fn render_drops_null_branch_and_orders_keys() {
        let text = render(&parse(DOC).unwrap(), &rules(), None);
        let out: Value = serde_json::from_str(&text).unwrap();
        assert!(out["tasks"][1].get("branch").is_none());
        assert!(
            out["tasks"][0].get("acceptance").is_none(),
            "нет поля — не появляется"
        );
        let keys: Vec<&String> = out["tasks"][2].as_object().unwrap().keys().collect();
        assert_eq!(
            keys,
            [
                "id",
                "domain",
                "layer",
                "title",
                "kind",
                "status",
                "blocked_by",
                "note",
                "acceptance"
            ]
        );
        assert!(text.ends_with("}\n") && text.contains("без слоя"));
    }

    #[test]
    fn parse_rejects_unknown_top_level_key() {
        assert!(parse(r#"{"tasks": [], "extra": 1}"#).is_err());
    }
}
