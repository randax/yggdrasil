//! The shipped Verb catalog and its generated tool input schemas.

use schemars::JsonSchema;
use serde::Serialize;
use serde_json::Value;

use crate::{
    Direction, HistoryRequest, MAX_HISTORY_LIMIT, MAX_NEIGHBORS_DEPTH, MAX_NEIGHBORS_LIMIT,
    MAX_SEARCH_LIMIT, MIN_NEIGHBORS_DEPTH, MIN_PAGE_LIMIT, NeighborsRequest, NodeRequest,
    SEARCH_MODE_VALUES, SearchRequest,
};

/// One shipped Verb's public tool metadata. The schema is derived from
/// the same request type REST deserializes and CLI serializes, so the
/// transports cannot maintain separate tool inventories.
pub struct VerbTool {
    pub verb: Verb,
    pub name: &'static str,
    pub description: &'static str,
}

#[derive(Clone, Copy, Debug, Hash, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Verb {
    Node,
    Neighbors,
    Search,
    History,
}

impl Verb {
    pub const ALL: [Self; 4] = [Self::Node, Self::Neighbors, Self::Search, Self::History];

    /// The stable Prometheus label for this Verb.
    pub fn label(self) -> &'static str {
        self.tool().name
    }

    pub fn tool(self) -> &'static VerbTool {
        VERB_TOOLS
            .iter()
            .find(|tool| tool.verb == self)
            .expect("every Verb enum variant has tool metadata")
    }
}

pub fn verb_tool(name: &str) -> Option<&'static VerbTool> {
    VERB_TOOLS.iter().find(|tool| tool.name == name)
}

impl VerbTool {
    pub fn input_schema(&self) -> Value {
        match self.verb {
            Verb::Node => closed_schema::<NodeRequest>(),
            Verb::Neighbors => {
                let mut schema = closed_schema::<NeighborsRequest>();
                enum_property(&mut schema, "direction", Direction::WIRE_VALUES);
                bounded_property(
                    &mut schema,
                    "depth",
                    MIN_NEIGHBORS_DEPTH,
                    MAX_NEIGHBORS_DEPTH,
                );
                bounded_property(&mut schema, "limit", MIN_PAGE_LIMIT, MAX_NEIGHBORS_LIMIT);
                require_query_or_cursor(&mut schema, "id");
                schema
            }
            Verb::Search => {
                let mut schema = closed_schema::<SearchRequest>();
                enum_property(&mut schema, "mode", SEARCH_MODE_VALUES);
                bounded_property(&mut schema, "limit", MIN_PAGE_LIMIT, MAX_SEARCH_LIMIT);
                require_query_or_cursor(&mut schema, "query");
                schema
            }
            Verb::History => {
                let mut schema = closed_schema::<HistoryRequest>();
                bounded_property(&mut schema, "limit", MIN_PAGE_LIMIT, MAX_HISTORY_LIMIT);
                require_query_or_cursor(&mut schema, "id");
                schema
            }
        }
    }
}

fn schema<T: JsonSchema>() -> Value {
    match serde_json::to_value(schemars::schema_for!(T)) {
        Ok(Value::Object(mut object)) => {
            object.remove("$schema");
            object.remove("title");
            Value::Object(object)
        }
        Ok(value) => value,
        Err(_) => serde_json::json!({
            "type": "object",
            "additionalProperties": false,
            "description": "Schema generation failed"
        }),
    }
}

fn closed_schema<T: JsonSchema>() -> Value {
    let mut schema = schema::<T>();
    if let Some(object) = schema.as_object_mut() {
        object.insert("additionalProperties".to_string(), serde_json::json!(false));
    }
    schema
}

fn property_schema_mut<'a>(schema: &'a mut Value, property: &str) -> Option<&'a mut Value> {
    schema
        .get_mut("properties")
        .and_then(Value::as_object_mut)
        .and_then(|properties| properties.get_mut(property))
}

fn enum_property(schema: &mut Value, property: &str, values: &[&str]) {
    if let Some(property) = property_schema_mut(schema, property) {
        property["enum"] = serde_json::json!(values);
    }
}

fn bounded_property<T: Serialize>(schema: &mut Value, property: &str, minimum: T, maximum: T) {
    if let Some(property) = property_schema_mut(schema, property) {
        property["minimum"] = serde_json::json!(minimum);
        property["maximum"] = serde_json::json!(maximum);
    }
}

fn require_query_or_cursor(schema: &mut Value, field: &str) {
    insert_any_of(
        schema,
        serde_json::json!([{"required": [field]}, {"required": ["cursor"]}]),
    );
}

