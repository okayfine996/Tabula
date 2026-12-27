use super::*;
use crate::ai::{Part, PartSource, Say};

fn tool() -> Tool {
    Tool {
        name: "list_tables".into(),
        description: "Lists tables".into(),
        arguments: json!({"type": "object"}),
    }
}

fn endpoint(provider: Provider) -> Result<Endpoint> {
    let address = match provider {
        Provider::ChatCompletions => "https://example.org/v1",
        Provider::Anthropic => "https://api.anthropic.com",
    };
    address.try_into()
}

/// Reads the events of a reply and returns the message for the next request.
fn read(provider: Provider, events: &[Value]) -> Result<(Vec<Call>, Original, Option<Finish>)> {
    let (mut reader, mut finish) = (Reader::new(provider), None);
    for event in events {
        finish = finish.or(reader.event(&event.to_string())?.finish);
    }
    let (calls, original) = reader.finish()?;
    Ok((calls, original, finish))
}

fn after(reply: (Vec<Call>, Original), note: Option<&str>) -> Result<Outbound> {
    let (calls, original) = reply;
    let result = |call: &Call| {
        let part = Part::new(PartSource::Step(call.name.clone()), "orders");
        (call.id.clone(), part)
    };
    let mut says = vec![
        Say::User(vec![Part::new(PartSource::Question, "why?")]),
        Say::Assistant {
            text: vec![Part::new(PartSource::History(2), "Looking")],
            calls: calls.clone(),
            original: Some(original),
        },
        Say::Results(calls.iter().map(result).collect()),
    ];
    says.extend(note.map(|note| Say::User(vec![Part::new(PartSource::Instruction, note)])));
    Ok(Outbound::converse("system".into(), vec![tool()], says)?)
}

fn chat(delta: Value, finish: Value) -> Value {
    json!({"choices": [{"delta": delta, "finish_reason": finish}]})
}

#[test]
fn test_should_put_a_chat_call_together_and_send_it_back_whole() -> Result<()> {
    let extra = json!({"google": {"thought_signature": "c2ln"}});
    let (calls, original, finish) = read(
        Provider::ChatCompletions,
        &[
            chat(json!({"reasoning_content": "hm"}), Value::Null),
            chat(json!({"content": "Looking"}), Value::Null),
            chat(
                json!({"tool_calls": [{"index": 0, "id": "a", "function": {"name": "list_tables", "arguments": ""}, "extra_content": extra}]}),
                Value::Null,
            ),
            chat(
                json!({"tool_calls": [{"index": 0, "function": {"arguments": "{\"filter\":"}}]}),
                Value::Null,
            ),
            chat(
                json!({"tool_calls": [{"index": 0, "function": {"arguments": "\"o\"}"}}]}),
                Value::Null,
            ),
            chat(json!({}), json!("tool_calls")),
        ],
    )?;
    assert_eq!(finish, Some(Finish::Complete));
    assert_eq!(calls[0].arguments, "{\"filter\":\"o\"}");
    let sent = body(
        &endpoint(Provider::ChatCompletions)?,
        "model",
        &after((calls, original), None)?,
    );
    assert_eq!(sent["tools"][0]["function"]["name"], "list_tables");
    assert_eq!(
        sent["messages"][2],
        json!({"role": "assistant", "content": "Looking", "reasoning_content": "hm", "tool_calls": [
            {"id": "a", "type": "function", "extra_content": extra,
             "function": {"name": "list_tables", "arguments": "{\"filter\":\"o\"}"}},
        ]})
    );
    assert_eq!(
        sent["messages"][3],
        json!({"role": "tool", "tool_call_id": "a", "content": "orders"})
    );
    Ok(())
}

#[test]
fn test_should_accept_the_ways_in_which_services_write_calls() -> Result<()> {
    let function = |name: &str, arguments: Value| json!({"name": name, "arguments": arguments});
    for (calls, expected) in [
        // Whole calls without a number or an id, and arguments that are an object.
        (
            json!([{"function": function("a", json!({"x": 1}))}, {"function": function("b", json!("{}"))}]),
            ["a {\"x\":1}", "b {}"],
        ),
        // Whole calls that all have the number 0.
        (
            json!([{"index": 0, "id": "1", "function": function("a", json!("{}"))}, {"index": 0, "id": "2", "function": function("b", json!("{}"))}]),
            ["a {}", "b {}"],
        ),
    ] {
        let (calls, ..) = read(
            Provider::ChatCompletions,
            &[chat(json!({"tool_calls": calls}), json!("stop"))],
        )?;
        let names = calls
            .iter()
            .map(|c| format!("{} {}", c.name, c.arguments))
            .collect::<Vec<_>>();
        assert_eq!(names, expected);
        assert_ne!(calls[0].id, calls[1].id);
    }
    Ok(())
}

