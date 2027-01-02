use anyhow::Context;
use serde_json::{Value, json};
use tokio::sync::oneshot;

use super::{
    super::{
        endpoint::Provider,
        outbound::{Part, PartSource, Role},
        testing::{Received, Step, answer, finish, head, reply, serve, text},
    },
    *,
};
use crate::ai::{Effort, GenerationMode, OutputLimit, Temperature, wire::ANTHROPIC_MAX_TOKENS};

const CHAT: &str = include_str!("../testdata/chat.sse");
const ANTHROPIC: &str = include_str!("../testdata/anthropic.sse");
const ANSWER: &str = "按客户汇总 orders";

fn outbound() -> Result<Outbound> {
    let history = Part::new(PartSource::History(1), "earlier");
    let question = Part::new(PartSource::Question, "why?");
    Ok(Outbound::check(
        "system".into(),
        vec![
            (Role::User, vec![history.clone()]),
            (Role::Assistant, vec![history]),
            (Role::User, vec![question]),
        ],
    )?)
}

fn service(address: &str, key: Option<&str>) -> Result<Service> {
    let key = key.map(|key| Zeroizing::new(key.to_owned()));
    Service::new(address.try_into()?, "model".try_into()?, key)
}

/// Runs a request against `service` and returns its text, the number of signs of life and the end.
async fn run(
    limits: Limits,
    service: &Service,
    stop: &CancellationToken,
) -> (String, usize, Result<Finish>) {
    let (events, mut received) = mpsc::channel(1);
    let outbound = outbound().unwrap();
    let collect = async {
        let (mut text, mut active) = (String::new(), 0);
        while let Some(event) = received.recv().await {
            match event {
                Event::Text(piece) => text.push_str(&piece),
                Event::Active | Event::Thought(_) => active += 1,
            }
        }
        (text, active)
    };
    let (end, (text, active)) = tokio::join!(
        converse_within(limits, service, &outbound, events, stop),
        collect
    );
    (text, active, end.map(|reply| reply.finish))
}

const LIMITS: Limits = Limits {
    idle: Duration::from_secs(5),
    total: Duration::from_secs(10),
};

async fn play(script: Vec<Step>) -> Result<(String, Result<Finish>, Received)> {
    let (address, server) = serve(vec![script]).await?;
    let service = service(&address, Some("test-key"))?;
    let (text, _, end) = run(LIMITS, &service, &CancellationToken::new()).await;
    let mut received = server.await??;
    Ok((text, end, received.remove(0)))
}

fn sent(text: &str) -> Vec<Step> {
    vec![head("200 OK"), Step::Send(text.as_bytes().to_vec())]
}

/// Reads a whole sample without a connection.
fn parse(provider: Provider, sample: &str) -> Result<(String, Option<Finish>)> {
    let (mut text, mut reader) = (String::new(), Reader::new(provider));
    for data in Decoder::default()
        .push(sample.as_bytes())
        .map_err(|_| anyhow!("too large"))?
    {
        let piece = reader.event(&data)?;
        text.push_str(&piece.text.unwrap_or_default());
        if piece.finish.is_some() {
            return Ok((text, piece.finish));
        }
    }
    Ok((text, None))
}

#[tokio::test]
async fn test_should_send_what_was_checked_and_read_the_events() -> Result<()> {
    let (text, end, received) = play(sent(CHAT)).await?;
    assert_eq!((text.as_str(), end?), (ANSWER, Finish::Complete));
    assert_eq!(received.line, "POST /v1/chat/completions");
    assert!(
        received
            .headers
            .contains(&("authorization".into(), "Bearer test-key".into()))
    );
    assert_eq!(
        received.body,
        json!({"model": "model", "stream": true, "messages": [
            {"role": "system", "content": "system"},
            {"role": "user", "content": "earlier"},
            {"role": "assistant", "content": "earlier"},
            {"role": "user", "content": "why?"},
        ], "stream_options": {"include_usage": true}})
    );
    Ok(())
}

