//! The shape a session's answer is checked against, and the subset of JSON Schema this host
//! checks: `type`, `required`, `properties`, `items`, `enum`, `additionalProperties`, and `$ref`
//! to a definition in the same document. `description` is carried as documentation.
//!
//! An unknown keyword is a refusal, not a skip. A schema written for a fuller validator — one that
//! relies on `anyOf` or `pattern` to say what it really means — must not read as checked here while
//! the part that mattered went unenforced. The same rule the manifest follows for an unknown grant
//! key: what the host does not know, it does not allow.

use serde_json::{Map, Value};

/// The keywords this checker walks. Anything else refuses the schema.
const KNOWN: &[&str] = &[
    "type",
    "required",
    "properties",
    "items",
    "enum",
    "additionalProperties",
    "description",
];

/// How many `$ref` hops one node may take before it is called a cycle.
const REF_MAX: u32 = 8;

/// Whether `answer` is what `schema` describes. The message names the path, so a guest that got a
/// wrong answer can be told which part was wrong without the schema being printed whole.
pub fn check(answer: &Value, schema: &Value) -> Result<(), String> {
    at(answer, schema, schema, "the answer")
}

/// Check `value` where `schema` says it must be, with `root` available for a `$ref`.
fn at(value: &Value, root: &Value, schema: &Value, what: &str) -> Result<(), String> {
    let schema = follow(root, schema).map_err(|why| format!("{what}: {why}"))?;
    let schema = schema
        .as_object()
        .ok_or_else(|| format!("{what}: the schema is an object, not {}", kind(schema)))?;
    for key in schema.keys() {
        if !KNOWN.contains(&key.as_str()) {
            return Err(format!(
                "{what}: `{key}` is not a keyword this host checks ({} are)",
                KNOWN.join(", ")
            ));
        }
    }

    // `type` is a name or a list of them, the way JSON Schema writes it.
    if let Some(types) = schema.get("type") {
        let names: Vec<&str> = match types {
            Value::String(one) => vec![one.as_str()],
            Value::Array(many) => many.iter().map(|t| t.as_str().unwrap_or("")).collect(),
            other => {
                return Err(format!(
                    "{what}: `type` is a name or a list of names, not {}",
                    kind(other)
                ));
            }
        };
        if !names.iter().any(|t| is_type(value, t)) {
            return Err(format!(
                "{what} is {}, not {}",
                kind(value),
                names.join(" or ")
            ));
        }
    }

    if let Some(allowed) = schema.get("enum") {
        let options = allowed
            .as_array()
            .ok_or_else(|| format!("{what}: `enum` is a list, not {}", kind(allowed)))?;
        if !options.contains(value) {
            return Err(format!(
                "{what} is {}, which is not one of the {} values the schema allows",
                kind(value),
                options.len()
            ));
        }
    }

    let declared = properties(value, schema, root, what)?;

    if let Some(required) = schema.get("required") {
        let names = required.as_array().ok_or_else(|| {
            format!(
                "{what}: `required` is a list of names, not {}",
                kind(required)
            )
        })?;
        let here = value
            .as_object()
            .ok_or_else(|| format!("{what}: `required` needs an object, not {}", kind(value)))?;
        for name in names {
            let name = name.as_str().unwrap_or("");
            if !here.contains_key(name) {
                return Err(format!("{what}.{name} is required and missing"));
            }
        }
    }

    if let Some(items) = schema.get("items") {
        let list = value
            .as_array()
            .ok_or_else(|| format!("{what}: `items` needs an array, not {}", kind(value)))?;
        // Each element through the same walk, so a `$ref` in `items` resolves like one in
        // `properties`. A tuple form (`items` as a list of schemas) is not an object and refuses.
        for (n, child) in list.iter().enumerate() {
            at(child, root, items, &format!("{what}[{n}]"))?;
        }
    }

    if let Some(extra) = schema.get("additionalProperties") {
        let Some(here) = value.as_object() else {
            return Ok(());
        };
        for (key, child) in here {
            if declared.is_some_and(|props| props.contains_key(key)) {
                continue;
            }
            let what = format!("{what}.{key}");
            match extra {
                Value::Bool(true) => {}
                Value::Bool(false) => {
                    return Err(format!(
                        "{what} is not in the schema, which allows no other property"
                    ));
                }
                other => at(child, root, other, &what)?,
            }
        }
    }

    Ok(())
}

