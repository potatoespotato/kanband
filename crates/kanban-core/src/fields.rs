//! Поля карточки по схеме доски (D5): значения для `add`, проверка `edit`.

use serde_json::{Map, Value};

use crate::config::{BoardRules, FieldSpec};
use crate::error::{KanbanError, Result, reject};
use crate::model::Status;

#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct NewTask {
    pub domain: String,
    pub title: String,
    pub status: Option<Status>,
    pub note: String,
    pub blocked_by: Vec<String>,
    pub fields: Map<String, Value>,
}

#[derive(Debug, Clone, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(default)]
pub struct Edit {
    pub title: Option<String>,
    pub note: Option<String>,
    /// Поля доски. Пустая строка у `nullable` поля — `null`.
    pub fields: Map<String, Value>,
}

fn specs(rules: &BoardRules) -> Result<Vec<(String, FieldSpec)>> {
    rules
        .fields
        .specs()
        .map_err(|e| KanbanError::Config(e.to_string()))
}

fn check_choice(name: &str, value: &Value, choices: Option<&[String]>) -> Result<()> {
    match (choices, value) {
        (Some(choices), Value::String(s)) if !choices.iter().any(|c| c == s) => {
            reject(format!("поле '{name}': '{s}' не из {}", choices.join("/")))
        }
        _ => Ok(()),
    }
}

/// Поля новой карточки в порядке схемы: переданное, иначе `default`; `required` без значения — отказ.
pub fn for_new(rules: &BoardRules, given: &Map<String, Value>) -> Result<Map<String, Value>> {
    let specs = specs(rules)?;
    if let Some(unknown) = given.keys().find(|k| !specs.iter().any(|(n, _)| n == *k)) {
        return reject(format!("add: поле '{unknown}' не объявлено в fields доски"));
    }
    let mut fields = Map::new();
    for (name, spec) in &specs {
        let value = match given.get(name) {
            Some(v) => v.clone(),
            None if spec.required => return reject(format!("add: поле '{name}' обязательно")),
            None => spec.default.clone().unwrap_or(Value::Null),
        };
        check_choice(name, &value, spec.choices.as_deref())?;
        fields.insert(name.clone(), value);
    }
    Ok(fields)
}

/// Проверенные значения для `edit`: поле объявлено и `editable`, `''` у `nullable` → `null`.
pub fn for_edit(
    rules: &BoardRules,
    id: &str,
    given: &Map<String, Value>,
) -> Result<Vec<(String, Value)>> {
    let specs = specs(rules)?;
    given
        .iter()
        .map(|(name, value)| {
            let spec = specs
                .iter()
                .find(|(n, s)| n == name && s.editable)
                .map(|(_, s)| s)
                .ok_or_else(|| {
                    KanbanError::Rejected(format!("{id}: поле не редактируется через edit: {name}"))
                })?;
            let value = match value {
                Value::String(s) if s.is_empty() && spec.nullable => Value::Null,
                v => v.clone(),
            };
            check_choice(name, &value, spec.choices.as_deref())?;
            Ok((name.clone(), value))
        })
        .collect()
}