#[test]
fn test_should_write_the_anthropic_format() -> Result<()> {
    let service = service("https://api.anthropic.com", Some(" test-key "))?;
    let request = request(&service, &outbound()?)?.build()?;
    assert_eq!(request.url().path(), "/v1/messages");
    assert_eq!(request.headers()["x-api-key"], "test-key");
    assert_eq!(request.headers()["anthropic-version"], ANTHROPIC_VERSION);
    let body = request.body().and_then(reqwest::Body::as_bytes);
    let body: Value = serde_json::from_slice(body.context("no body")?)?;
    assert_eq!(body["system"], "system");
    assert_eq!(body["stream"], true);
    assert_eq!(body["max_tokens"], ANTHROPIC_MAX_TOKENS);
    assert_eq!(
        body["messages"],
        json!([
            {"role": "user", "content": "earlier"},
            {"role": "assistant", "content": "earlier"},
            {"role": "user", "content": "why?"},
        ])
    );
    assert!(!format!("{service:?}").contains("test-key"));
    Ok(())
}

#[test]
fn test_should_be_complete_only_after_the_end_was_read() -> Result<()> {
    for (provider, sample) in [
        (Provider::ChatCompletions, CHAT),
        (Provider::Anthropic, ANTHROPIC),
    ] {
        let sample = if provider == Provider::Anthropic {
            // The answer is the second block, so a separator comes first.
            sample.replace("\"index\":1", "\"index\":0")
        } else {
            sample.to_owned()
        };
        assert_eq!(
            parse(provider, &sample)?,
            (ANSWER.to_owned(), Some(Finish::Complete))
        );
        let end = sample
            .find("\"end_turn\"")
            .or(sample.find("\"stop\""))
            .context("no end")?;
        for (at, _) in sample.match_indices("\n\n").filter(|(at, _)| *at < end) {
            let part = sample.get(..at + 2).context("part")?;
            assert_eq!(parse(provider, part)?.1, None, "cut at {at}");
        }
    }
    Ok(())
}

