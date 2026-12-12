mod support;

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use silent_app::{
    controller, App, AppError, Auth, AuthVerifier, EchoService, Extensions, Message, Method, Path,
    PerMessageDeflateConfig, RequestId, Service, State, StatusCode, WebSocket, WebSocketConfig,
    WsConfig, REQUEST_ID_HEADER,
};
use silent_io::{Runtime, TcpStream};
use silent_ws::{Role, WsCodec};
use support::{block_on, header, request};

fn upgrade(response: silent_app::Response) -> silent_app::WebSocketUpgrade {
    response.upgrade.expect("websocket upgrade")
}

#[test]
fn ws_route_returns_upgrade_and_echoes() {
    let app = App::new().ws("/ws", Some);
    let response = block_on(app.call(request(Method::Get, "/ws")));

    assert_eq!(response.status, StatusCode::SWITCHING_PROTOCOLS);
    assert!(response.upgrade.is_some());
    assert_eq!(upgrade(response).config, WebSocketConfig::default());

    let app = App::new().ws("/ws", Some);
    let response = block_on(app.call(request(Method::Get, "/ws")));
    let ws = upgrade(response);
    assert_eq!(
        ws.handler.on_message(Message::text("hello")),
        Some(Message::text("hello"))
    );
}

#[test]
fn ws_with_config_exposes_subprotocols_and_limits() {
    let config = WebSocketConfig {
        subprotocols: vec!["chat".to_owned(), "superchat".to_owned()],
        require_subprotocol: true,
        limits: WsConfig {
            max_frame_size: 4096,
            max_message_size: 8192,
            extensions: Extensions {
                permessage_deflate: Some(PerMessageDeflateConfig::default()),
            },
            ..WsConfig::default()
        },
    };
    let app = App::new().ws_with("/chat", config.clone(), Some);
    let response = block_on(app.call(request(Method::Get, "/chat")));
    let ws = upgrade(response);

    assert_eq!(ws.config, config);
    assert_eq!(ws.config.subprotocols, ["chat", "superchat"]);
    assert!(ws.config.require_subprotocol);
    assert_eq!(ws.config.limits.max_frame_size, 4096);
    assert_eq!(ws.config.limits.max_message_size, 8192);
    assert!(ws.config.limits.extensions.permessage_deflate.is_some());
}

#[test]
fn ws_handler_transforms_messages() {
    let app = App::new().ws("/upper", |message| match message {
        Message::Text(text) => Some(Message::text(text.to_uppercase())),
        Message::Binary(bytes) => Some(Message::Binary(bytes.into_iter().rev().collect())),
    });
    let ws = upgrade(block_on(app.call(request(Method::Get, "/upper"))));

    assert_eq!(
        ws.handler.on_message(Message::text("silent")),
        Some(Message::text("SILENT"))
    );
    assert_eq!(
        ws.handler.on_message(Message::binary(vec![1, 2, 3])),
        Some(Message::binary(vec![3, 2, 1]))
    );
}

#[derive(Clone)]
struct Store {
    prefix: String,
}

#[test]
fn ws_ctx_sees_path_params_and_state() {
    let app = App::new()
        .with_state(Store {
            prefix: "room".to_owned(),
        })
        .ws_ctx("/rooms/{room}", |ctx, message| {
            let room = ctx.param("room")?;
            let store = ctx.state::<Store>().ok()?;
            let text = String::from_utf8_lossy(message.payload());
            Some(Message::text(format!("{}:{room}:{text}", store.prefix)))
        });
    let ws = upgrade(block_on(app.call(request(Method::Get, "/rooms/lobby"))));

    assert_eq!(
        ws.handler.on_message(Message::text("hi")),
        Some(Message::text("room:lobby:hi"))
    );
}

#[test]
fn middleware_runs_before_upgrade() {
    let app = App::new().with_middleware(RequestId).ws("/ws", Some);
    let response = block_on(app.call(request(Method::Get, "/ws")));

    assert!(response.upgrade.is_some());
    let request_id = header(&response, REQUEST_ID_HEADER).expect("request id header");
    assert_eq!(request_id.len(), 32);
}