#[test]
fn test_should_send_the_blocks_of_anthropic_back_unchanged() -> Result<()> {
    let start = |index: u64, block: Value| json!({"type": "content_block_start", "index": index, "content_block": block});
    let delta = |index: u64, delta: Value| json!({"type": "content_block_delta", "index": index, "delta": delta});
    let (calls, original, finish) = read(
        Provider::Anthropic,
        &[
            start(
                0,
                json!({"type": "thinking", "thinking": "", "signature": ""}),
            ),
            delta(0, json!({"type": "signature_delta", "signature": "c2ln"})),
            start(1, json!({"type": "redacted_thinking", "data": "x"})),
            start(2, json!({"type": "text", "text": ""})),
            start(
                3,
                json!({"type": "tool_use", "id": "t", "name": "list_tables", "input": {}}),
            ),
            delta(
                3,
                json!({"type": "input_json_delta", "partial_json": "{\"filter\":"}),
            ),
            delta(
                3,
                json!({"type": "input_json_delta", "partial_json": "\"o\"}"}),
            ),
            json!({"type": "message_delta", "delta": {"stop_reason": "tool_use"}}),
        ],
    )?;
    assert_eq!(finish, Some(Finish::Complete));
    let sent = body(
        &endpoint(Provider::Anthropic)?,
        "model",
        &after((calls, original), Some("Finish now"))?,
    );
    assert_eq!(sent["cache_control"], json!({"type": "ephemeral"}));
    assert_eq!(sent["tools"][0]["input_schema"], json!({"type": "object"}));
    assert_eq!(
        sent["messages"][1]["content"],
        json!([
            {"type": "thinking", "thinking": "", "signature": "c2ln"},
            {"type": "redacted_thinking", "data": "x"},
            {"type": "tool_use", "id": "t", "name": "list_tables", "input": {"filter": "o"}},
        ])
    );
    assert_eq!(
        sent["messages"][2],
        json!({"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": "t", "content": "orders"},
            {"type": "text", "text": "Finish now"},
        ]})
    );
    Ok(())
}

#[test]
fn test_should_send_broken_arguments_back_as_an_empty_object() -> Result<()> {
    let call =
        json!([{"id": "a", "function": {"name": "list_tables", "arguments": "{\"filter\""}}]);
    let events = [chat(json!({"tool_calls": call}), json!("tool_calls"))];
    let (calls, original, _) = read(Provider::ChatCompletions, &events)?;
    assert!(calls[0].object().is_none());
    let outbound = after((calls, original), None)?;
    let sent = body(&endpoint(Provider::ChatCompletions)?, "model", &outbound);
    let call = &sent["messages"][2]["tool_calls"][0]["function"];
    assert_eq!(call["arguments"], "{}");
    assert!(outbound.transcript().contains("list_tables {}"));
    Ok(())
}

#[test]
fn test_should_refuse_calls_that_cannot_be_sent_back() {
    for name in ["", "a b", &"x".repeat(MAX_TOOL_NAME + 1)] {
        let call = json!([{"id": "a", "function": {"name": name, "arguments": "{}"}}]);
        let events = [chat(json!({"tool_calls": call}), json!("tool_calls"))];
        assert!(read(Provider::ChatCompletions, &events).is_err(), "{name}");
    }
    let many = vec![json!({"function": {"name": "a", "arguments": "{}"}}); MAX_CALLS + 1];
    let events = [chat(json!({"tool_calls": many}), Value::Null)];
    assert!(read(Provider::ChatCompletions, &events).is_err());
}

#[test]
fn test_should_send_pictures_before_the_text() -> Result<()> {
    let bytes = crate::ai::picture::testing::png(2, 1, "");
    let picture = std::sync::Arc::new(Picture::new("a.png".into(), &bytes)?);
    let data = encoded(&picture);
    let parts = vec![Part::picture(picture), Part::new(PartSource::Question, "?")];
    let outbound = Outbound::converse("system".into(), vec![], vec![Say::User(parts)])?;
    let send = |provider| anyhow::Ok(body(&endpoint(provider)?, "model", &outbound));

    let chat = send(Provider::ChatCompletions)?;
    let content = &chat["messages"][1]["content"];
    let url = format!("data:image/png;base64,{data}");
    assert_eq!(
        content[0],
        json!({"type": "image_url", "image_url": {"url": url}})
    );
    assert_eq!(content[1]["type"], "text");

    let anthropic = send(Provider::Anthropic)?;
    let content = &anthropic["messages"][0]["content"];
    let source = json!({"type": "base64", "media_type": "image/png", "data": data});
    assert_eq!(content[0], json!({"type": "image", "source": source}));
    assert_eq!(content[1]["type"], "text");
    Ok(())
}
