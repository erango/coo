//! `coo mcp` as the agent sees it: a small relay that runs the real server
//! (`mcp::serve`) as a child process and starts it again if it dies, so the
//! agent's connection survives a crash without a manual reconnect.
//!
//! The relay only passes lines through, so it has next to nothing that can
//! fail. A new server is brought up to where the old one was: it gets the
//! agent's `initialize` again (its answer stays here), then the requests
//! still waiting for an answer. Reads are simply asked again; a write that
//! was running may or may not have happened, so it is not repeated and the
//! agent hears that instead.

use std::ffi::OsString;
use std::path::Path;
use std::process::Stdio;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWrite, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

/// Set on the child: it serves instead of relaying.
pub const WORKER: &str = "COO_MCP_WORKER";
/// The id of the relay's own `initialize` for a new server.
const INIT_ID: &str = "coo-relay-initialize";
/// More deaths than this within `DEATH_WINDOW` and the relay gives up (the
/// server can't start at all), as a plain server would have.
const MAX_DEATHS: usize = 5;
const DEATH_WINDOW: Duration = Duration::from_secs(60);

/// What a new server needs to carry on where the old one stopped.
#[derive(Default)]
struct Relay {
    initialize: Option<Value>,
    initialized: Option<Value>,
    /// Requests from the agent not answered yet, oldest first.
    pending: Vec<(Value, Value)>,
}

impl Relay {
    fn note_agent(&mut self, msg: &Value) {
        match msg.get("method").and_then(Value::as_str) {
            Some("initialize") => self.initialize = Some(msg.clone()),
            Some("notifications/initialized") => self.initialized = Some(msg.clone()),
            _ => {}
        }
        if let (Some(id), Some(_)) = (msg.get("id"), msg.get("method")) {
            self.pending.push((id.clone(), msg.clone()));
        }
    }

    /// A message from the server: whether the agent should get it.
    fn note_worker(&mut self, msg: &Value) -> bool {
        let Some(id) = msg.get("id") else { return true };
        if msg.get("method").is_some() {
            return true;
        }
        if id == INIT_ID {
            return false;
        }
        self.pending.retain(|(p, _)| p != id);
        true
    }

    /// The server died: what to send a new one, and the answers the agent
    /// gets right away (writes that were running).
    fn restart(&mut self) -> (Vec<Value>, Vec<Value>) {
        let mut resend = Vec::new();
        let initializing = self.pending.iter().any(|(_, m)| m["method"] == "initialize");
        if let Some(init) = &self.initialize
            && !initializing
        {
            let mut init = init.clone();
            init["id"] = json!(INIT_ID);
            resend.push(init);
            resend.extend(self.initialized.clone());
        }
        let mut answers = Vec::new();
        self.pending.retain(|(id, m)| {
            let write = m["method"] == "tools/call" && m["params"]["name"].as_str().is_some_and(crate::mcp::is_write);
            if write {
                answers.push(interrupted(id));
            } else {
                resend.push(m.clone());
            }
            !write
        });
        (resend, answers)
    }

    /// Answers for everything still waiting, when the relay gives up.
    fn give_up(&mut self) -> Vec<Value> {
        self.pending.drain(..).map(|(id, _)| stopped(&id)).collect()
    }
}

fn tool_error(id: &Value, kind: &str, message: &str) -> Value {
    json!({ "jsonrpc": "2.0", "id": id, "result": {
        "content": [{ "type": "text", "text": message }],
        "structuredContent": { "error": { "kind": kind, "message": message } },
        "isError": true,
    }})
}

fn interrupted(id: &Value) -> Value {
    tool_error(
        id,
        "interrupted",
        "Coo's agent server restarted while this was running, so it may or may not have gone through. Check \
         (for example the Sent folder or the calendar) before trying again.",
    )
}

fn stopped(id: &Value) -> Value {
    tool_error(
        id,
        "unavailable",
        "Coo's agent server keeps stopping. Make sure Coo is up to date, then restart the agent.",
    )
}

type Worker = (Child, ChildStdin, Lines<BufReader<ChildStdout>>);