fn insert_any_of(schema: &mut Value, value: Value) {
    if let Some(object) = schema.as_object_mut() {
        object.insert("anyOf".to_string(), value);
    }
}

/// The shipped Verb catalog. MCP tool listing and calling both resolve
/// through this catalog, and each tool schema is generated from the
/// shared request type for that Verb.
pub const VERB_TOOLS: &[VerbTool] = &[
    VerbTool {
        verb: Verb::Node,
        name: "node",
        description: "Return one Knowledge Graph node with inbound and outbound edge summaries.",
    },
    VerbTool {
        verb: Verb::Neighbors,
        name: "neighbors",
        description: "Return a node's neighboring subgraph with edge details and pagination.",
    },
    VerbTool {
        verb: Verb::Search,
        name: "search",
        description: "Search indexed repos for symbols, files, and docs with ranked node ids.",
    },
    VerbTool {
        verb: Verb::History,
        name: "history",
        description: "Return commits touching a file node or a symbol's defining file.",
    },
];

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn verb_tool_schemas_preserve_wire_constraints() {
        let node = Verb::Node.tool().input_schema();
        assert_eq!(node.get("$schema"), None);
        assert_eq!(node.get("title"), None);
        assert_eq!(node["additionalProperties"], json!(false));
        assert_eq!(node["properties"]["id"]["type"], "string");
        assert!(
            node["required"]
                .as_array()
                .expect("node required list")
                .contains(&json!("id")),
            "node id remains required: {node}"
        );

        let neighbors = Verb::Neighbors.tool().input_schema();
        assert_eq!(neighbors.get("$schema"), None);
        assert_eq!(neighbors.get("title"), None);
        assert_eq!(neighbors["additionalProperties"], json!(false));
        assert_eq!(
            neighbors["properties"]["direction"]["enum"],
            json!(Direction::WIRE_VALUES)
        );
        assert_eq!(
            neighbors["properties"]["depth"]["minimum"],
            json!(MIN_NEIGHBORS_DEPTH)
        );
        assert_eq!(
            neighbors["properties"]["depth"]["maximum"],
            json!(MAX_NEIGHBORS_DEPTH)
        );
        assert_eq!(
            neighbors["properties"]["limit"]["minimum"],
            json!(MIN_PAGE_LIMIT)
        );
        assert_eq!(
            neighbors["properties"]["limit"]["maximum"],
            json!(MAX_NEIGHBORS_LIMIT)
        );

        let search = Verb::Search.tool().input_schema();
        assert_eq!(search.get("$schema"), None);
        assert_eq!(search.get("title"), None);
        assert_eq!(search["additionalProperties"], json!(false));
        assert_eq!(
            search["properties"]["mode"]["enum"],
            json!(SEARCH_MODE_VALUES)
        );
        assert_eq!(
            search["properties"]["limit"]["minimum"],
            json!(MIN_PAGE_LIMIT)
        );
        assert_eq!(
            search["properties"]["limit"]["maximum"],
            json!(MAX_SEARCH_LIMIT)
        );
        assert!(
            search["anyOf"]
                .as_array()
                .expect("search anyOf")
                .iter()
                .any(|shape| shape["required"] == json!(["query"])),
            "fresh search still requires query: {search}"
        );
        assert!(
            search["anyOf"]
                .as_array()
                .expect("search anyOf")
                .iter()
                .any(|shape| shape["required"] == json!(["cursor"])),
            "resume search still allows cursor-only calls: {search}"
        );

        let history = Verb::History.tool().input_schema();
        assert_eq!(history.get("$schema"), None);
        assert_eq!(history.get("title"), None);
        assert_eq!(history["additionalProperties"], json!(false));
        assert_eq!(
            history["properties"]["limit"]["minimum"],
            json!(MIN_PAGE_LIMIT)
        );
        assert_eq!(
            history["properties"]["limit"]["maximum"],
            json!(MAX_HISTORY_LIMIT)
        );
    }

    #[test]
    fn node_address_schema_documents_exact_matching_and_bounded_ambiguity() {
        for verb in [Verb::Node, Verb::Neighbors, Verb::History] {
            let schema = verb.tool().input_schema();
            let description = schema["properties"]["id"]["description"]
                .as_str()
                .expect("node-address id has a description");
            assert!(
                description.contains("byte-for-byte")
                    && description.contains("case-sensitively")
                    && description.contains("too many declarations")
                    && description.contains("un-addressable"),
                "{} id docs are honest: {description}",
                verb.label()
            );
        }
    }
}
