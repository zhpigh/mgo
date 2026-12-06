//! Deterministic canonical request bytes for the authority-owned idempotency
//! ledger.
//!
//! Canonical bytes may contain sensitive action input and therefore must never
//! be logged, audited, or returned by the claim authority. Only their SHA-256
//! digest crosses the redacted ledger result boundary.

use std::collections::BTreeMap;

use mgo_core::phase1::action::ActionEnvelope;
use serde_json::{Map, Value};

pub const CANONICAL_ACTION_SCHEMA: &str = "mgo.action.v1";
pub const CANONICALIZATION_ID: &str = "mgo-action-canonical-json-v1";

/// Build the exact canonical request value.
///
/// Included: schema/canonicalization identity, stable target lineage/target
/// identity, device/app/surface, authenticated actor, typed action and execution
/// constraints, relative timeout, and idempotency key.
///
/// Excluded: operation ID, session/claim/fence/boot, request/correlation IDs,
/// absolute deadline, and remote session/pairing context. Retained retries remain
/// compatible across daemon/session/claim generations, reconnects, and authority
/// transfer while changed execution constraints still conflict.
pub fn canonical_action_value(envelope: &ActionEnvelope) -> Result<Value, serde_json::Error> {
    let action = serde_json::to_value(&envelope.action)?;
    let mut object = Map::new();
    object.insert(
        "schema".to_string(),
        Value::String(CANONICAL_ACTION_SCHEMA.to_string()),
    );
    object.insert(
        "canonicalization".to_string(),
        Value::String(CANONICALIZATION_ID.to_string()),
    );
    object.insert(
        "device_id".to_string(),
        Value::String(envelope.device_id.to_string()),
    );
    object.insert(
        "target_lineage_id".to_string(),
        Value::String(envelope.authority_scope.target_lineage_id.to_string()),
    );
    object.insert(
        "target_id".to_string(),
        Value::String(envelope.target_id.to_string()),
    );
    object.insert(
        "target_kind".to_string(),
        serde_json::to_value(envelope.authority_scope.target_kind)?,
    );
    object.insert(
        "deployment_mode".to_string(),
        serde_json::to_value(envelope.authority_scope.deployment_mode)?,
    );
    object.insert(
        "control_direction".to_string(),
        serde_json::to_value(envelope.authority_scope.control_direction)?,
    );
    object.insert(
        "app_id".to_string(),
        serde_json::to_value(&envelope.authority_scope.app_id)?,
    );
    object.insert(
        "surface_id".to_string(),
        serde_json::to_value(&envelope.surface_id)?,
    );
    object.insert(
        "actor_id".to_string(),
        Value::String(envelope.actor.actor_id.to_string()),
    );
    object.insert("action".to_string(), action);
    object.insert(
        "preconditions".to_string(),
        serde_json::to_value(&envelope.preconditions)?,
    );
    object.insert(
        "wait_predicate".to_string(),
        serde_json::to_value(&envelope.wait_predicate)?,
    );
    object.insert(
        "postconditions".to_string(),
        serde_json::to_value(&envelope.postconditions)?,
    );
    object.insert(
        "held_inputs".to_string(),
        serde_json::to_value(&envelope.held_inputs)?,
    );
    object.insert(
        "timeout_ms".to_string(),
        Value::Number(envelope.timeout_ms.into()),
    );
    object.insert(
        "idempotency_key".to_string(),
        envelope
            .idempotency_key
            .as_ref()
            .map(|key| Value::String(key.to_string()))
            .unwrap_or(Value::Null),
    );
    Ok(Value::Object(object))
}

/// Serialize JSON as compact UTF-8 with recursively sorted object keys. Array
/// order remains significant. Strings use serde_json's deterministic escaping.
pub fn canonical_json_bytes(value: &Value) -> Result<Vec<u8>, serde_json::Error> {
    let mut output = String::new();
    write_canonical(value, &mut output)?;
    Ok(output.into_bytes())
}

pub fn canonical_action_bytes(envelope: &ActionEnvelope) -> Result<Vec<u8>, serde_json::Error> {
    canonical_json_bytes(&canonical_action_value(envelope)?)
}

fn write_canonical(value: &Value, output: &mut String) -> Result<(), serde_json::Error> {
    match value {
        Value::Null => output.push_str("null"),
        Value::Bool(value) => output.push_str(if *value { "true" } else { "false" }),
        Value::Number(value) => output.push_str(&value.to_string()),
        Value::String(value) => output.push_str(&serde_json::to_string(value)?),
        Value::Array(values) => {
            output.push('[');
            for (index, value) in values.iter().enumerate() {
                if index != 0 {
                    output.push(',');
                }
                write_canonical(value, output)?;
            }
            output.push(']');
        }
        Value::Object(object) => {
            let sorted: BTreeMap<&String, &Value> = object.iter().collect();
            output.push('{');
            for (index, (key, value)) in sorted.into_iter().enumerate() {
                if index != 0 {
                    output.push(',');
                }
                output.push_str(&serde_json::to_string(key)?);
                output.push(':');
                write_canonical(value, output)?;
            }
            output.push('}');
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn recursively_sorts_objects_and_preserves_array_order() {
        let value = json!({"z":1,"a":{"y":2,"b":3},"list":[{"z":0,"a":1},2]});
        assert_eq!(
            canonical_json_bytes(&value).unwrap().as_slice(),
            br#"{"a":{"b":3,"y":2},"list":[{"a":1,"z":0},2],"z":1}"#
        );
    }
}
