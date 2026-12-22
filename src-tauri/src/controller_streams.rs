use crate::core::{ActiveController, CoreState};
use futures_util::{SinkExt, StreamExt};
use serde_json::Value;
use std::{
    future::Future,
    time::{Duration, Instant},
};
use tokio::sync::broadcast;
use tokio_tungstenite::{
    connect_async,
    tungstenite::{
        client::IntoClientRequest,
        http::{header::AUTHORIZATION, HeaderValue, Request},
        Message,
    },
};
use url::Url;

const RECONNECT_MIN_DELAY: Duration = Duration::from_millis(200);
const RECONNECT_MAX_DELAY: Duration = Duration::from_secs(5);
const GENERATION_CHECK_INTERVAL: Duration = Duration::from_millis(100);
const WEBSOCKET_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(2);
const STABLE_CONNECTION_DURATION: Duration = Duration::from_secs(10);
const STABLE_VALID_FRAME_COUNT: usize = 5;

#[derive(Clone, Copy)]
enum ControllerStream {
    Traffic,
    Memory,
    Logs,
    Connections,
}

enum ForwardOutcome {
    Shutdown,
    Disconnected { was_stable: bool },
}

impl ControllerStream {
    const ALL: [Self; 4] = [Self::Traffic, Self::Memory, Self::Logs, Self::Connections];

    fn event(self) -> &'static str {
        match self {
            Self::Traffic => "mihomo://traffic",
            Self::Memory => "mihomo://memory",
            Self::Logs => "mihomo://logs",
            Self::Connections => "mihomo://connections",
        }
    }

    fn apply_path(self, url: &mut Url) {
        match self {
            Self::Traffic => url.set_path("/traffic"),
            Self::Memory => url.set_path("/memory"),
            Self::Logs => {
                url.set_path("/logs");
                url.set_query(Some("level=info"));
            }
            Self::Connections => url.set_path("/connections"),
        }
    }

    fn validate(self, frame: &str) -> Option<Value> {
        let mut value = serde_json::from_str::<Value>(frame).ok()?;
        let object = value.as_object()?;
        match self {
            Self::Traffic => {
                required_unsigned(object, "up")?;
                required_unsigned(object, "down")?;
            }
            Self::Memory => {
                required_unsigned(object, "inuse")?;
                required_unsigned(object, "oslimit")?;
            }
            Self::Logs => {
                let level = object.get("type")?.as_str()?;
                if !matches!(level, "info" | "debug" | "warning" | "error" | "silent") {
                    return None;
                }
                object.get("payload")?.as_str()?;
            }
            Self::Connections => {
                required_unsigned(object, "downloadTotal")?;
                required_unsigned(object, "uploadTotal")?;
                required_unsigned(object, "memory")?;
                match object.get("connections") {
                    // Mihomo sends null when the last active connection closes.
                    Some(Value::Null) => value["connections"] = Value::Array(Vec::new()),
                    Some(Value::Array(_)) | None => {}
                    _ => return None,
                }
            }
        }
        Some(value)
    }
}

fn required_unsigned(object: &serde_json::Map<String, Value>, field: &str) -> Option<u64> {
    object.get(field)?.as_u64()
}

pub(crate) fn start_controller_streams(
    core: CoreState,
    controller: ActiveController,
    shutdown: broadcast::Receiver<()>,
) {
    for stream in ControllerStream::ALL {
        let stream_core = core.clone();
        let stream_controller = controller.clone();
        let stream_shutdown = shutdown.resubscribe();
        tokio::spawn(async move {
            supervise_stream(stream_core, stream_controller, stream, stream_shutdown).await;
        });
    }
}