fn spawn(exe: &Path, args: &[OsString]) -> std::io::Result<Worker> {
    let mut child = Command::new(exe)
        .args(args)
        .env(WORKER, "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .kill_on_drop(true)
        .spawn()?;
    let stdin = child.stdin.take().expect("piped stdin");
    let stdout = child.stdout.take().expect("piped stdout");
    Ok((child, stdin, BufReader::new(stdout).lines()))
}

async fn send(to: &mut (impl AsyncWrite + Unpin), line: &str) -> std::io::Result<()> {
    to.write_all(line.as_bytes()).await?;
    to.write_all(b"\n").await?;
    to.flush().await
}

pub async fn run() -> pigeon_core::Result<()> {
    let exe = std::env::current_exe()?;
    let args: Vec<OsString> = std::env::args_os().skip(1).collect();
    let mut relay = Relay::default();
    let mut agent = BufReader::new(tokio::io::stdin()).lines();
    let mut out = tokio::io::stdout();
    let mut deaths: Vec<Instant> = Vec::new();
    let (mut child, mut to_worker, mut from_worker) = spawn(&exe, &args)?;
    loop {
        tokio::select! {
            line = agent.next_line() => {
                // The agent is gone: the server finishes once its input closes.
                let Ok(Some(line)) = line else { break };
                if let Ok(msg) = serde_json::from_str::<Value>(&line) {
                    relay.note_agent(&msg);
                }
                // Failing here means the server is dying; the restart resends.
                let _ = send(&mut to_worker, &line).await;
            }
            line = from_worker.next_line() => {
                if let Ok(Some(line)) = line {
                    let show = serde_json::from_str::<Value>(&line).map_or(true, |m| relay.note_worker(&m));
                    if show && send(&mut out, &line).await.is_err() {
                        break;
                    }
                    continue;
                }
                let status = child.wait().await.ok();
                let now = Instant::now();
                deaths.retain(|t| now.duration_since(*t) < DEATH_WINDOW);
                deaths.push(now);
                if deaths.len() > MAX_DEATHS {
                    tracing::error!(?status, "MCP server keeps stopping; giving up");
                    for m in relay.give_up() {
                        let _ = send(&mut out, &m.to_string()).await;
                    }
                    return Err(pigeon_core::Error::Other("Coo's MCP server keeps stopping".into()));
                }
                tracing::warn!(?status, "MCP server stopped; starting it again");
                (child, to_worker, from_worker) = spawn(&exe, &args)?;
                let (resend, answers) = relay.restart();
                for m in answers {
                    let _ = send(&mut out, &m.to_string()).await;
                }
                for m in resend {
                    let _ = send(&mut to_worker, &m.to_string()).await;
                }
            }
        }
    }
    drop(to_worker);
    // Let the server answer what it already has, then stop.
    while let Ok(Ok(Some(line))) = tokio::time::timeout(Duration::from_secs(5), from_worker.next_line()).await {
        let show = serde_json::from_str::<Value>(&line).map_or(true, |m| relay.note_worker(&m));
        if show && send(&mut out, &line).await.is_err() {
            break;
        }
    }
    let _ = tokio::time::timeout(Duration::from_secs(2), child.wait()).await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn call(id: i64, name: &str) -> Value {
        json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"name":name,"arguments":{}}})
    }

    #[test]
    fn a_new_server_gets_the_handshake_and_the_reads_again_and_writes_are_reported() {
        let mut r = Relay::default();
        let init = json!({"jsonrpc":"2.0","id":0,"method":"initialize","params":{"protocolVersion":"2025-06-18"}});
        r.note_agent(&init);
        assert!(r.note_worker(&json!({"jsonrpc":"2.0","id":0,"result":{}})));
        r.note_agent(&json!({"jsonrpc":"2.0","method":"notifications/initialized"}));
        r.note_agent(&call(1, "search_mail"));
        r.note_agent(&call(2, "send_email"));
        r.note_agent(&call(3, "get_thread"));
        assert!(r.note_worker(&json!({"jsonrpc":"2.0","id":3,"result":{}})));

        let (resend, answers) = r.restart();
        assert_eq!(resend[0]["method"], "initialize");
        assert_eq!(resend[0]["id"], INIT_ID);
        assert_eq!(resend[1]["method"], "notifications/initialized");
        assert_eq!(resend[2], call(1, "search_mail"));
        assert_eq!(resend.len(), 3);
        assert_eq!(answers.len(), 1);
        assert_eq!(answers[0]["id"], 2);
        assert_eq!(answers[0]["result"]["structuredContent"]["error"]["kind"], "interrupted");

        // The new server's answer to the relay's own handshake stays here.
        assert!(!r.note_worker(&json!({"jsonrpc":"2.0","id":INIT_ID,"result":{}})));
        assert!(r.note_worker(&json!({"jsonrpc":"2.0","id":1,"result":{}})));
        assert!(r.pending.is_empty());
    }

    #[test]
    fn a_handshake_still_waiting_is_sent_once() {
        let mut r = Relay::default();
        r.note_agent(&json!({"jsonrpc":"2.0","id":"a","method":"initialize","params":{}}));
        let (resend, answers) = r.restart();
        assert_eq!(resend.len(), 1);
        assert_eq!(resend[0]["id"], "a");
        assert!(answers.is_empty());
        assert_eq!(r.give_up()[0]["id"], "a");
    }
}
