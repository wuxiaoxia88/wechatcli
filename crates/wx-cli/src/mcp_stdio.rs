//! Keep stdin half-close separate from completion of accepted requests.
use crate::ipc::read_frame;
use rmcp::{model::*, transport::Transport, RoleServer};
use serde_json::{json, Value};
use std::sync::{
    atomic::{AtomicUsize, Ordering},
    Arc,
};
use tokio::{
    io::AsyncWriteExt,
    sync::{mpsc, Mutex, Notify},
};

pub(super) struct Stdio {
    input: mpsc::Receiver<std::io::Result<Option<Result<String, wx_core::Error>>>>,
    output: Arc<Mutex<tokio::io::Stdout>>,
    pending: Arc<AtomicUsize>,
    completed: Arc<Notify>,
    phase: usize,
}
impl Stdio {
    pub(super) fn new() -> Self {
        let (tx, input) = mpsc::channel(32);
        // A persistent stdin read must never occupy Tokio's shared blocking pool.
        std::thread::Builder::new()
            .name("wx-mcp-stdin".into())
            .spawn(move || {
                let stdin = std::io::stdin();
                let mut lines = stdin.lock();
                loop {
                    let line = read_frame(&mut lines);
                    let finished = !matches!(&line, Ok(Some(_)));
                    if tx.blocking_send(line).is_err() || finished {
                        break;
                    }
                }
            })
            .expect("cannot start MCP stdin reader");
        Self {
            input,
            output: Arc::new(Mutex::new(tokio::io::stdout())),
            pending: Arc::default(),
            completed: Arc::default(),
            phase: 0,
        }
    }
    fn write(&self, value: Value) {
        // receive() is polled in select! and may be cancelled at any await.
        // Own the entire write in a task so another response cannot interrupt it.
        let output = self.output.clone();
        let pending = self.pending.clone();
        let completed = self.completed.clone();
        pending.fetch_add(1, Ordering::SeqCst);
        tokio::spawn(async move {
            let mut bytes = value.to_string().into_bytes();
            bytes.push(b'\n');
            let mut output = output.lock().await;
            let _ = output.write_all(&bytes).await;
            let _ = output.flush().await;
            pending.fetch_sub(1, Ordering::SeqCst);
            completed.notify_one();
        });
    }
}
impl Transport<RoleServer> for Stdio {
    type Error = std::io::Error;
    fn send(
        &mut self,
        message: ServerJsonRpcMessage,
    ) -> impl std::future::Future<Output = Result<(), Self::Error>> + Send + 'static {
        let output = self.output.clone();
        let pending = self.pending.clone();
        let completed = self.completed.clone();
        async move {
            let response = matches!(
                message,
                JsonRpcMessage::Response(_) | JsonRpcMessage::Error(_)
            );
            let mut bytes = serde_json::to_vec(&message)?;
            bytes.push(b'\n');
            let mut output = output.lock().await;
            output.write_all(&bytes).await?;
            output.flush().await?;
            if response {
                pending.fetch_sub(1, Ordering::SeqCst);
                completed.notify_one();
            }
            Ok(())
        }
    }
    async fn receive(&mut self) -> Option<ClientJsonRpcMessage> {
        loop {
            let line = match self.input.recv().await {
                Some(Ok(Some(Ok(line)))) => line,
                Some(Ok(Some(Err(error)))) => {
                    self.write(json!({"jsonrpc":"2.0","id":null,"error":{"code":-32602,"message":"invalid_argument","data":error}}));
                    continue;
                }
                Some(Ok(None)) | None => {
                    // rmcp closes immediately on None, cancelling outstanding handlers.
                    // Register before checking so a concurrent final flush cannot be missed.
                    loop {
                        let notified = self.completed.notified();
                        if self.pending.load(Ordering::SeqCst) == 0 {
                            return None;
                        }
                        notified.await;
                    }
                }
                Some(Err(_)) => return None,
            };
            let value: Value = match serde_json::from_str(&line) {
                Ok(value) => value,
                Err(_) => {
                    self.write(json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"Parse error"}}));
                    continue;
                }
            };
            let id = value.get("id").cloned();
            let method = value.get("method").and_then(Value::as_str).unwrap_or("");
            let message = serde_json::from_value::<ClientJsonRpcMessage>(value.clone());
            // MCP permits pings during initialization; do not feed them into
            // rmcp's strict initialize/initialized handshake.
            if self.phase < 2 && method == "ping" && message.is_ok() {
                if let Some(id) = id {
                    self.write(json!({"jsonrpc":"2.0","id":id,"result":{}}));
                }
                continue;
            }
            let error = if message.is_err() {
                Some((-32600, "Invalid request"))
            } else if (self.phase == 0 && method != "initialize")
                || (self.phase == 1 && method != "notifications/initialized")
            {
                Some((-32000, "Initialization not complete"))
            } else if self.phase == 2 && method == "initialize" {
                Some((-32600, "Already initialized"))
            } else {
                None
            };
            if let Some((code, text)) = error {
                if let Some(id) = id {
                    self.write(
                        json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":text}}),
                    );
                }
                continue;
            }
            let message = message.ok()?;
            if self.phase == 0 {
                self.phase = 1;
            } else if self.phase == 1 {
                self.phase = 2;
            }
            if matches!(message, JsonRpcMessage::Request(_)) {
                self.pending.fetch_add(1, Ordering::SeqCst);
            }
            return Some(message);
        }
    }
    async fn close(&mut self) -> Result<(), Self::Error> {
        self.output.lock().await.flush().await
    }
}