async fn supervise_stream(
    core: CoreState,
    controller: ActiveController,
    stream: ControllerStream,
    mut shutdown: broadcast::Receiver<()>,
) {
    let mut reconnect_delay = RECONNECT_MIN_DELAY;
    loop {
        if !core
            .is_controller_generation_active(controller.generation)
            .await
        {
            return;
        }

        let request = match websocket_request(&controller, stream) {
            Ok(request) => request,
            Err(error) => {
                log::warn!(
                    "failed to prepare Mihomo {} stream: {error}",
                    stream.event()
                );
                return;
            }
        };
        let Some(socket) = wait_while_generation_active(
            &core,
            controller.generation,
            &mut shutdown,
            tokio::time::timeout(WEBSOCKET_HANDSHAKE_TIMEOUT, connect_async(request)),
        )
        .await
        else {
            return;
        };

        let Ok(Ok((socket, _))) = socket else {
            if !wait_for_retry(&core, controller.generation, &mut shutdown, reconnect_delay).await {
                return;
            }
            reconnect_delay = next_reconnect_delay(reconnect_delay);
            continue;
        };

        let outcome =
            forward_stream_frames(&core, &controller, stream, socket, &mut shutdown).await;
        let ForwardOutcome::Disconnected { was_stable } = outcome else {
            return;
        };
        if was_stable {
            reconnect_delay = RECONNECT_MIN_DELAY;
        }
        if !wait_for_retry(&core, controller.generation, &mut shutdown, reconnect_delay).await {
            return;
        }
        reconnect_delay = next_reconnect_delay(reconnect_delay);
    }
}

async fn forward_stream_frames(
    core: &CoreState,
    controller: &ActiveController,
    stream: ControllerStream,
    mut socket: tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
    shutdown: &mut broadcast::Receiver<()>,
) -> ForwardOutcome {
    let connected_at = Instant::now();
    let mut valid_frame_count = 0;
    let mut generation_check = tokio::time::interval(GENERATION_CHECK_INTERVAL);
    generation_check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    generation_check.tick().await;
    loop {
        let message = tokio::select! {
            _ = shutdown.recv() => return ForwardOutcome::Shutdown,
            _ = generation_check.tick() => {
                if !core
                    .is_controller_generation_active(controller.generation)
                    .await
                {
                    return ForwardOutcome::Shutdown;
                }
                continue;
            }
            message = socket.next() => message,
        };
        let Some(message) = message else {
            return disconnected_outcome(connected_at, valid_frame_count);
        };
        let Ok(message) = message else {
            return disconnected_outcome(connected_at, valid_frame_count);
        };
        match message {
            Message::Text(frame) => {
                let Some(payload) = stream.validate(&frame) else {
                    continue;
                };
                if !core
                    .is_controller_generation_active(controller.generation)
                    .await
                {
                    return ForwardOutcome::Shutdown;
                }
                valid_frame_count += 1;
                core.emit_controller_stream_event(stream.event(), payload);
            }
            Message::Ping(payload) => {
                if socket.send(Message::Pong(payload)).await.is_err() {
                    return disconnected_outcome(connected_at, valid_frame_count);
                }
            }
            Message::Close(_) => return disconnected_outcome(connected_at, valid_frame_count),
            Message::Binary(_) | Message::Pong(_) | Message::Frame(_) => {}
        }
    }
}

fn disconnected_outcome(connected_at: Instant, valid_frame_count: usize) -> ForwardOutcome {
    ForwardOutcome::Disconnected {
        was_stable: valid_frame_count >= STABLE_VALID_FRAME_COUNT
            || connected_at.elapsed() >= STABLE_CONNECTION_DURATION,
    }
}

fn websocket_request(
    controller: &ActiveController,
    stream: ControllerStream,
) -> Result<Request<()>, String> {
    let mut url = Url::parse(&controller.url)
        .map_err(|error| format!("invalid Mihomo Controller URL for realtime stream: {error}"))?;
    if url.scheme() != "http" || url.host_str() != Some("127.0.0.1") {
        return Err("Mihomo realtime streams require a loopback HTTP Controller".into());
    }
    url.set_scheme("ws")
        .map_err(|_| "failed to convert Mihomo Controller URL to WebSocket".to_string())?;
    stream.apply_path(&mut url);

    let mut request = url
        .as_str()
        .into_client_request()
        .map_err(|error| format!("failed to prepare Mihomo realtime stream request: {error}"))?;
    if let Some(secret) = controller.secret.as_deref() {
        let authorization = HeaderValue::from_str(&format!("Bearer {secret}")).map_err(|_| {
            "Mihomo realtime stream secret is not valid for HTTP authorization".to_string()
        })?;
        request.headers_mut().insert(AUTHORIZATION, authorization);
    }
    Ok(request)
}

async fn wait_while_generation_active<F>(
    core: &CoreState,
    generation: u64,
    shutdown: &mut broadcast::Receiver<()>,
    operation: F,
) -> Option<F::Output>
where
    F: Future,
{
    let mut generation_check = tokio::time::interval(GENERATION_CHECK_INTERVAL);
    generation_check.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    generation_check.tick().await;
    tokio::pin!(operation);

    loop {
        tokio::select! {
            _ = shutdown.recv() => return None,
            _ = generation_check.tick() => {
                if !core.is_controller_generation_active(generation).await {
                    return None;
                }
            }
            output = &mut operation => return Some(output),
        }
    }
}

