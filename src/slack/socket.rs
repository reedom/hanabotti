//! Receives events over Socket Mode.
use std::ops::AsyncFnMut;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{Value, json};
use tokio::net::TcpStream;
use tokio::sync::watch;
use tokio_tungstenite::tungstenite::Message as Frame;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

use super::Message;
use super::api::{SlackApi, SlackError};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConnectionState {
    /// Slack is not configured, so nothing connects.
    Off,
    Connecting,
    Connected,
    AuthFailed(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SocketEvent {
    Connected,
    Message(Box<Message>),
}

#[allow(async_fn_in_trait, reason = "only used inside this crate, on one task")]
pub trait SocketUrls {
    async fn next(&self) -> Result<String, SlackError>;
}

impl SocketUrls for &SlackApi {
    async fn next(&self) -> Result<String, SlackError> {
        self.socket_url().await
    }
}

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

const FIRST_RETRY_DELAY: Duration = Duration::from_secs(1);
const LAST_RETRY_DELAY: Duration = Duration::from_secs(60);
const OPEN_TIMEOUT: Duration = Duration::from_secs(30);
/// Message subtypes that carry a new message. The rest are edits of state, such as joins and deletions.
const MESSAGE_SUBTYPES: [&str; 4] = ["bot_message", "thread_broadcast", "file_share", "me_message"];

enum End {
    /// Slack is about to close this connection and asks for a new one.
    Refresh,
    Lost,
}

/// Receives until the token stops working. The ack is sent after `handler` returns Ok.
pub async fn run<U: SocketUrls, H: AsyncFnMut(SocketEvent) -> anyhow::Result<()>>(
    urls: U,
    mut handler: H,
    state: watch::Sender<ConnectionState>,
    idle_limit: Duration,
) {
    let mut delay = FIRST_RETRY_DELAY;
    let mut ready: Option<Socket> = None;
    loop {
        let opened = match ready.take() {
            Some(socket) => Ok(socket),
            None => open(&urls).await,
        };
        match opened {
            Ok(mut socket) => {
                if let End::Refresh = receive(&mut socket, &mut handler, &state, idle_limit, &mut delay).await {
                    match open(&urls).await {
                        Ok(next) => {
                            ready = Some(next);
                            // The old connection is finished either way.
                            let _ = socket.close(None).await;
                            continue;
                        }
                        Err(error) => eprintln!("slack: could not open the next connection: {error}"),
                    }
                }
            }
            Err(SlackError::Auth(reason)) => {
                eprintln!("slack: stopped, authorization failed: {reason}");
                state.send_replace(ConnectionState::AuthFailed(reason));
                return;
            }
            Err(error) => eprintln!("slack: {error}"),
        }
        state.send_replace(ConnectionState::Connecting);
        tokio::time::sleep(delay).await;
        delay = (delay * 2).min(LAST_RETRY_DELAY);
    }
}

async fn open<U: SocketUrls>(urls: &U) -> Result<Socket, SlackError> {
    let url = urls.next().await?;
    match tokio::time::timeout(OPEN_TIMEOUT, tokio_tungstenite::connect_async(url)).await {
        Ok(Ok((socket, _))) => Ok(socket),
        Ok(Err(error)) => Err(SlackError::Other(format!("websocket: {error}"))),
        Err(_) => Err(SlackError::Other("websocket: timed out while connecting".to_string())),
    }
}

async fn receive<H: AsyncFnMut(SocketEvent) -> anyhow::Result<()>>(
    socket: &mut Socket,
    handler: &mut H,
    state: &watch::Sender<ConnectionState>,
    idle_limit: Duration,
    delay: &mut Duration,
) -> End {
    loop {
        // Slack pings every few seconds, so silence means that the connection is dead, for example after sleep.
        let Ok(Some(Ok(frame))) = tokio::time::timeout(idle_limit, socket.next()).await else {
            return End::Lost;
        };
        let Frame::Text(text) = frame else { continue };
        let Ok(envelope) = serde_json::from_str::<Value>(&text) else { continue };
        match envelope["type"].as_str() {
            Some("hello") => {
                *delay = FIRST_RETRY_DELAY;
                state.send_replace(ConnectionState::Connected);
                if let Err(error) = handler(SocketEvent::Connected).await {
                    eprintln!("slack: could not handle the connection: {error:#}");
                }
                continue;
            }
            Some("disconnect") => return End::Refresh,
            _ => {}
        }
        let Some(id) = envelope["envelope_id"].as_str() else { continue };
        if let Some(message) = message_of(&envelope["payload"]["event"])
            && let Err(error) = handler(SocketEvent::Message(Box::new(message))).await
        {
            // Without an ack Slack delivers the event again.
            eprintln!("slack: could not store a message: {error:#}");
            continue;
        }
        if socket.send(Frame::text(json!({"envelope_id": id}).to_string())).await.is_err() {
            return End::Lost;
        }
    }
}

fn message_of(event: &Value) -> Option<Message> {
    if event["type"] != "message" {
        return None;
    }
    let message = match event["subtype"].as_str() {
        Some("message_changed") => &event["message"],
        Some(subtype) if !MESSAGE_SUBTYPES.contains(&subtype) => return None,
        _ => event,
    };
    Message::from_json(event["channel"].as_str()?, event["channel_type"].as_str()?, message)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use tokio::net::TcpListener;
    use tokio::time::timeout;

    struct Urls {
        url: String,
        requests: AtomicUsize,
    }

    impl SocketUrls for &Urls {
        async fn next(&self) -> Result<String, SlackError> {
            self.requests.fetch_add(1, Ordering::SeqCst);
            if self.url.is_empty() { Err(SlackError::Auth("token_revoked".into())) } else { Ok(self.url.clone()) }
        }
    }

    type Server = WebSocketStream<TcpStream>;

    async fn accept(listener: &TcpListener) -> Server {
        tokio_tungstenite::accept_async(listener.accept().await.unwrap().0).await.unwrap()
    }

    async fn send(server: &mut Server, value: Value) {
        server.send(Frame::text(value.to_string())).await.unwrap();
    }

    fn envelope(id: &str, event: Value) -> Value {
        json!({"type": "events_api", "envelope_id": id, "payload": {"event": event}})
    }

    fn message(ts: &str) -> Value {
        json!({"type": "message", "channel": "D1", "channel_type": "im", "user": "U1", "ts": ts, "text": "hi"})
    }

    /// Runs the client against `script` and returns what the handler received and the last state.
    async fn with_server(
        fails: bool,
        idle_limit: Duration,
        script: impl AsyncFnOnce(TcpListener),
    ) -> (Vec<SocketEvent>, ConnectionState) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let urls = Urls { url: format!("ws://{}", listener.local_addr().unwrap()), requests: AtomicUsize::new(0) };
        let received = Mutex::new(Vec::new());
        let (sender, state) = watch::channel(ConnectionState::Connecting);
        let handler = async |event| {
            received.lock().unwrap().push(event);
            if fails { anyhow::bail!("database is locked") } else { Ok(()) }
        };
        tokio::select! {
            _ = run(&urls, handler, sender, idle_limit) => panic!("the client stopped"),
            result = timeout(Duration::from_secs(5), script(listener)) => result.expect("the script finishes"),
        }
        let last = state.borrow().clone();
        (received.into_inner().unwrap(), last)
    }

    const IDLE: Duration = Duration::from_secs(3);

    #[tokio::test]
    async fn acks_after_the_handler_succeeds() {
        let (received, state) = with_server(false, IDLE, async |listener| {
            let mut server = accept(&listener).await;
            send(&mut server, json!({"type": "hello"})).await;
            send(&mut server, envelope("e1", message("1.1"))).await;
            let ack = server.next().await.unwrap().unwrap().into_text().unwrap();
            assert_eq!(serde_json::from_str::<Value>(&ack).unwrap(), json!({"envelope_id": "e1"}));
        })
        .await;
        assert_eq!(received.len(), 2);
        assert_eq!((&received[0], state), (&SocketEvent::Connected, ConnectionState::Connected));
    }

    #[tokio::test]
    async fn does_not_ack_when_the_handler_fails() {
        let (received, _) = with_server(true, IDLE, async |listener| {
            let mut server = accept(&listener).await;
            send(&mut server, envelope("e1", message("1.1"))).await;
            assert!(timeout(Duration::from_millis(300), server.next()).await.is_err());
        })
        .await;
        assert_eq!(received.len(), 1);
    }

    #[tokio::test]
    async fn events_without_a_usable_message_are_acked_only() {
        let (received, _) = with_server(false, IDLE, async |listener| {
            let mut server = accept(&listener).await;
            let mut deleted = message("1.1");
            deleted["subtype"] = json!("message_deleted");
            send(&mut server, envelope("e1", deleted)).await;
            assert!(server.next().await.unwrap().unwrap().to_text().unwrap().contains("e1"));
        })
        .await;
        assert!(received.is_empty());
    }

    #[tokio::test]
    async fn opens_the_next_connection_before_closing_on_warning() {
        with_server(false, IDLE, async |listener| {
            let mut first = accept(&listener).await;
            send(&mut first, json!({"type": "disconnect", "reason": "warning"})).await;
            let (stream, _) = tokio::select! {
                next = listener.accept() => next.unwrap(),
                frame = first.next() => panic!("the first connection ended early: {frame:?}"),
            };
            let _second = tokio_tungstenite::accept_async(stream).await.unwrap();
            assert!(matches!(first.next().await, Some(Ok(Frame::Close(_))) | None));
        })
        .await;
    }

    #[tokio::test]
    async fn reconnects_when_nothing_arrives_within_idle_limit() {
        with_server(false, Duration::from_millis(200), async |listener| {
            let _silent = accept(&listener).await;
            let _second = accept(&listener).await;
        })
        .await;
    }

    #[tokio::test]
    async fn stops_retrying_on_auth_error() {
        let urls = Urls { url: String::new(), requests: AtomicUsize::new(0) };
        let (sender, state) = watch::channel(ConnectionState::Connecting);
        timeout(IDLE, run(&urls, async |_| Ok(()), sender, IDLE)).await.expect("the client stops");
        assert!(matches!(*state.borrow(), ConnectionState::AuthFailed(_)));
        assert_eq!(urls.requests.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn edited_message_keeps_the_original_ts() {
        let (received, _) = with_server(false, IDLE, async |listener| {
            let mut server = accept(&listener).await;
            let edited = json!({"type": "message", "subtype": "message_changed", "channel": "D1", "channel_type": "im",
                "ts": "9.9", "message": {"user": "U1", "ts": "1.1", "text": "~_old_~"}});
            send(&mut server, envelope("e1", edited)).await;
            server.next().await.unwrap().unwrap();
        })
        .await;
        let [SocketEvent::Message(message)] = &received[..] else { panic!("{received:?}") };
        assert_eq!((message.ts.as_str(), message.channel.as_str(), message.struck), ("1.1", "D1", true));
    }
}
