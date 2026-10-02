//! Текстовый вывод в формате `scripts/kanban.py` (`cmd_list`).

use serde_json::Value;

pub fn find_task<'a>(dump: &'a Value, id: &str) -> Option<&'a Value> {
    dump["tasks"].as_array()?.iter().find(|t| t["id"] == id)
}

pub fn filter<'a>(
    dump: &'a Value,
    status: Option<&str>,
    domain: Option<&str>,
    fields: &[(String, String)],
) -> Vec<&'a Value> {
    let Some(tasks) = dump["tasks"].as_array() else {
        return Vec::new();
    };
    tasks
        .iter()
        .filter(|t| status.is_none_or(|s| t["status"] == s))
        .filter(|t| domain.is_none_or(|d| t["domain"] == d))
        .filter(|t| fields.iter().all(|(k, v)| t[k.as_str()] == v.as_str()))
        .collect()
}

pub fn list_line(t: &Value) -> String {
    let text = |key: &str| t[key].as_str().unwrap_or_default().to_owned();
    let repo = t["repo"]
        .as_str()
        .map(|r| format!(" {r:<6}"))
        .unwrap_or_default();
    let branch = t["branch"]
        .as_str()
        .map(|b| format!(" branch={b}"))
        .unwrap_or_default();
    let items = t["acceptance"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    let met = items.iter().filter(|i| i["state"] == "met").count();
    let acc = if items.is_empty() {
        String::new()
    } else {
        format!(" acceptance={met}/{}", items.len())
    };
    let blocked: Vec<&str> = t["blocked_by"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let blk = if blocked.is_empty() {
        String::new()
    } else {
        format!(" blocked_by={blocked:?}")
    };
    format!(
        "{:<20}{repo} {:<12} {}{branch}{acc}{blk}",
        text("id"),
        text("status"),
        text("title")
    )
}

pub fn event_line(e: &Value) -> String {
    let field = e["field"].as_str().unwrap_or("-");
    let change = match field {
        "*" | "-" => e["new"].to_string(),
        _ => format!("{} → {}", e["old"], e["new"]),
    };
    format!(
        "{:>6} {} {:<16} {:<14} {:<12} {:<10} {change}",
        e["seq"],
        e["at"].as_str().unwrap_or_default(),
        e["op"].as_str().unwrap_or_default(),
        e["task_id"].as_str().unwrap_or("-"),
        field,
        e["actor"].as_str().unwrap_or_default(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn list_line_matches_python_format() {
        let t = json!({
            "id": "admin-3", "repo": "front", "status": "in_progress", "title": "T",
            "branch": "feat/x", "blocked_by": ["admin-1"],
            "acceptance": [ { "state": "met" }, { "state": "open" } ]
        });
        assert_eq!(
            list_line(&t),
            "admin-3              front  in_progress  T branch=feat/x acceptance=1/2 blocked_by=[\"admin-1\"]"
        );
        let plain = json!({ "id": "a-1", "status": "todo", "title": "X", "blocked_by": [] });
        assert_eq!(list_line(&plain), "a-1                  todo         X");
    }
}
