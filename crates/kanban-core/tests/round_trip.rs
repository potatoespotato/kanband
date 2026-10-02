//! Контракт D2/D3 на настоящих досках: import → SQLite → load → export
//! даёт тот же JSON по смыслу. Единственное допущение: `branch: null` ≡ поля нет.
//!
//! `KANBAN_REAL_BOARDS=back.json:meta.json cargo test --all-features --test round_trip -- --nocapture`

#![cfg(feature = "store")]

use kanban_core::config::{DomainRules, DumpRules};
use kanban_core::dump;
use kanban_core::store::Store;
use serde_json::Value;

fn rules_for(doc: &Value) -> DumpRules {
    let is_meta = doc["tasks"][0].get("repo").is_some();
    let (keys, layers): (&[&str], &[&str]) = if is_meta {
        (
            &[
                "id",
                "domain",
                "repo",
                "layer",
                "title",
                "kind",
                "status",
                "blocked_by",
                "branch",
                "severity",
                "back_ref",
                "front_ref",
                "note",
                "acceptance",
            ],
            &[
                "app", "pages", "widgets", "features", "entities", "shared", "routers", "services",
                "schemas", "layers", "events", "docs",
            ],
        )
    } else {
        (
            &[
                "id",
                "domain",
                "layer",
                "title",
                "kind",
                "status",
                "blocked_by",
                "branch",
                "severity",
                "priority",
                "django_ref",
                "fastapi_ref",
                "note",
                "acceptance",
            ],
            &["routers", "layers", "neo4j", "celery", "events"],
        )
    };
    DumpRules {
        key_order: keys.iter().map(|s| s.to_string()).collect(),
        domains: DomainRules {
            order: layers.iter().map(|s| s.to_string()).collect(),
            ..DomainRules::default()
        },
    }
}

fn drop_null_branch(doc: &mut Value) {
    for t in doc["tasks"].as_array_mut().unwrap() {
        let o = t.as_object_mut().unwrap();
        if o.get("branch").is_some_and(Value::is_null) {
            o.shift_remove("branch");
        }
    }
}

#[test]
fn real_boards_survive_import_export() {
    let Ok(paths) = std::env::var("KANBAN_REAL_BOARDS") else {
        eprintln!("KANBAN_REAL_BOARDS не задан — пропуск");
        return;
    };
    for path in paths.split(':') {
        let original_text = std::fs::read_to_string(path).unwrap();
        let mut original: Value = serde_json::from_str(&original_text).unwrap();
        let rules = rules_for(&original);

        let mut store = Store::open_in_memory().unwrap();
        store
            .import("board", &dump::parse(&original_text).unwrap(), "test")
            .unwrap();
        let exported_text = dump::render(&store.load("board").unwrap(), &rules, None);
        let exported: Value = serde_json::from_str(&exported_text).unwrap();

        drop_null_branch(&mut original);
        assert_eq!(exported["meta"], original["meta"], "{path}: meta");
        assert_eq!(exported["tasks"], original["tasks"], "{path}: tasks");
        assert_eq!(
            exported["domains"], original["domains"],
            "{path}: domains (D24, пересчёт)"
        );
        // Равенство Map не смотрит на порядок ключей, а вьюер рисует counts по порядку.
        assert_eq!(
            exported["domains"].to_string(),
            original["domains"].to_string(),
            "{path}: порядок ключей в domains"
        );

        if let Ok(dir) = std::env::var("KANBAN_EXPORT_DIR") {
            let name = path.replace('/', "_");
            std::fs::write(format!("{dir}/{name}"), &exported_text).unwrap();
        }
        eprintln!(
            "{path}: {} карточек — ok",
            original["tasks"].as_array().unwrap().len()
        );
    }
}
