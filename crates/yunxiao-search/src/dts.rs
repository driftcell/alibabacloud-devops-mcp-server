use serde_json::Value;
use yunxiao_upstream::ToolMeta;

pub fn declaration(tool: &ToolMeta) -> String {
    format!("declare const tools: {{\n{}\n}};\n", declaration_body(tool))
}

pub fn declaration_body(tool: &ToolMeta) -> String {
    let args = ts_type(&tool.input_schema, 0);
    let optional = optional_args(&tool.input_schema);
    let description = sanitize_comment(&tool.description);
    format!("  /** {description} */\n  {:?}(args{optional}: {args}): Promise<unknown>;", tool.name)
}

fn optional_args(schema: &Value) -> &'static str {
    if schema
        .get("properties")
        .and_then(Value::as_object)
        .is_some_and(|properties| properties.is_empty())
    {
        "?"
    } else {
        ""
    }
}

fn ts_type(schema: &Value, depth: usize) -> String {
    if depth > 32 {
        return "unknown".into();
    }
    match schema {
        Value::Bool(true) => "unknown".into(),
        Value::Bool(false) => "never".into(),
        Value::Object(object) => {
            if object.contains_key("$ref")
                || object.contains_key("$dynamicRef")
                || object.contains_key("$recursiveRef")
            {
                return "unknown".into();
            }
            if let Some(variants) = object.get("anyOf").or_else(|| object.get("oneOf")) {
                return union(variants, depth);
            }
            if let Some(variants) = object.get("allOf").and_then(Value::as_array) {
                return variants
                    .iter()
                    .map(|variant| ts_type(variant, depth + 1))
                    .collect::<Vec<_>>()
                    .join(" & ");
            }
            if let Some(values) = object.get("enum").and_then(Value::as_array) {
                return literal_union(values);
            }
            if let Some(value) = object.get("const") {
                return literal(value).unwrap_or_else(|| "unknown".into());
            }
            match object.get("type") {
                Some(Value::String(kind)) => type_name(kind, object, depth),
                Some(Value::Array(kinds)) => {
                    let types = kinds
                        .iter()
                        .filter_map(Value::as_str)
                        .map(|kind| type_name(kind, object, depth))
                        .collect::<Vec<_>>();
                    if types.is_empty() { "never".into() } else { types.join(" | ") }
                }
                _ => "unknown".into(),
            }
        }
        _ => "unknown".into(),
    }
}

fn type_name(kind: &str, schema: &serde_json::Map<String, Value>, depth: usize) -> String {
    match kind {
        "string" => "string".into(),
        "number" | "integer" => "number".into(),
        "boolean" => "boolean".into(),
        "null" => "null".into(),
        "array" => {
            let items = schema
                .get("items")
                .map_or_else(|| "unknown".into(), |items| ts_type(items, depth + 1));
            format!("Array<{items}>")
        }
        "object" => object_type(schema, depth),
        _ => "unknown".into(),
    }
}

fn object_type(schema: &serde_json::Map<String, Value>, depth: usize) -> String {
    let properties = schema.get("properties").and_then(Value::as_object);
    let required = schema
        .get("required")
        .and_then(Value::as_array)
        .map(|required| required.iter().filter_map(Value::as_str).collect::<Vec<_>>())
        .unwrap_or_default();
    let additional = schema.get("additionalProperties");
    if additional == Some(&Value::Bool(false))
        && properties.is_some_and(|properties| properties.is_empty())
    {
        return "Record<string, never>".into();
    }
    if properties.is_none() {
        return match additional {
            Some(Value::Object(schema)) => {
                format!("Record<string, {}>", ts_type(&Value::Object(schema.clone()), depth + 1))
            }
            Some(Value::Bool(false)) => "Record<string, never>".into(),
            _ => "Record<string, unknown>".into(),
        };
    }

    let properties = properties.expect("checked above");
    let indentation = "  ".repeat(depth + 2);
    let closing_indentation = "  ".repeat(depth + 1);
    let mut output = String::from("{\n");
    for (name, property) in properties {
        let optional = if required.contains(&name.as_str()) { "" } else { "?" };
        let key = if is_identifier(name) { name.clone() } else { format!("{name:?}") };
        if let Some(property) = property.as_object() {
            output.push_str(&property_jsdoc(property, &indentation));
        }
        output.push_str(&format!(
            "{indentation}{key}{optional}: {};\n",
            ts_type(property, depth + 1)
        ));
    }
    match additional {
        Some(Value::Bool(false)) => {}
        Some(Value::Object(schema)) => {
            output.push_str(&format!(
                "{indentation}[key: string]: {};\n",
                ts_type(&Value::Object(schema.clone()), depth + 1)
            ));
        }
        _ => output.push_str(&format!("{indentation}[key: string]: unknown;\n")),
    }
    output.push_str(&format!("{closing_indentation}}}"));
    output
}