/// Each declared property of an object, checked. Returns the declarations, which
/// `additionalProperties` needs to know what was already said.
fn properties<'a>(
    value: &Value,
    schema: &'a Map<String, Value>,
    root: &Value,
    what: &str,
) -> Result<Option<&'a Map<String, Value>>, String> {
    let Some(props) = schema.get("properties") else {
        return Ok(None);
    };
    let props = props
        .as_object()
        .ok_or_else(|| format!("{what}: `properties` is an object, not {}", kind(props)))?;
    let Some(here) = value.as_object() else {
        // `type` catches this in a schema that says so; a schema that only says `properties`
        // still means an object, and says it here.
        return Err(format!("{what} is {}, not an object", kind(value)));
    };
    for (key, sub) in props {
        if let Some(child) = here.get(key) {
            at(child, root, sub, &format!("{what}.{key}"))?;
        }
    }
    Ok(Some(props))
}

/// `{"$ref": "#/$defs/name"}` is the schema written there, in this same document. Only a pointer
/// into this document resolves: a `$ref` to another file would mean fetching, and this host does
/// not fetch inside a check.
fn follow<'a>(root: &'a Value, schema: &'a Value) -> Result<&'a Value, String> {
    let mut here = schema;
    for hop in 0..REF_MAX {
        let Some(ptr) = here.get("$ref") else {
            return Ok(here);
        };
        let ptr = ptr.as_str().ok_or("`$ref` is a string")?;
        let next =
            pointer(root, ptr).ok_or(format!("`$ref` `{ptr}` names nothing in this schema"))?;
        here = next;
        if hop + 1 == REF_MAX {
            return Err(format!("`$ref` chains past {REF_MAX} hops"));
        }
    }
    Ok(here)
}

/// A JSON Pointer that starts at this document: `#`, `#/$defs/review`, `#/properties/verdict`.
fn pointer<'a>(root: &'a Value, ptr: &str) -> Option<&'a Value> {
    let rest = ptr.strip_prefix('#')?;
    let mut node = root;
    for seg in rest.split('/').skip(1) {
        let seg = seg.replace("~1", "/").replace("~0", "~");
        node = match node {
            Value::Object(map) => map.get(&seg)?,
            Value::Array(list) => list.get(seg.parse::<usize>().ok()?)?,
            _ => return None,
        };
    }
    Some(node)
}

/// Whether `value` is of the JSON Schema type `name`.
fn is_type(value: &Value, name: &str) -> bool {
    match name {
        "object" => value.is_object(),
        "array" => value.is_array(),
        "string" => value.is_string(),
        "boolean" => value.is_boolean(),
        "null" => value.is_null(),
        "number" => value.is_number(),
        // JSON Schema's integer includes a number written without a fraction.
        "integer" => {
            value.is_i64() || value.is_u64() || value.as_f64().is_some_and(|n| n.fract() == 0.0)
        }
        // An unknown name here is a typo in a schema, and a typo that always passes is the worst
        // kind: it reads as checked.
        _ => false,
    }
}

/// What to call a value in a sentence about it being the wrong thing.
fn kind(value: &Value) -> &'static str {
    match value {
        Value::Null => "null",
        Value::Bool(_) => "a boolean",
        Value::Number(_) => "a number",
        Value::String(_) => "a string",
        Value::Array(_) => "an array",
        Value::Object(_) => "an object",
    }
}