async fn wait_for_retry(
    core: &CoreState,
    generation: u64,
    shutdown: &mut broadcast::Receiver<()>,
    delay: Duration,
) -> bool {
    wait_while_generation_active(core, generation, shutdown, tokio::time::sleep(delay))
        .await
        .is_some()
}

fn next_reconnect_delay(delay: Duration) -> Duration {
    delay
        .checked_mul(2)
        .unwrap_or(RECONNECT_MAX_DELAY)
        .min(RECONNECT_MAX_DELAY)
}

#[cfg(test)]
mod tests {
    use super::{
        disconnected_outcome, forward_stream_frames, next_reconnect_delay, supervise_stream,
        wait_for_retry, websocket_request, ControllerStream, ForwardOutcome, RECONNECT_MAX_DELAY,
        RECONNECT_MIN_DELAY, STABLE_CONNECTION_DURATION, STABLE_VALID_FRAME_COUNT,
        WEBSOCKET_HANDSHAKE_TIMEOUT,
    };
    use crate::core::ActiveController;
    use crate::core::CoreState;
    use futures_util::SinkExt;
    use std::{
        collections::HashSet,
        sync::{Arc, Mutex},
        time::{Duration, Instant},
    };
    use tokio::{
        io::{AsyncRead, AsyncWrite},
        net::TcpListener,
        sync::{broadcast, oneshot},
    };
    use tokio_tungstenite::{
        accept_hdr_async, connect_async,
        tungstenite::{
            handshake::server::{
                ErrorResponse, Request as WebSocketRequest, Response as WebSocketResponse,
            },
            Message,
        },
    };

    type RecordedRequests = Arc<Mutex<Vec<(String, Option<String>)>>>;