fn union(variants: &Value, depth: usize) -> String {
    let Some(variants) = variants.as_array() else {
        return "unknown".into();
    };
    let types = variants
        .iter()
        .map(|variant| ts_type(variant, depth + 1))
        .filter(|kind| kind != "never")
        .collect::<Vec<_>>();
    if types.is_empty() {
        "never".into()
    } else if types.iter().any(|kind| kind == "unknown") {
        "unknown".into()
    } else {
        types.join(" | ")
    }
}

fn literal_union(values: &[Value]) -> String {
    if values.is_empty() {
        return "never".into();
    }
    values
        .iter()
        .map(|value| literal(value).unwrap_or_else(|| "unknown".into()))
        .collect::<Vec<_>>()
        .join(" | ")
}

fn literal(value: &Value) -> Option<String> {
    match value {
        Value::String(value) => Some(format!("{value:?}")),
        Value::Number(value) => Some(value.to_string()),
        Value::Bool(value) => Some(value.to_string()),
        Value::Null => Some("null".into()),
        _ => None,
    }
}

fn property_jsdoc(property: &serde_json::Map<String, Value>, indentation: &str) -> String {
    const MAX_DESCRIPTION_CHARS: usize = 240;

    let description = property
        .get("description")
        .and_then(Value::as_str)
        .map(sanitize_comment)
        .map(|description| {
            if description.chars().count() > MAX_DESCRIPTION_CHARS {
                format!("{}…", description.chars().take(MAX_DESCRIPTION_CHARS).collect::<String>())
            } else {
                description
            }
        });
    let default = property.get("default").map(Value::to_string);
    if description.is_none() && default.is_none() {
        return String::new();
    }
    if default.is_none()
        && let Some(description) = description
    {
        return format!("{indentation}/** {description} */\n");
    }

    let mut output = format!("{indentation}/**\n");
    if let Some(description) = description {
        output.push_str(&format!("{indentation} * {description}\n"));
    }
    if let Some(default) = default {
        output.push_str(&format!("{indentation} * @default {default}\n"));
    }
    output.push_str(&format!("{indentation} */\n"));
    output
}

fn is_identifier(value: &str) -> bool {
    let mut chars = value.chars();
    chars.next().is_some_and(|first| first.is_ascii_alphabetic() || matches!(first, '_' | '$'))
        && chars
            .all(|character| character.is_ascii_alphanumeric() || matches!(character, '_' | '$'))
}

fn sanitize_comment(value: &str) -> String {
    value.replace("*/", "*\\/").split_whitespace().collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    #[test]
    fn generates_nullable_and_optional_properties() {
        let tool = ToolMeta {
            name: "get_work_item".into(),
            description: "Get item".into(),
            input_schema: json!({
                "type": "object",
                "properties": {
                    "id": {"type": "string", "description": "Work item ID"},
                    "include": {"type": ["boolean", "null"], "description": "Include details", "default": true}
                },
                "required": ["id"],
                "additionalProperties": false
            }),
        };
        let declaration = declaration(&tool);
        assert!(declaration.contains("\"get_work_item\"(args"));
        assert!(declaration.contains("id: string"));
        assert!(declaration.contains("include?: boolean | null"));
        assert!(declaration.contains("Promise<unknown>"));
        assert!(declaration.contains("/** Work item ID */"));
        assert!(declaration.contains("* Include details"));
        assert!(declaration.contains("* @default true"));

        let body = declaration_body(&tool);
        assert!(!body.contains("declare const tools"));
        assert!(body.contains("\"get_work_item\"(args"));
    }

    #[test]
    fn empty_object_is_not_an_unsafe_empty_ts_type() {
        let tool = ToolMeta {
            name: "ping".into(),
            description: String::new(),
            input_schema: json!({"type": "object", "properties": {}, "additionalProperties": false}),
        };
        assert!(declaration(&tool).contains("args?: Record<string, never>"));
    }
}