#[test]
fn ws_route_reports_missing_paths_and_methods() {
    let app = App::new().ws("/ws", Some);

    let missing = block_on(app.call(request(Method::Get, "/other")));
    assert_eq!(missing.status, StatusCode::NOT_FOUND);

    let post = block_on(app.call(request(Method::Post, "/ws")));
    assert_eq!(post.status, StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(
        header(&post, "allow").as_deref(),
        Some("GET, HEAD, OPTIONS")
    );

    let options = block_on(app.call(request(Method::Options, "/ws")));
    assert_eq!(options.status, StatusCode::NO_CONTENT);
}

#[test]
fn ws_service_accepts_custom_service() {
    let app = App::new().ws_service("/echo", Arc::new(EchoService));
    let ws = upgrade(block_on(app.call(request(Method::Get, "/echo"))));

    assert_eq!(
        ws.handler.on_message(Message::text("service")),
        Some(Message::text("service"))
    );
}

#[derive(Clone)]
struct Rooms {
    name: String,
}

struct RoomsController;

#[controller("/rooms")]
impl RoomsController {
    #[ws("/{id}/raw")]
    fn raw(&self, Path(id): Path<u64>) -> WebSocket {
        WebSocket::new(move |message| {
            let text = String::from_utf8_lossy(message.payload());
            Some(Message::text(format!("raw:{id}:{text}")))
        })
    }

    #[ws("/{id}")]
    fn join(
        &self,
        State(rooms): State<Rooms>,
        Path(id): Path<u64>,
        Auth(user): Auth<String>,
    ) -> Result<WebSocket, AppError> {
        Ok(WebSocket::new(move |message| {
            let text = String::from_utf8_lossy(message.payload());
            Some(Message::text(format!(
                "{}:{id}:{}:{text}",
                user, rooms.name
            )))
        }))
    }
}

#[test]
fn controller_ws_uses_state_path_and_auth() {
    let app = App::new()
        .with_state(Rooms {
            name: "lobby".to_owned(),
        })
        .with_state(AuthVerifier::<String>::new(|_ctx| Ok("alice".to_owned())))
        .controller(RoomsController);
    let ws = upgrade(block_on(app.call(request(Method::Get, "/rooms/42"))));

    assert_eq!(
        ws.handler.on_message(Message::text("hi")),
        Some(Message::text("alice:42:lobby:hi"))
    );
}

#[test]
fn controller_ws_supports_sync_method_without_result() {
    let app = App::new().controller(RoomsController);
    let ws = upgrade(block_on(app.call(request(Method::Get, "/rooms/7/raw"))));

    assert_eq!(
        ws.handler.on_message(Message::text("hi")),
        Some(Message::text("raw:7:hi"))
    );
}

#[test]
fn controller_ws_rejects_missing_auth_before_upgrade() {
    let app = App::new()
        .with_state(Rooms {
            name: "lobby".to_owned(),
        })
        .with_state(AuthVerifier::<String>::new(|_ctx| {
            Err(AppError::unauthorized("missing token"))
        }))
        .controller(RoomsController);
    let response = block_on(app.call(request(Method::Get, "/rooms/42")));

    assert_eq!(response.status, StatusCode::UNAUTHORIZED);
    assert!(response.upgrade.is_none());
}

fn handshake_request() -> String {
    [
        "GET /ws HTTP/1.1",
        "Host: localhost",
        "Upgrade: websocket",
        "Connection: Upgrade",
        "Sec-WebSocket-Key: dGhlIHNhbXBsZSBub25jZQ==",
        "Sec-WebSocket-Version: 13",
        "",
        "",
    ]
    .join("\r\n")
}

async fn read_handshake(stream: &TcpStream) -> Vec<u8> {
    let mut buffer = Vec::new();
    let mut chunk = [0_u8; 1024];
    loop {
        let read = stream.read(&mut chunk).await.expect("handshake read");
        if read == 0 {
            break;
        }
        buffer.extend_from_slice(&chunk[..read]);
        if buffer.windows(4).any(|window| window == b"\r\n\r\n") {
            break;
        }
    }
    buffer
}

#[test]
fn real_websocket_roundtrip() {
    let runtime = Runtime::new().expect("runtime");
    let server = silent_httpd::HttpServer::bind("127.0.0.1:0".parse::<SocketAddr>().expect("addr"))
        .expect("bind");
    let address = server.local_addr();
    let app = App::new().ws("/ws", |message| match message {
        Message::Text(text) => Some(Message::text(format!("echo:{text}"))),
        other => Some(other),
    });

    runtime
        .block_on(silent_io::timeout(Duration::from_secs(5), async move {
            let _server = silent_io::spawn(server.serve(app));
            let stream = TcpStream::connect(address).await?;
            stream
                .write_all(handshake_request().as_bytes())
                .await
                .expect("handshake write");
            let response = read_handshake(&stream).await;
            let head = String::from_utf8_lossy(&response);
            assert!(head.starts_with("HTTP/1.1 101"), "unexpected: {head}");
            assert!(
                head.to_ascii_lowercase()
                    .contains("sec-websocket-accept: s3pplmbitxaq9kygzzhzrbk+xoo="),
                "unexpected: {head}"
            );

            let mut codec = WsCodec::new(Role::Client, WsConfig::default()).expect("codec");
            let frame = codec.encode_text("ping").expect("encode");
            stream.write_all(&frame).await.expect("frame write");

            let mut reply = [0_u8; 128];
            let read = stream.read(&mut reply).await.expect("reply read");
            let events = codec.feed(&reply[..read]).expect("feed");
            assert_eq!(events, vec![silent_ws::Event::Text("echo:ping".to_owned())]);

            stream
                .shutdown(std::net::Shutdown::Both)
                .await
                .expect("shutdown");

            Ok::<(), silent_io::Error>(())
        }))
        .expect("block_on")
        .expect("timeout")
        .expect("roundtrip");
}

#[test]
fn ws_async_returns_upgrade_and_awaits_handler() {
    let app = App::new().ws_async("/ws", |message| async move {
        let _ = silent_io::sleep(Duration::from_millis(1)).await;
        Some(Message::text(format!(
            "async:{}",
            String::from_utf8_lossy(message.payload())
        )))
    });
    let response = block_on(app.call(request(Method::Get, "/ws")));
    assert_eq!(response.status, StatusCode::SWITCHING_PROTOCOLS);
    let ws = upgrade(response);

    let reply = block_on(ws.handler.on_message_async(Message::text("hi")));
    assert_eq!(reply, Some(Message::text("async:hi")));
}

#[test]
fn ws_async_ctx_sees_path_and_state() {
    let app = App::new()
        .with_state(Store {
            prefix: "room".to_owned(),
        })
        .ws_async_ctx("/rooms/{room}", |ctx, message| {
            let room = ctx.param("room").unwrap_or("none").to_owned();
            let prefix = ctx
                .state::<Store>()
                .map(|store| store.prefix.clone())
                .unwrap_or_default();
            async move {
                let text = String::from_utf8_lossy(message.payload()).into_owned();
                Some(Message::text(format!("{prefix}:{room}:{text}")))
            }
        });
    let ws = upgrade(block_on(app.call(request(Method::Get, "/rooms/lobby"))));

    let reply = block_on(ws.handler.on_message_async(Message::text("hi")));
    assert_eq!(reply, Some(Message::text("room:lobby:hi")));
}

#[test]
fn ws_async_reports_missing_paths_and_methods() {
    let app = App::new().ws_async("/ws", |message| async move { Some(message) });

    let missing = block_on(app.call(request(Method::Get, "/other")));
    assert_eq!(missing.status, StatusCode::NOT_FOUND);

    let post = block_on(app.call(request(Method::Post, "/ws")));
    assert_eq!(post.status, StatusCode::METHOD_NOT_ALLOWED);
}

struct AsyncRoomsController;

#[controller("/async-rooms")]
impl AsyncRoomsController {
    #[ws("/{id}")]
    async fn message(
        &self,
        Path(id): Path<u64>,
        State(rooms): State<Store>,
        message: Message,
    ) -> Option<Message> {
        let text = String::from_utf8_lossy(message.payload()).into_owned();
        Some(Message::text(format!("{}:{id}:{text}", rooms.prefix)))
    }
}

#[test]
fn controller_ws_awaits_async_message_handler() {
    let app = App::new()
        .with_state(Store {
            prefix: "lobby".to_owned(),
        })
        .controller(AsyncRoomsController);
    let ws = upgrade(block_on(app.call(request(Method::Get, "/async-rooms/42"))));

    let reply = block_on(ws.handler.on_message_async(Message::text("hi")));
    assert_eq!(reply, Some(Message::text("lobby:42:hi")));
}

#[test]
fn real_websocket_roundtrip_with_async_handler() {
    let runtime = Runtime::new().expect("runtime");
    let server = silent_httpd::HttpServer::bind("127.0.0.1:0".parse::<SocketAddr>().expect("addr"))
        .expect("bind");
    let address = server.local_addr();
    let app = App::new().ws_async("/ws", |message| async move {
        let _ = silent_io::sleep(Duration::from_millis(1)).await;
        Some(Message::text(format!(
            "async:{}",
            String::from_utf8_lossy(message.payload())
        )))
    });

    runtime
        .block_on(silent_io::timeout(Duration::from_secs(5), async move {
            let _server = silent_io::spawn(server.serve(app));
            let stream = TcpStream::connect(address).await?;
            stream
                .write_all(handshake_request().as_bytes())
                .await
                .expect("handshake write");
            let response = read_handshake(&stream).await;
            let head = String::from_utf8_lossy(&response);
            assert!(head.starts_with("HTTP/1.1 101"), "unexpected: {head}");

            let mut codec = WsCodec::new(Role::Client, WsConfig::default()).expect("codec");
            let frame = codec.encode_text("ping").expect("encode");
            stream.write_all(&frame).await.expect("frame write");

            let mut reply = [0_u8; 128];
            let read = stream.read(&mut reply).await.expect("reply read");
            let events = codec.feed(&reply[..read]).expect("feed");
            assert_eq!(
                events,
                vec![silent_ws::Event::Text("async:ping".to_owned())]
            );

            stream
                .shutdown(std::net::Shutdown::Both)
                .await
                .expect("shutdown");

            Ok::<(), silent_io::Error>(())
        }))
        .expect("block_on")
        .expect("timeout")
        .expect("roundtrip");
}
