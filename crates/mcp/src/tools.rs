use serde_json::{Map, Value, json};

pub(crate) fn definitions() -> Vec<Value> {
    let mut list = filters();
    list.insert(
        "limit".into(),
        number("Maximum sessions per page", 1, 100, 20),
    );
    list.insert("offset".into(), integer("Number of sessions to skip"));
    let mut query = filters();
    query.insert("query".into(), string("Words or a topic to find"));
    query.insert("limit".into(), number("Maximum hits", 1, 50, 10));
    let session_id = string("Session identifier from a search result or the session list");
    let read = json!({
        "session_id": session_id,
        "from_seq": integer("First transcript sequence to include"),
        "to_seq": integer("Last transcript sequence to include"),
        "around_seq": integer("Transcript sequence to center the read around"),
        "around_part_index": integer("Part of a manually split line to center around"),
        "context": number("Number of rows around a centered sequence", 0, 100, 10),
        "cursor": string("Continuation cursor from the same requested span")
    });
    vec![
        definition(
            "search_transcripts",
            "Search authorized transcripts. A speaker-name match is only a way to locate that speaker. Use read_transcript to verify any quotes.",
            Value::Object(query.clone()),
            &["query"],
        ),
        definition(
            "search_transcripts_semantic",
            "Find discussions related to a topic in authorized transcripts. The coverage field reports which recordings have current search indexes.",
            Value::Object(query),
            &["query"],
        ),
        definition(
            "read_transcript",
            "Read corrected rows and markers from a completed recording. To continue paging, send the same seq selection with next_cursor.",
            read,
            &["session_id"],
        ),
        definition(
            "list_sessions",
            "List recordings exposed to this local server, newest first.",
            Value::Object(list),
            &[],
        ),
        definition(
            "list_matters",
            "List exposed collections and count only recordings visible to this server.",
            json!({}),
            &[],
        ),
        definition(
            "get_meeting",
            "Read meeting details, speakers and the selected transcript revision for an authorized recording.",
            json!({"session_id": session_id}),
            &["session_id"],
        ),
        definition(
            "read_minutes",
            "Read only the minutes, decisions, actions, questions and slide text explicitly approved for sharing. Continue with the returned revision and next_offset.",
            json!({"session_id":session_id, "revision":string("Revision from the first page"),
              "offset":integer("First section index"), "limit":number("Maximum sections per page",1,10,10)}),
            &["session_id"],
        ),
        definition(
            "get_summary",
            "Read the newest generated summary for the current transcript and its model. User-edited notes can be shared through approved minutes.",
            json!({"session_id": session_id}),
            &["session_id"],
        ),
    ]
}

fn definition(name: &str, description: &str, properties: Value, required: &[&str]) -> Value {
    json!({
        "name": name,
        "description": description,
        "inputSchema": {
            "type": "object", "properties": properties,
            "required": required, "additionalProperties": false
        },
        "annotations": {
            "readOnlyHint": true, "destructiveHint": false,
            "idempotentHint": true, "openWorldHint": false
        }
    })
}

fn filters() -> Map<String, Value> {
    [
        ("matter_id", string("Collection identifier")),
        ("from_date", string("First date in yyyy-MM-dd format")),
        (
            "to_date",
            string("Last date in yyyy-MM-dd format, inclusive"),
        ),
        ("app", string("Meeting source, such as Teams")),
    ]
    .into_iter()
    .map(|(key, value)| (key.to_owned(), value))
    .collect()
}

fn string(description: &str) -> Value {
    json!({"type": "string", "description": description})
}

fn integer(description: &str) -> Value {
    json!({"type": "integer", "minimum": 0, "description": description})
}

fn number(description: &str, min: i32, max: i32, default: i32) -> Value {
    json!({
        "type": "integer", "minimum": min, "maximum": max,
        "default": default, "description": description
    })
}