    // Tungstenite fixes the callback error type to an HTTP response.
    #[allow(clippy::result_large_err)]
    async fn accept_websocket<S>(
        stream: S,
        requests: RecordedRequests,
    ) -> Result<tokio_tungstenite::WebSocketStream<S>, tokio_tungstenite::tungstenite::Error>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        accept_hdr_async(
            stream,
            move |request: &WebSocketRequest, response: WebSocketResponse| {
                let path = request.uri().to_string();
                let authorization = request
                    .headers()
                    .get("authorization")
                    .and_then(|value| value.to_str().ok())
                    .map(str::to_string);
                requests.lock().unwrap().push((path, authorization));
                Ok::<_, ErrorResponse>(response)
            },
        )
        .await
    }

    #[allow(clippy::result_large_err)]
    fn accept_websocket_without_headers(
        _: &WebSocketRequest,
        response: WebSocketResponse,
    ) -> Result<WebSocketResponse, ErrorResponse> {
        Ok(response)
    }

    #[test]
    fn only_accepts_expected_realtime_frame_shapes() {
        assert!(ControllerStream::Traffic
            .validate(r#"{"up":1,"down":2}"#)
            .is_some());
        assert!(ControllerStream::Traffic
            .validate(r#"{"up":-1,"down":2}"#)
            .is_none());
        assert!(ControllerStream::Memory
            .validate(r#"{"inuse":1,"oslimit":2}"#)
            .is_some());
        assert!(ControllerStream::Logs
            .validate(r#"{"type":"info","payload":"ready"}"#)
            .is_some());
        assert!(ControllerStream::Logs
            .validate(r#"{"type":"notice","payload":"ready"}"#)
            .is_none());
        assert!(ControllerStream::Connections
            .validate(r#"{"downloadTotal":1,"uploadTotal":2,"memory":3,"connections":[]}"#)
            .is_some());
        let idle = ControllerStream::Connections
            .validate(r#"{"downloadTotal":1,"uploadTotal":2,"memory":3,"connections":null}"#)
            .unwrap();
        assert!(idle["connections"].as_array().unwrap().is_empty());
        assert_eq!(idle["downloadTotal"], 1);
        assert!(ControllerStream::Connections
            .validate(r#"{"downloadTotal":1,"uploadTotal":2,"memory":3,"connections":{}}"#)
            .is_none());
    }

    #[test]
    fn websocket_requests_are_fixed_loopback_paths_with_internal_auth() {
        let controller = ActiveController {
            url: "http://127.0.0.1:7890".into(),
            secret: Some("stream-secret".into()),
            generation: 4,
        };
        let request = websocket_request(&controller, ControllerStream::Logs).unwrap();

        assert_eq!(
            request.uri().to_string(),
            "ws://127.0.0.1:7890/logs?level=info"
        );
        assert_eq!(request.headers()["authorization"], "Bearer stream-secret");

        let non_loopback = ActiveController {
            url: "http://example.test:7890".into(),
            secret: None,
            generation: 4,
        };
        assert!(websocket_request(&non_loopback, ControllerStream::Traffic).is_err());
    }

    #[test]
    fn reconnect_delay_is_bounded() {
        assert_eq!(
            next_reconnect_delay(RECONNECT_MIN_DELAY),
            Duration::from_millis(400)
        );
        let mut delay = RECONNECT_MIN_DELAY;
        for _ in 0..10 {
            delay = next_reconnect_delay(delay);
        }
        assert_eq!(delay, RECONNECT_MAX_DELAY);
    }

    #[test]
    fn connection_stability_accepts_duration_or_frame_threshold() {
        assert!(matches!(
            disconnected_outcome(Instant::now() - STABLE_CONNECTION_DURATION, 0),
            ForwardOutcome::Disconnected { was_stable: true }
        ));
        assert!(matches!(
            disconnected_outcome(Instant::now(), STABLE_VALID_FRAME_COUNT),
            ForwardOutcome::Disconnected { was_stable: true }
        ));
        assert!(matches!(
            disconnected_outcome(Instant::now(), 1),
            ForwardOutcome::Disconnected { was_stable: false }
        ));
    }

    #[tokio::test]
    async fn authenticated_fixed_streams_fan_out_valid_frames_and_core_stop_clears_them() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let server_requests = Arc::clone(&requests);
        let server = tokio::spawn(async move {
            for _ in 0..4 {
                let (stream, _) = listener.accept().await.unwrap();
                let mut socket = accept_websocket(stream, Arc::clone(&server_requests))
                    .await
                    .unwrap();
                let path = server_requests.lock().unwrap().last().unwrap().0.clone();
                let payload = match path.as_str() {
                    "/traffic" => r#"{"up":1,"down":2}"#,
                    "/memory" => r#"{"inuse":3,"oslimit":4}"#,
                    "/logs?level=info" => r#"{"type":"info","payload":"ready"}"#,
                    "/connections" => {
                        r#"{"downloadTotal":5,"uploadTotal":6,"memory":7,"connections":[]}"#
                    }
                    _ => panic!("unexpected websocket path {path}"),
                };
                socket.send(Message::Text(payload.into())).await.unwrap();
            }
        });
        let directory = tempfile::tempdir().unwrap();
        let state = CoreState::for_test(
            directory.path().join("runtime"),
            directory.path().join("mihomo"),
        );
        state
            .set_active_controller_for_test(address.port(), Some("stream-secret".into()), 9)
            .await;
        let controller = state.active_controller().await.unwrap();
        let mut events = state.subscribe_controller_stream_events_for_test();

        state.start_controller_streams(controller);

        let mut received = HashSet::new();
        while received.len() < 4 {
            let event = tokio::time::timeout(Duration::from_secs(2), events.recv())
                .await
                .unwrap()
                .unwrap();
            assert_ne!(event.payload, serde_json::Value::Null);
            received.insert(event.event);
        }
        assert_eq!(
            received,
            HashSet::from([
                "mihomo://traffic",
                "mihomo://memory",
                "mihomo://logs",
                "mihomo://connections",
            ])
        );

        state.stop_for_test().await.unwrap();
        let mut cleared = HashSet::new();
        while cleared.len() < 4 {
            let event = tokio::time::timeout(Duration::from_secs(2), events.recv())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(event.payload, serde_json::Value::Null);
            cleared.insert(event.event);
        }
        assert_eq!(cleared, received);
        server.await.unwrap();

        let requests = requests.lock().unwrap();
        assert_eq!(requests.len(), 4);
        for (_, authorization) in requests.iter() {
            assert_eq!(authorization.as_deref(), Some("Bearer stream-secret"));
        }
    }

    #[tokio::test]
    async fn stale_generation_drops_an_inflight_frame_before_fan_out() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (accepted_tx, accepted_rx) = oneshot::channel();
        let (release_tx, release_rx) = oneshot::channel();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut socket = accept_hdr_async(stream, accept_websocket_without_headers)
                .await
                .unwrap();
            let _ = accepted_tx.send(());
            release_rx.await.unwrap();
            socket
                .send(Message::Text(r#"{"up":1,"down":2}"#.into()))
                .await
                .unwrap();
        });
        let directory = tempfile::tempdir().unwrap();
        let state = CoreState::for_test(
            directory.path().join("runtime"),
            directory.path().join("mihomo"),
        );
        state
            .set_active_controller_for_test(address.port(), None, 1)
            .await;
        let controller = state.active_controller().await.unwrap();
        let request = websocket_request(&controller, ControllerStream::Traffic).unwrap();
        let (socket, _) = connect_async(request).await.unwrap();
        accepted_rx.await.unwrap();
        let mut events = state.subscribe_controller_stream_events_for_test();
        state
            .set_active_controller_for_test(address.port(), None, 2)
            .await;
        release_tx.send(()).unwrap();
        let (_shutdown_tx, mut shutdown) = broadcast::channel(1);

        assert!(matches!(
            forward_stream_frames(
                &state,
                &controller,
                ControllerStream::Traffic,
                socket,
                &mut shutdown,
            )
            .await,
            ForwardOutcome::Shutdown
        ));
        assert!(
            tokio::time::timeout(Duration::from_millis(100), events.recv())
                .await
                .is_err()
        );
        server.await.unwrap();
    }

    #[tokio::test]
    async fn malformed_frame_is_skipped_and_disconnection_reconnects() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (reconnected_tx, reconnected_rx) = oneshot::channel();
        let server = tokio::spawn(async move {
            let (first, _) = listener.accept().await.unwrap();
            let mut first = accept_hdr_async(first, accept_websocket_without_headers)
                .await
                .unwrap();
            first.send(Message::Text("not-json".into())).await.unwrap();
            first
                .send(Message::Text(r#"{"up":3,"down":4}"#.into()))
                .await
                .unwrap();
            first.close(None).await.unwrap();

            let (second, _) = listener.accept().await.unwrap();
            let _second = accept_hdr_async(second, accept_websocket_without_headers)
                .await
                .unwrap();
            let _ = reconnected_tx.send(());
        });
        let directory = tempfile::tempdir().unwrap();
        let state = CoreState::for_test(
            directory.path().join("runtime"),
            directory.path().join("mihomo"),
        );
        state
            .set_active_controller_for_test(address.port(), None, 1)
            .await;
        let controller = state.active_controller().await.unwrap();
        let mut events = state.subscribe_controller_stream_events_for_test();
        let (shutdown_tx, shutdown) = broadcast::channel(1);
        let task = tokio::spawn(supervise_stream(
            state,
            controller,
            ControllerStream::Traffic,
            shutdown,
        ));

        let event = tokio::time::timeout(Duration::from_secs(1), events.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(event.payload, serde_json::json!({ "up": 3, "down": 4 }));
        tokio::time::timeout(Duration::from_secs(1), reconnected_rx)
            .await
            .unwrap()
            .unwrap();

        let _ = shutdown_tx.send(());
        task.await.unwrap();
        server.await.unwrap();
    }

    #[tokio::test]
    async fn stable_valid_frames_reset_reconnect_backoff() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (attempt_tx, mut attempt_rx) = tokio::sync::mpsc::unbounded_channel();
        let server = tokio::spawn(async move {
            for attempt in 0..3 {
                let (stream, _) = listener.accept().await.unwrap();
                attempt_tx.send(Instant::now()).unwrap();
                let mut socket = accept_hdr_async(stream, accept_websocket_without_headers)
                    .await
                    .unwrap();
                if attempt == 1 {
                    for _ in 0..STABLE_VALID_FRAME_COUNT {
                        socket
                            .send(Message::Text(r#"{"up":1,"down":2}"#.into()))
                            .await
                            .unwrap();
                    }
                }
                socket.close(None).await.unwrap();
            }
        });
        let directory = tempfile::tempdir().unwrap();
        let state = CoreState::for_test(
            directory.path().join("runtime"),
            directory.path().join("mihomo"),
        );
        state
            .set_active_controller_for_test(address.port(), None, 1)
            .await;
        let controller = state.active_controller().await.unwrap();
        let (shutdown_tx, shutdown) = broadcast::channel(1);
        let task = tokio::spawn(supervise_stream(
            state,
            controller,
            ControllerStream::Traffic,
            shutdown,
        ));

        let first = tokio::time::timeout(Duration::from_secs(1), attempt_rx.recv())
            .await
            .unwrap()
            .unwrap();
        let second = tokio::time::timeout(Duration::from_secs(1), attempt_rx.recv())
            .await
            .unwrap()
            .unwrap();
        let third = tokio::time::timeout(Duration::from_secs(1), attempt_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(second.duration_since(first) >= Duration::from_millis(150));
        assert!(third.duration_since(second) >= Duration::from_millis(150));
        assert!(
            third.duration_since(second) < Duration::from_millis(350),
            "a stable frame sequence must reset the next retry to the minimum delay"
        );

        // The final accept precedes the WebSocket handshake. Let the server
        // finish its close frame before shutting down the client.
        server.await.unwrap();
        let _ = shutdown_tx.send(());
        task.await.unwrap();
    }

    #[tokio::test]
    async fn one_short_lived_valid_frame_does_not_reset_reconnect_backoff() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (attempt_tx, mut attempt_rx) = tokio::sync::mpsc::unbounded_channel();
        let server = tokio::spawn(async move {
            for attempt in 0..3 {
                let (stream, _) = listener.accept().await.unwrap();
                attempt_tx.send(Instant::now()).unwrap();
                let mut socket = accept_hdr_async(stream, accept_websocket_without_headers)
                    .await
                    .unwrap();
                if attempt == 1 {
                    socket
                        .send(Message::Text(r#"{"up":1,"down":2}"#.into()))
                        .await
                        .unwrap();
                }
                socket.close(None).await.unwrap();
            }
        });
        let directory = tempfile::tempdir().unwrap();
        let state = CoreState::for_test(
            directory.path().join("runtime"),
            directory.path().join("mihomo"),
        );
        state
            .set_active_controller_for_test(address.port(), None, 1)
            .await;
        let controller = state.active_controller().await.unwrap();
        let (shutdown_tx, shutdown) = broadcast::channel(1);
        let task = tokio::spawn(supervise_stream(
            state,
            controller,
            ControllerStream::Traffic,
            shutdown,
        ));

        let first = tokio::time::timeout(Duration::from_secs(1), attempt_rx.recv())
            .await
            .unwrap()
            .unwrap();
        let second = tokio::time::timeout(Duration::from_secs(1), attempt_rx.recv())
            .await
            .unwrap()
            .unwrap();
        let third = tokio::time::timeout(Duration::from_secs(1), attempt_rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(second.duration_since(first) >= Duration::from_millis(150));
        assert!(
            third.duration_since(second) >= Duration::from_millis(350),
            "a single short-lived frame must preserve the increased reconnect delay"
        );

        // The final accept precedes the WebSocket handshake. Let the server
        // finish its close frame before shutting down the client.
        server.await.unwrap();
        let _ = shutdown_tx.send(());
        task.await.unwrap();
    }

    #[tokio::test]
    async fn idle_connected_stream_exits_when_generation_becomes_stale() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (accepted_tx, accepted_rx) = oneshot::channel();
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let _socket = accept_hdr_async(stream, accept_websocket_without_headers)
                .await
                .unwrap();
            let _ = accepted_tx.send(());
            futures_util::future::pending::<()>().await;
        });
        let directory = tempfile::tempdir().unwrap();
        let state = CoreState::for_test(
            directory.path().join("runtime"),
            directory.path().join("mihomo"),
        );
        state
            .set_active_controller_for_test(address.port(), None, 1)
            .await;
        let controller = state.active_controller().await.unwrap();
        let request = websocket_request(&controller, ControllerStream::Traffic).unwrap();
        let (socket, _) = connect_async(request).await.unwrap();
        accepted_rx.await.unwrap();
        state
            .set_active_controller_for_test(address.port(), None, 2)
            .await;
        let (_shutdown_tx, mut shutdown) = broadcast::channel(1);

        let outcome = tokio::time::timeout(
            Duration::from_millis(500),
            forward_stream_frames(
                &state,
                &controller,
                ControllerStream::Traffic,
                socket,
                &mut shutdown,
            ),
        )
        .await
        .expect("idle stream did not observe stale generation");
        assert!(matches!(outcome, ForwardOutcome::Shutdown));
        server.abort();
    }

    #[tokio::test]
    async fn stuck_handshake_exits_when_generation_becomes_stale() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (accepted_tx, accepted_rx) = oneshot::channel();
        let server = tokio::spawn(async move {
            let (_stream, _) = listener.accept().await.unwrap();
            let _ = accepted_tx.send(());
            futures_util::future::pending::<()>().await;
        });
        let directory = tempfile::tempdir().unwrap();
        let state = CoreState::for_test(
            directory.path().join("runtime"),
            directory.path().join("mihomo"),
        );
        state
            .set_active_controller_for_test(address.port(), None, 1)
            .await;
        let controller = state.active_controller().await.unwrap();
        let task_state = state.clone();
        let (_shutdown_tx, shutdown) = broadcast::channel(1);
        let task = tokio::spawn(supervise_stream(
            task_state,
            controller,
            ControllerStream::Traffic,
            shutdown,
        ));

        accepted_rx.await.unwrap();
        state
            .set_active_controller_for_test(address.port(), None, 2)
            .await;
        let stale_at = Instant::now();
        tokio::time::timeout(Duration::from_millis(500), task)
            .await
            .expect("stuck handshake did not observe stale generation")
            .unwrap();
        assert!(
            stale_at.elapsed() < Duration::from_millis(350),
            "stuck handshake should be cancelled near the generation check interval"
        );
        server.abort();
    }

    #[tokio::test]
    async fn handshake_timeout_enters_reconnect_backoff_for_active_generation() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (attempt_tx, mut attempt_rx) = tokio::sync::mpsc::unbounded_channel();
        let server = tokio::spawn(async move {
            loop {
                let (stream, _) = listener.accept().await.unwrap();
                attempt_tx.send(Instant::now()).unwrap();
                tokio::spawn(async move {
                    let _stream = stream;
                    futures_util::future::pending::<()>().await;
                });
            }
        });
        let directory = tempfile::tempdir().unwrap();
        let state = CoreState::for_test(
            directory.path().join("runtime"),
            directory.path().join("mihomo"),
        );
        state
            .set_active_controller_for_test(address.port(), None, 1)
            .await;
        let controller = state.active_controller().await.unwrap();
        let (shutdown_tx, shutdown) = broadcast::channel(1);
        let task = tokio::spawn(supervise_stream(
            state,
            controller,
            ControllerStream::Traffic,
            shutdown,
        ));

        let first = tokio::time::timeout(Duration::from_secs(1), attempt_rx.recv())
            .await
            .unwrap()
            .unwrap();
        let second = tokio::time::timeout(
            WEBSOCKET_HANDSHAKE_TIMEOUT + Duration::from_secs(1),
            attempt_rx.recv(),
        )
        .await
        .expect("handshake timeout did not trigger a retry")
        .unwrap();
        assert!(
            second.duration_since(first)
                >= WEBSOCKET_HANDSHAKE_TIMEOUT + RECONNECT_MIN_DELAY - Duration::from_millis(50),
            "timed-out handshake must wait for reconnect backoff"
        );

        let _ = shutdown_tx.send(());
        task.await.unwrap();
        server.abort();
    }

    #[tokio::test]
    async fn maximum_backoff_exits_when_generation_becomes_stale() {
        let directory = tempfile::tempdir().unwrap();
        let state = CoreState::for_test(
            directory.path().join("runtime"),
            directory.path().join("mihomo"),
        );
        state.set_active_controller_for_test(7890, None, 1).await;
        let task_state = state.clone();
        let (_shutdown_tx, mut shutdown) = broadcast::channel(1);
        let task = tokio::spawn(async move {
            wait_for_retry(&task_state, 1, &mut shutdown, RECONNECT_MAX_DELAY).await
        });

        tokio::time::sleep(Duration::from_millis(20)).await;
        state.set_active_controller_for_test(7890, None, 2).await;
        let stale_at = Instant::now();
        let completed_retry = tokio::time::timeout(Duration::from_millis(500), task)
            .await
            .expect("maximum backoff did not observe stale generation")
            .unwrap();
        assert!(!completed_retry);
        assert!(
            stale_at.elapsed() < Duration::from_millis(350),
            "maximum backoff should be cancelled near the generation check interval"
        );
    }
}