#[test]
fn test_should_tell_why_a_reply_ended() -> Result<()> {
    let unknown = Finish::Interrupted("服务没有说明结束原因".into());
    for (reason, expected) in [
        ("length", Finish::Limit),
        ("content_filter", Finish::Refused),
        ("tool_calls", unknown.clone()),
    ] {
        let sample = CHAT.replace("\"stop\"", &format!("\"{reason}\""));
        assert_eq!(
            parse(Provider::ChatCompletions, &sample)?.1,
            Some(expected),
            "{reason}"
        );
    }
    for (reason, expected) in [
        ("stop_sequence", Finish::Complete),
        ("max_tokens", Finish::Limit),
        ("model_context_window_exceeded", Finish::Limit),
        ("refusal", Finish::Refused),
        ("pause_turn", unknown),
    ] {
        let sample = ANTHROPIC.replace("end_turn", reason);
        assert_eq!(
            parse(Provider::Anthropic, &sample)?.1,
            Some(expected),
            "{reason}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn test_should_keep_the_text_when_the_connection_breaks() -> Result<()> {
    let (text, end, _) = play(vec![head("200 OK"), text("one "), text("two")]).await?;
    assert_eq!(text, "one two");
    assert_eq!(end?, Finish::Interrupted("连接提前结束".into()));
    let error = r#"data: {"type":"error","error":{"type":"overloaded_error","message":"secret"}}"#;
    let script = vec![
        head("200 OK"),
        super::super::testing::text("one"),
        Step::Send(format!("{error}\n\n").into_bytes()),
    ];
    let (text, end, _) = play(script).await?;
    assert_eq!(text, "one");
    assert_eq!(end?, Finish::Interrupted("AI 服务繁忙，请稍后重试".into()));
    let (_, end, _) = play(sent(&format!("{error}\n\n"))).await?;
    assert_eq!(
        end.err().map(|e| e.to_string()).as_deref(),
        Some("AI 服务繁忙，请稍后重试")
    );
    let (_, end, _) = play(sent("data: [DONE]\n\n")).await?;
    assert!(end.is_err());
    Ok(())
}

#[tokio::test]
async fn test_should_keep_the_text_and_close_the_connection_when_stopped() -> Result<()> {
    let (closed, left) = tokio::sync::oneshot::channel();
    let script = vec![
        head("200 OK"),
        text("one "),
        text("two"),
        Step::UntilClosed(closed),
    ];
    let (address, server) = serve(vec![script]).await?;
    let service = service(&address, None)?;
    let stop = CancellationToken::new();
    let (events, mut received) = mpsc::channel(EVENT_BUFFER);
    let outbound = outbound()?;
    let read = async {
        let mut text = String::new();
        while let Some(event) = received.recv().await {
            if let Event::Text(piece) = event {
                text.push_str(&piece);
            }
            if text == "one two" {
                stop.cancel();
            }
        }
        text
    };
    let (end, text) = tokio::join!(stream(&service, &outbound, events, &stop), read);
    assert_eq!((text.as_str(), end?), ("one two", Finish::Stopped));
    left.await?;
    server.await??;
    Ok(())
}

#[tokio::test]
async fn test_should_give_up_on_a_silent_service() -> Result<()> {
    let limits = Limits {
        idle: Duration::from_millis(100),
        ..LIMITS
    };
    for (script, text) in [(vec![], ""), (vec![head("200 OK"), text("one")], "one")] {
        let (closed, _left) = tokio::sync::oneshot::channel();
        let mut script = script;
        script.push(Step::UntilClosed(closed));
        let (address, server) = serve(vec![script]).await?;
        let service = service(&address, None)?;
        let (got, _, end) = run(limits, &service, &CancellationToken::new()).await;
        assert_eq!(got, text);
        let reason = match end {
            Ok(Finish::Interrupted(reason)) if !text.is_empty() => reason,
            Err(error) if text.is_empty() => error.to_string(),
            other => bail!("{other:?}"),
        };
        assert!(reason.contains("没有在规定时间内回复"), "{reason}");
        server.await??;
    }
    Ok(())
}

#[tokio::test]
async fn test_should_accept_a_service_that_does_not_stream() -> Result<()> {
    let body = |finish: Value| {
        json!({"choices": [{"message": {"content": ANSWER}, "finish_reason": finish}]}).to_string()
    };
    for (finish, expected) in [
        (json!("stop"), Finish::Complete),
        (Value::Null, Finish::Complete),
        (json!("length"), Finish::Limit),
    ] {
        let (text, end, _) = play(reply("200 OK", &body(finish))).await?;
        assert_eq!((text.as_str(), end?), (ANSWER, expected));
    }
    let body = br#"{"content":[{"type":"thinking","thinking":"x"},{"type":"text","text":"a"},{"type":"text","text":"b"}],"stop_reason":"max_tokens"}"#;
    assert_eq!(
        Reader::new(Provider::Anthropic).whole(body)?,
        Piece {
            text: Some("a\nb".into()),
            thought: Some("x".into()),
            finish: Some(Finish::Limit),
            ..Piece::default()
        }
    );
    Ok(())
}

#[tokio::test]
async fn test_should_not_repeat_what_the_service_says_about_an_error() -> Result<()> {
    for (status, expected) in [
        ("401 Unauthorized", "密钥无效"),
        ("404 Not Found", "没有找到"),
        ("429 Too Many Requests", "请求过多"),
        ("529 Overloaded", "繁忙"),
        ("302 Found", "请检查"),
        ("500 Error", "请检查"),
    ] {
        let (_, end, _) = play(reply(status, "authorization: Bearer test-key")).await?;
        let error = format!("{:#}", end.err().context("must fail")?);
        assert!(
            error.contains(expected) && !error.contains("Bearer"),
            "{error}"
        );
    }
    let (_, end, _) = play(sent("data: {broken test-key\n\n")).await?;
    let error = end.err().context("must fail")?.to_string();
    assert!(!error.contains("test-key"), "{error}");
    Ok(())
}

#[tokio::test]
async fn test_should_stop_at_the_size_limit() -> Result<()> {
    let piece = "x".repeat(MAX_TEXT_BYTES / 2);
    let script = vec![head("200 OK"), text(&piece), text(&piece), text("more")];
    let (text, end, _) = play(script).await?;
    assert_eq!(text.len(), MAX_TEXT_BYTES);
    assert_eq!(end?, Finish::Interrupted("模型回复超过 1 MiB".into()));
    Ok(())
}

#[tokio::test]
async fn test_should_show_signs_of_life_without_the_thoughts() -> Result<()> {
    let (address, _server) = serve(vec![sent(CHAT)]).await?;
    let service = service(&address, None)?;
    let (text, active, _) = run(LIMITS, &service, &CancellationToken::new()).await;
    assert!(active > 0 && !text.contains("private"));
    assert!(!parse(Provider::Anthropic, ANTHROPIC)?.0.contains("private"));
    Ok(())
}

#[tokio::test]
async fn test_should_collect_only_complete_replies() -> Result<()> {
    let token = CancellationToken::new();
    let scripts = vec![
        answer(&[" a", "b "]),
        vec![head("200 OK"), text("a"), finish("length")],
    ];
    let (address, server) = serve(scripts).await?;
    let service = service(&address, None)?;
    assert_eq!(complete(&service, &outbound()?, &token).await?, "ab");
    let error = complete(&service, &outbound()?, &token).await.err();
    assert!(error.is_some_and(|e| e.to_string().contains("长度上限")));
    server.await??;
    token.cancel();
    assert!(complete(&service, &outbound()?, &token).await.is_err());
    Ok(())
}

#[tokio::test]
async fn test_should_say_that_the_local_service_is_not_running() -> Result<()> {
    let closed = std::net::TcpListener::bind("127.0.0.1:0")?.local_addr()?;
    let service = service(&format!("http://{closed}/v1"), None)?;
    let (_, _, end) = run(LIMITS, &service, &CancellationToken::new()).await;
    let error = end.err().context("nothing listens on the port")?;
    assert_eq!(
        error.to_string(),
        format!("无法连接 http://{closed}，请确认 AI 服务正在运行")
    );
    Ok(())
}

#[test]
fn test_should_require_a_key_for_a_remote_service() {
    assert!(service("https://example.org/v1", None).is_err());
    assert!(service("https://example.org/v1", Some("  ")).is_err());
    assert!(service("https://example.org/v1", Some("key")).is_ok());
}

/// Ollama sends the usage in an event of its own, after the one that ends the text.
#[tokio::test]
async fn test_should_ask_a_local_service_for_the_usage() -> Result<()> {
    let end = r#"{"choices":[{"delta":{},"finish_reason":"stop"}]}"#;
    let usage = r#"{"choices":[],"usage":{"prompt_tokens":7,"completion_tokens":3}}"#;
    let end = format!("data: {end}\n\n");
    let usage = format!("data: {usage}\n\ndata: [DONE]\n\n");
    let send = |events: String| Step::Send(events.into_bytes());
    let together = vec![head("200 OK"), text("hi"), send(format!("{end}{usage}"))];
    let (signal, wait) = oneshot::channel();
    let apart = vec![
        head("200 OK"),
        text("hi"),
        send(end),
        Step::Wait(wait),
        send(usage),
    ];
    check_usage(together, None).await?;
    check_usage(apart, Some(signal)).await
}

/// Gives the signal once the text has arrived.
async fn check_usage(script: Vec<Step>, signal: Option<oneshot::Sender<()>>) -> Result<()> {
    let (address, server) = serve(vec![script]).await?;
    let (events, mut received) = mpsc::channel(8);
    let (outbound, stop) = (outbound()?, CancellationToken::new());
    let service = service(&address, None)?;
    let hear = async {
        let event = received.recv().await;
        assert!(matches!(event, Some(Event::Text(piece)) if piece == "hi"));
        // The end is read before the usage is sent.
        tokio::time::sleep(Duration::from_millis(50)).await;
        if let Some(signal) = signal {
            let _ = signal.send(());
        }
    };
    let work = converse_within(LIMITS, &service, &outbound, events, &stop);
    let (reply, ()) = tokio::join!(work, hear);
    let reply = reply?;
    let (input, output) = (Some(7), Some(3));
    assert_eq!(reply.usage, Usage { input, output });
    let sent = server.await??.remove(0).body;
    assert_eq!(sent["stream_options"], json!({"include_usage": true}));
    Ok(())
}

#[test]
fn test_should_read_the_usage_that_a_service_reports() -> Result<()> {
    let chat = Reader::new(Provider::ChatCompletions)
        .event(r#"{"choices":[],"usage":{"prompt_tokens":7,"completion_tokens":3}}"#)?;
    let (input, output) = (Some(7), Some(3));
    assert_eq!(chat.usage, Usage { input, output });
    let mut usage = Usage::default();
    for data in [
        r#"{"type":"message_start","message":{"usage":{"input_tokens":5,"cache_read_input_tokens":2,"output_tokens":1}}}"#,
        r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"output_tokens":3}}"#,
    ] {
        usage.update(Reader::new(Provider::Anthropic).event(data)?.usage);
    }
    assert_eq!(usage, Usage { input, output });
    let none = Reader::new(Provider::ChatCompletions).event(r#"{"choices":[],"usage":null}"#)?;
    assert!(none.usage.is_empty());
    Ok(())
}

#[test]
fn test_should_encode_only_explicit_parameters_in_the_selected_protocol() -> Result<()> {
    let encode = |service: &Service| -> Result<Value> {
        let request = request(service, &outbound()?)?.build()?;
        let bytes = request
            .body()
            .and_then(reqwest::Body::as_bytes)
            .context("missing request")?;
        Ok(serde_json::from_slice(bytes)?)
    };
    let chat = service("http://localhost:11434/v1", None)?;
    let claude = service("https://api.anthropic.com", Some("test-key"))?;
    let baseline = encode(&chat)?;
    for field in [
        "temperature",
        "reasoning_effort",
        "max_tokens",
        "max_completion_tokens",
    ] {
        assert!(baseline.get(field).is_none(), "{field}");
    }
    let options = ModelParameters {
        generation: GenerationMode::ReasoningEffort(Effort::Medium),
        max_output_tokens: Some(OutputLimit::try_from(4096).map_err(anyhow::Error::msg)?),
    };
    let openai = encode(&chat.clone().with_parameters(options)?)?;
    assert_eq!(openai["reasoning_effort"], "medium");
    assert_eq!(openai["max_completion_tokens"], 4096);
    assert_eq!(openai["messages"], baseline["messages"]);
    assert!(openai.get("max_tokens").is_none());
    let anthropic = encode(&claude.clone().with_parameters(options)?)?;
    assert_eq!(anthropic["output_config"]["effort"], "medium");
    assert_eq!(anthropic["max_tokens"], 4096);
    assert!(anthropic.get("reasoning_effort").is_none());
    assert!(anthropic.get("max_completion_tokens").is_none());
    let sampled = ModelParameters {
        generation: GenerationMode::Temperature(
            Temperature::try_from(0.2).map_err(anyhow::Error::msg)?,
        ),
        ..ModelParameters::default()
    };
    assert!(claude.with_parameters(sampled).is_err());
    let result = encode(&chat.with_parameters(sampled)?)?;
    assert_eq!(result["temperature"], 0.2);
    assert!(result.get("reasoning_effort").is_none());
    Ok(())
}
