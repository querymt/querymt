// schemars helper functions
// ============================================================================

/// Schema for the `system` field: accepts a plain string or an array of
/// inline strings / `{ file = "..." }` objects.
pub fn schema_for_system_parts(generator: &mut schemars::SchemaGenerator) -> schemars::Schema {
    let cache = generator.subschema_for::<querymt::chat::CacheHint>();
    let part = serde_json::json!({"oneOf": [
        {"type": "string"},
        {"type": "object", "required": ["text"], "properties": {
            "text": {"type": "string"}, "cache": cache
        }, "additionalProperties": false},
        {"type": "object", "required": ["file"], "properties": {
            "file": {"type": "string"}, "cache": cache
        }, "additionalProperties": false}
    ]});
    serde_json::from_value(serde_json::json!({"oneOf": [
        {"type": "string"}, {"type": "array", "items": part}
    ]}))
    .expect("system schema is valid JSON Schema")
}

/// Schema for `vars`: a table from variable name to a literal string or a
/// one-source table (`env` with optional `default`, `file`, or `command` with
/// optional `timeout_sec`).
pub fn schema_for_vars(_gen: &mut schemars::SchemaGenerator) -> schemars::Schema {
    serde_json::from_value(serde_json::json!({
        "type": "object",
        "description": "Template variables read in system prompts as `{{ vars.<name> }}`. Each value is a literal string or a table with exactly one of `env`, `file`, `command`.",
        "propertyNames": {"pattern": "^[A-Za-z_][A-Za-z0-9_]{0,63}$"},
        "additionalProperties": {"oneOf": [
            {"type": "string", "description": "Literal text."},
            {"type": "object", "required": ["env"], "properties": {
                "env": {"type": "string"}, "default": {"type": "string"}
            }, "additionalProperties": false},
            {"type": "object", "required": ["file"], "properties": {
                "file": {"type": "string"}
            }, "additionalProperties": false},
            {"type": "object", "required": ["command"], "properties": {
                "command": {"type": "string"},
                "timeout_sec": {"type": "integer", "minimum": 1, "maximum": 60, "default": 5}
            }, "additionalProperties": false}
        ]}
    }))
    .expect("vars schema is valid JSON Schema")
}

/// Schema for an open-ended JSON object (used for `MiddlewareEntry.config`).
pub fn schema_for_value(_gen: &mut schemars::SchemaGenerator) -> schemars::Schema {
    serde_json::from_value(serde_json::json!({
        "type": "object",
        "description": "Middleware-specific configuration fields. Valid keys depend on the `type`.",
        "additionalProperties": true
    }))
    .expect("value schema is valid JSON Schema")
}
