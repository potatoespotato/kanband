//! Дамп доски в формате `docs/kanban/tasks.json` (D2) и разбор его при `import` (D3).
//!
//! Формат — как у `_save` в `scripts/kanban.py`: JSON, отступ 2, UTF-8 без
//! экранирования, `\n` в конце. `index.html` и вьюеры читают дамп без правок.
//! `domains` здесь не считаются: их отдаёт хранилище запросом (D24).

use serde_json::{Map, Value};

use crate::config::DomainRules;
use crate::model::{Board, Task};

/// Содержимое `tasks.json` после разбора.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Snapshot {
    /// `meta` без `epics`: эпики — в `board.epics`.
    pub meta: Map<String, Value>,
    /// Ручная часть `domains`: всё, кроме вычисляемых `counts` и `gaps`.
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

pub const COMPUTED_DOMAIN_KEYS: [&str; 2] = ["counts", "gaps"];

pub fn parse(text: &str) -> Result<Snapshot, DumpError> {
    let mut doc: Map<String, Value> = serde_json::from_str(text)?;
    let mut meta = match doc.remove("meta") {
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
    // Ключ остаётся пустым: так export вернёт эпики на прежнее место в meta.
    let epics = match meta.get_mut("epics") {
        Some(Value::Object(m)) => std::mem::take(m)
            .into_iter()
            .map(|(k, v)| (k, v.as_str().unwrap_or_default().to_owned()))
            .collect(),
        _ => Default::default(),
    };
    Ok(Snapshot {
        meta,
        domains,
        board: Board { tasks, epics },
    })
}

/// Текст дампа из частей, которые хранилище читает отдельными запросами.
pub fn render(
    meta: &Map<String, Value>,
    domains: &[Value],
    tasks: &[Task],
    key_order: &[String],
) -> String {
    let mut doc = Map::new();
    doc.insert("meta".into(), Value::Object(meta.clone()));
    doc.insert("domains".into(), Value::Array(domains.to_vec()));
    let tasks = tasks
        .iter()
        .map(|t| Value::Object(task_object(t, key_order)));
    doc.insert("tasks".into(), Value::Array(tasks.collect()));
    let mut text =
        serde_json::to_string_pretty(&Value::Object(doc)).expect("JSON value serializes");
    text.push('\n');
    text
}

/// Карточка в порядке `key_order`. `branch: null` не пишется: поля нет — ветки нет.
pub fn task_object(task: &Task, key_order: &[String]) -> Map<String, Value> {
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

/// Группа counts для значения поля: пусто и `null` — `empty_label`.
pub fn group_of<'a>(value: Option<&'a str>, rules: &'a DomainRules) -> &'a str {
    value
        .filter(|s| !s.is_empty())
        .unwrap_or(&rules.empty_label)
}

/// Порядок групп как у `_layer_counts`: `order`, затем по алфавиту, `empty_label` — последней.
pub fn sort_groups(groups: &mut [(String, i64, i64)], rules: &DomainRules) {
    groups.sort_by_key(|(g, _, _)| {
        if let Some(i) = rules.order.iter().position(|o| o == g) {
            (0, i, String::new())
        } else if *g == rules.empty_label {
            (2, 0, String::new())
        } else {
            (1, 0, g.clone())
        }
    });
}

/// Запись `domains[]`: ручные поля + `counts`/`gaps` сразу после `title`, как у `sync_domains`.
pub fn domain_entry(
    manual: &Map<String, Value>,
    groups: &[(String, i64, i64)],
    gaps: i64,
) -> Value {
    let counts: Map<String, Value> = groups
        .iter()
        .map(|(g, total, closed)| (g.clone(), Value::String(format!("{closed}/{total}"))))
        .collect();
    let mut entry = Map::new();
    for (k, v) in manual {
        entry.insert(k.clone(), v.clone());
        if k == "title" {
            entry.insert("counts".into(), Value::Object(counts.clone()));
            entry.insert("gaps".into(), gaps.into());
        }
    }
    if !entry.contains_key("counts") {
        entry.insert("counts".into(), Value::Object(counts));
        entry.insert("gaps".into(), gaps.into());
    }
    Value::Object(entry)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DOC: &str = r#"{
  "meta": { "title": "t", "epics": { "epic:a": "A" }, "note": "n" },
  "domains": [ { "key": "x", "title": "X", "counts": {}, "gaps": 9, "key_gap": "manual" } ],
  "tasks": [
    { "id": "x-1", "domain": "x", "layer": "", "title": "b", "status": "todo", "blocked_by": ["epic:a"], "branch": null, "note": "" }
  ]
}"#;

    #[test]
    fn parse_moves_epics_out_of_meta_and_drops_computed_domain_keys() {
        let s = parse(DOC).unwrap();
        assert_eq!(s.board.epics["epic:a"], "A");
        assert_eq!(s.meta["epics"], serde_json::json!({}));
        assert_eq!(
            s.meta.keys().collect::<Vec<_>>(),
            ["title", "epics", "note"]
        );
        assert!(!s.domains[0].contains_key("counts"));
    }

    #[test]
    fn task_object_drops_null_branch_and_orders_keys() {
        let s = parse(DOC).unwrap();
        let order = ["id", "domain", "layer", "title"].map(String::from);
        let obj = task_object(&s.board.tasks[0], &order);
        assert!(obj.get("branch").is_none());
        assert_eq!(
            obj.keys().take(4).collect::<Vec<_>>(),
            ["id", "domain", "layer", "title"]
        );
    }

    #[test]
    fn groups_sort_like_layer_counts() {
        let rules = DomainRules {
            order: vec!["routers".into()],
            ..DomainRules::default()
        };
        let mut g = vec![
            ("без слоя".into(), 1, 0),
            ("zeta".into(), 1, 1),
            ("routers".into(), 2, 1),
            ("alpha".into(), 1, 0),
        ];
        sort_groups(&mut g, &rules);
        let names: Vec<_> = g.iter().map(|(n, _, _)| n.as_str()).collect();
        assert_eq!(names, ["routers", "alpha", "zeta", "без слоя"]);
        let entry = domain_entry(&parse(DOC).unwrap().domains[0], &g, 3);
        assert_eq!(
            entry.as_object().unwrap().keys().collect::<Vec<_>>(),
            ["key", "title", "counts", "gaps", "key_gap"]
        );
    }

    #[test]
    fn parse_rejects_unknown_top_level_key() {
        assert!(parse(r#"{"tasks": [], "extra": 1}"#).is_err());
    }
}
