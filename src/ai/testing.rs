//! A local service that answers each request with a script, for tests.
use std::{collections::VecDeque, time::Duration};

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    sync::oneshot,
    task::JoinHandle,
    time::timeout,
};

/// What the service does after it has read a request.
#[derive(Debug)]
pub enum Step {
    /// Sends these bytes.
    Send(Vec<u8>),
    /// Waits until the test gives the signal.
    Wait(oneshot::Receiver<()>),
    /// Waits until the client closes the connection, and tells the test.
    UntilClosed(oneshot::Sender<()>),
}

/// A request as it arrived.
#[derive(Debug)]
pub struct Received {
    /// The method and the path.
    pub line: String,
    /// Header names are in lower case.
    pub headers: Vec<(String, String)>,
    pub body: Value,
}

/// Starts a service that answers one request per script, and returns its address.
pub async fn serve(scripts: Vec<Vec<Step>>) -> Result<(String, JoinHandle<Result<Vec<Received>>>)> {
    let listener = TcpListener::bind(("127.0.0.1", 0)).await?;
    let address = format!("http://{}/v1", listener.local_addr()?);
    let mut scripts = VecDeque::from(scripts);
    let task = tokio::spawn(async move {
        let mut received = Vec::new();
        while let Some(script) = scripts.pop_front() {
            let (stream, _) = listener.accept().await?;
            let mut reader = BufReader::new(stream);
            received.push(read(&mut reader).await?);
            play(&mut reader, script).await?;
        }
        Ok(received)
    });
    Ok((address, task))
}

async fn read(reader: &mut BufReader<TcpStream>) -> Result<Received> {
    let mut line = String::new();
    reader.read_line(&mut line).await?;
    let mut headers = Vec::new();
    loop {
        let mut header = String::new();
        ensure!(reader.read_line(&mut header).await? > 0, "no body");
        let Some((name, value)) = header.trim().split_once(':') else {
            break;
        };
        headers.push((name.to_ascii_lowercase(), value.trim().to_owned()));
    }
    let length = headers.iter().find(|(name, _)| name == "content-length");
    let mut body = vec![0; length.map_or(Ok(0), |(_, value)| value.parse())?];
    reader.read_exact(&mut body).await?;
    Ok(Received {
        line: line.trim().trim_end_matches(" HTTP/1.1").to_owned(),
        headers,
        body: if body.is_empty() {
            Value::Null
        } else {
            serde_json::from_slice(&body)?
        },
    })
}

async fn play(reader: &mut BufReader<TcpStream>, script: Vec<Step>) -> Result<()> {
    for step in script {
        match step {
            // The client may already have left.
            Step::Send(bytes) => {
                let _ = reader.get_mut().write_all(&bytes).await;
            }
            Step::Wait(signal) => signal.await.context("the test ended early")?,
            Step::UntilClosed(closed) => {
                let left = timeout(Duration::from_secs(5), reader.read(&mut [0; 8])).await?;
                ensure!(matches!(left, Ok(0) | Err(_)), "the client sent more");
                let _ = closed.send(());
            }
        }
    }
    Ok(())
}

/// The start of a reply. The body ends when the connection closes.
pub fn head(status: &str) -> Step {
    Step::Send(format!("HTTP/1.1 {status}\r\nConnection: close\r\n\r\n").into_bytes())
}

/// A whole reply at once.
pub fn reply(status: &str, body: &str) -> Vec<Step> {
    let length = body.len();
    let head =
        format!("HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {length}\r\n\r\n");
    vec![Step::Send((head + body).into_bytes())]
}

/// One event with a piece of text, in the chat completions format.
pub fn text(piece: &str) -> Step {
    let data = json!({"choices": [{"delta": {"content": piece}}]});
    Step::Send(format!("data: {data}\n\n").into_bytes())
}

/// One event with a whole call of a tool.
pub fn call(index: usize, name: &str, arguments: &str) -> Step {
    let function = json!({"name": name, "arguments": arguments});
    let call = json!({"index": index, "id": format!("call-{index}"), "function": function});
    let data = json!({"choices": [{"delta": {"tool_calls": [call]}}]});
    Step::Send(format!("data: {data}\n\n").into_bytes())
}

/// The event that ends a reply.
pub fn finish(reason: &str) -> Step {
    let data = json!({"choices": [{"delta": {}, "finish_reason": reason}]});
    Step::Send(format!("data: {data}\n\ndata: [DONE]\n\n").into_bytes())
}

/// A complete streamed reply.
pub fn answer(pieces: &[&str]) -> Vec<Step> {
    let mut script = vec![head("200 OK")];
    script.extend(pieces.iter().map(|piece| text(piece)));
    script.push(finish("stop"));
    script
}
