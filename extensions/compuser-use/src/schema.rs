//! Machine-readable request shapes. Runtime validation also checks budgets.
use crate::*;
use serde_json::{Value, json};

pub fn input_schema(tool: Tool) -> Value {
    let mut schema = match tool {
        Tool::Session => serde_json::to_value(schemars::schema_for!(SessionRequest)),
        Tool::Observe => serde_json::to_value(schemars::schema_for!(ObserveRequest)),
        Tool::Execute => serde_json::to_value(schemars::schema_for!(ExecuteRequest)),
    }
    .expect("schema serialization contains only JSON values");
    schema["x-schema-version"] = json!(SCHEMA_VERSION);
    if tool == Tool::Execute {
        schema["properties"]["actions"]["minItems"] = json!(1);
        schema["properties"]["actions"]["maxItems"] = json!(MAX_ACTIONS);
        schema["properties"]["deadline_ms"]["minimum"] = json!(1);
        schema["properties"]["deadline_ms"]["maximum"] = json!(MAX_DEADLINE_MS);
        let actions = schema
            .pointer_mut("/$defs/Action/oneOf")
            .and_then(Value::as_array_mut)
            .expect("the discriminated Action schema has oneOf variants");
        for action in actions {
            if action["properties"]["type"]["const"] == "click" {
                action["oneOf"] = json!([
                    {"required":["element"],"properties":{"element":{"$ref":"#/$defs/Element"},"point":{"type":"null"}}},
                    {"required":["point"],"properties":{"point":{"$ref":"#/$defs/Point"},"element":{"type":"null"}}}
                ]);
            }
        }
    }
    schema
}
