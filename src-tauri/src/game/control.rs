//! The control connection of a game client: requests, their responses and events as JSON messages
//! of a WebSocket.

use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;

use futures_util::{SinkExt, StreamExt};
use parking_lot::Mutex;
use serde_json::{json, Value};
use tokio::sync::{mpsc, oneshot};
use tokio_tungstenite::tungstenite::{protocol::WebSocketConfig, Message};

/// Why a request has no result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ControlError {
    /// The client refused the request or failed.
    Refused { code: i64, message: String },
    /// The connection closed before the response.
    Closed,
}

impl std::fmt::Display for ControlError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Refused { message, .. } => formatter.write_str(message),
            Self::Closed => formatter.write_str("게임이 닫혔습니다."),
        }
    }
}

type Response = Result<Value, ControlError>;

/// The requests without a response. `None` after the connection closed.
type Pending = Arc<Mutex<Option<HashMap<u64, oneshot::Sender<Response>>>>>;

/// A connection to the control port of a client. Dropping it closes the connection.
pub struct Control {
    outgoing: mpsc::UnboundedSender<Message>,
    pending: Pending,
    last_id: AtomicU64,
}

impl Control {
    /// Connects to the address that the client printed. `on_event` gets the method and the
    /// parameters of every event, in order, before the response that follows it.
    pub async fn connect(
        address: &str,
        on_event: impl Fn(&str, &Value) + Send + Sync + 'static,
    ) -> Result<Self, String> {
        // A screenshot is one message of several megabytes.
        let config = WebSocketConfig::default()
            .max_message_size(None)
            .max_frame_size(None);
        let (socket, _) = tokio_tungstenite::connect_async_with_config(address, Some(config), true)
            .await
            .map_err(|error| error.to_string())?;
        let (mut sink, mut stream) = socket.split();
        let (outgoing, mut queue) = mpsc::unbounded_channel::<Message>();
        let pending: Pending = Arc::new(Mutex::new(Some(HashMap::new())));

        tokio::spawn(async move {
            while let Some(message) = queue.recv().await {
                if sink.send(message).await.is_err() {
                    break;
                }
            }
            let _ = sink.close().await;
        });
        let responses = Arc::clone(&pending);
        tokio::spawn(async move {
            while let Some(Ok(message)) = stream.next().await {
                let Message::Text(text) = message else {
                    continue;
                };
                let Ok(mut message) = serde_json::from_str::<Value>(&text) else {
                    continue;
                };
                let Some(id) = message.get("id").and_then(Value::as_u64) else {
                    if let Some(method) = message.get("method").and_then(Value::as_str) {
                        on_event(method, &message["params"]);
                    }
                    continue;
                };
                let response = match message.get("error") {
                    Some(error) => Err(ControlError::Refused {
                        code: error["code"].as_i64().unwrap_or_default(),
                        message: error["message"].as_str().unwrap_or_default().to_string(),
                    }),
                    None => Ok(message["result"].take()),
                };
                let request = responses
                    .lock()
                    .as_mut()
                    .and_then(|requests| requests.remove(&id));
                if let Some(request) = request {
                    let _ = request.send(response);
                }
            }
            responses.lock().take();
        });

        Ok(Self {
            outgoing,
            pending,
            last_id: AtomicU64::new(0),
        })
    }

    /// Sends a request and returns its response. The call itself sends the request, not the first
    /// poll of the future, so requests keep the order of the calls.
    pub fn call(
        &self,
        method: &str,
        params: Value,
    ) -> impl Future<Output = Response> + Send + 'static {
        let id = self.last_id.fetch_add(1, Ordering::Relaxed) + 1;
        let (sender, response) = oneshot::channel();
        if let Some(requests) = self.pending.lock().as_mut() {
            requests.insert(id, sender);
            let request = json!({"id": id, "method": method, "params": params});
            let _ = self.outgoing.send(Message::text(request.to_string()));
        }
        // A request that the closed connection dropped has no sender any more.
        async move { response.await.unwrap_or(Err(ControlError::Closed)) }
    }

    /// Whether the connection closed.
    pub fn is_closed(&self) -> bool {
        self.pending.lock().is_none()
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use tokio::net::TcpListener;

    /// Serves one connection: `answer` maps each request to the messages to send.
    pub(in crate::game) async fn serve(
        mut answer: impl FnMut(&Value) -> Option<Vec<Value>> + Send + 'static,
    ) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = format!("ws://{}/test", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
            while let Some(Ok(Message::Text(text))) = socket.next().await {
                let request: Value = serde_json::from_str(&text).unwrap();
                let Some(messages) = answer(&request) else {
                    return;
                };
                for message in messages {
                    socket
                        .send(Message::text(message.to_string()))
                        .await
                        .unwrap();
                }
            }
        });
        address
    }

    #[tokio::test]
    async fn responses_find_their_requests_in_any_order() {
        let mut first = None;
        let address = serve(move |request| {
            Some(match first.take() {
                None => {
                    first = Some(request["id"].clone());
                    Vec::new()
                }
                Some(id) => vec![
                    json!({"id": request["id"], "error": {"code": -32000, "message": "No game is shown."}}),
                    json!({"method": "Game.ended", "params": {"tick": 5}}),
                    json!({"id": id, "result": {"tick": 7}}),
                ],
            })
        })
        .await;
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&events);
        let control = Control::connect(&address, move |method, params| {
            sink.lock().push((method.to_string(), params.clone()));
        })
        .await
        .unwrap();

        let advance = control.call("Game.advance", json!({"ticks": 7}));
        let hash = control.call("Game.getStateHash", json!({}));
        assert_eq!(advance.await.unwrap()["tick"], 7);
        assert_eq!(
            hash.await.unwrap_err(),
            ControlError::Refused {
                code: -32000,
                message: "No game is shown.".to_string()
            }
        );
        assert_eq!(
            *events.lock(),
            [("Game.ended".to_string(), json!({"tick": 5}))]
        );
    }

    #[tokio::test]
    async fn a_closed_connection_answers_open_and_later_requests() {
        let address = serve(|_| None).await;
        let control = Control::connect(&address, |_, _| {}).await.unwrap();
        assert_eq!(
            control.call("Game.quit", json!({})).await.unwrap_err(),
            ControlError::Closed
        );
        assert!(control.is_closed());
        assert_eq!(
            control.call("Game.getState", json!({})).await.unwrap_err(),
            ControlError::Closed
        );
    }
}
