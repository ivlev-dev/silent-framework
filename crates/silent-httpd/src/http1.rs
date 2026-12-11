use std::io;
use std::time::Instant;

use bytes::{Bytes, BytesMut};
use silent_http::{
    BodyKind, Headers, Method, RequestContext, RequestDecoder, RequestHead, ResponseEncoder,
    ResponseHead, StatusCode, Version,
};
use silent_ws::{
    HandshakeOptions, HandshakeRejection, HandshakeRequest, HandshakeResponse, Role, WsCodec,
    WsError,
};

use crate::drain::{read_or_deadline, read_or_shutdown};
use crate::service::{Request, Response, Service, WebSocketUpgrade};
use crate::shutdown::{Shutdown, ShutdownConfig};
use crate::transport::Transport;

const READ_CHUNK: usize = 16 * 1024;

pub(crate) async fn serve<T: Transport, S: Service>(
    transport: &mut T,
    service: &S,
    limits: silent_http::Limits,
) -> io::Result<()> {
    serve_inner(transport, service, limits, None, &ShutdownConfig::default()).await
}

pub(crate) async fn serve_draining<T: Transport, S: Service>(
    transport: &mut T,
    service: &S,
    limits: silent_http::Limits,
    shutdown: &Shutdown,
    config: &ShutdownConfig,
) -> io::Result<()> {
    serve_inner(transport, service, limits, Some(shutdown), config).await
}

async fn serve_inner<T: Transport, S: Service>(
    transport: &mut T,
    service: &S,
    limits: silent_http::Limits,
    shutdown: Option<&Shutdown>,
    config: &ShutdownConfig,
) -> io::Result<()> {
    let mut decoder = RequestDecoder::with_limits(limits);
    let mut encoder = ResponseEncoder::new(RequestContext::new(Method::Get, Version::Http11));
    let mut buffer = vec![0_u8; READ_CHUNK];
    let mut pending_head: Option<RequestHead> = None;
    let mut pending_body = Vec::new();
    let mut continue_sent = false;
    let mut drain_deadline: Option<Instant> = None;
    let mut progress = decoder.poll().map_err(io::Error::other)?;

    loop {
        if let Some(shutdown) = shutdown {
            if shutdown.is_triggered() {
                let deadline = *drain_deadline.get_or_insert_with(|| config.deadline());
                if pending_head.is_none()
                    && progress.head.is_none()
                    && !progress.complete
                    && decoder.buffered() == 0
                {
                    return Ok(());
                }
                if Instant::now() >= deadline {
                    return Ok(());
                }
            }
        }

        if let Some(head) = progress.head.take() {
            if pending_head.is_some() {
                return Err(io::Error::other(
                    "HTTP/1.1: повторный head до завершения тела",
                ));
            }
            if head.expects_continue()
                && head.body != BodyKind::None
                && head.body != BodyKind::Fixed(0)
                && !continue_sent
            {
                transport
                    .write_all(b"HTTP/1.1 100 Continue\r\n\r\n")
                    .await?;
                continue_sent = true;
            }
            if head.is_connect() {
                let response =
                    Response::text("tunnel is not supported").status(StatusCode::NOT_IMPLEMENTED);
                let context = RequestContext::from_head(&head);
                let is_head = matches!(head.method, Method::Head);
                let _ =
                    write_response(transport, &mut encoder, context, is_head, true, response).await;
                return Ok(());
            }
            pending_head = Some(head);
        }

        for chunk in progress.body.drain(..) {
            pending_body.extend_from_slice(&chunk);
        }

        if progress.complete {
            let head = pending_head
                .take()
                .ok_or_else(|| io::Error::other("HTTP/1.1: тело без head"))?;
            let body = Bytes::from(std::mem::take(&mut pending_body));
            continue_sent = false;
            let upgrade_requested = head.is_upgrade();
            let context = RequestContext::from_head(&head);
            let is_head = matches!(head.method, Method::Head);
            let is_connect = head.is_connect();
            let upgrade_head = upgrade_requested.then(|| head.clone());
            let request = Request::new(head, body);
            let mut response = service.call(request).await;
            let draining = shutdown.is_some_and(|shutdown| shutdown.is_triggered());
            if let Some(upgrade) = response.upgrade {
                if draining {
                    let _ = write_plain(
                        transport,
                        StatusCode::SERVICE_UNAVAILABLE,
                        "server is shutting down",
                    )
                    .await;
                    return Ok(());
                }
                let early = decoder.take_tunnel();
                return match upgrade_head {
                    Some(head) => serve_upgrade(transport, &head, upgrade, early).await,
                    None => {
                        write_plain(
                            transport,
                            StatusCode::BAD_REQUEST,
                            "websocket upgrade required",
                        )
                        .await
                    }
                };
            }
            if upgrade_requested || draining {
                let _ = response.headers.append_str("connection", "close");
            }
            let keep_alive = write_response(
                transport,
                &mut encoder,
                context,
                is_head,
                is_connect,
                response,
            )
            .await?;
            if !keep_alive || upgrade_requested || draining {
                return Ok(());
            }
            progress = decoder.poll().map_err(io::Error::other)?;
            continue;
        }

        let read = match shutdown {
            Some(shutdown) if shutdown.is_triggered() => {
                let deadline = *drain_deadline.get_or_insert_with(|| config.deadline());
                match read_or_deadline(transport, &mut buffer, deadline).await? {
                    Some(read) => read,
                    None => return Ok(()),
                }
            }
            Some(shutdown) => match read_or_shutdown(transport, &mut buffer, shutdown).await? {
                Some(read) => read,
                None => continue,
            },
            None => transport.read(&mut buffer).await?,
        };
        if read == 0 {
            return if pending_head.is_none() {
                Ok(())
            } else {
                Err(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "HTTP/1.1: соединение закрыто во время тела запроса",
                ))
            };
        }
        progress = decoder.feed(&buffer[..read]).map_err(io::Error::other)?;
    }
}

async fn serve_upgrade<T: Transport>(
    transport: &mut T,
    request: &RequestHead,
    upgrade: WebSocketUpgrade,
    early: Bytes,
) -> io::Result<()> {
    let raw = handshake_head(request);
    let handshake = match HandshakeRequest::parse(&raw) {
        Ok(handshake) => handshake,
        Err(error) => return write_rejection(transport, &error).await,
    };
    let options = HandshakeOptions {
        subprotocols: upgrade.config.subprotocols.clone(),
        require_subprotocol: upgrade.config.require_subprotocol,
        extensions: upgrade.config.limits.extensions,
    };
    let response = match handshake.accept(&options) {
        Ok(response) => response,
        Err(error) => return write_rejection(transport, &error).await,
    };
    let mut limits = upgrade.config.limits.clone();
    limits.extensions = *response.extensions();
    let codec = match WsCodec::new(Role::Server, limits) {
        Ok(codec) => codec,
        Err(_) => {
            return write_plain(
                transport,
                StatusCode::INTERNAL_SERVER_ERROR,
                "invalid websocket configuration",
            )
            .await
        }
    };
    transport.write_all(&response.to_bytes()).await?;
    crate::websocket::serve(transport, codec, early, upgrade.handler.as_ref()).await
}

fn handshake_head(head: &RequestHead) -> Vec<u8> {
    let mut output = Vec::with_capacity(256);
    output.extend_from_slice(head.method.as_bytes());
    output.push(b' ');
    output.extend_from_slice(&head.target);
    output.push(b' ');
    output.extend_from_slice(head.version.as_str().as_bytes());
    output.extend_from_slice(b"\r\n");
    for (name, value) in head.headers.iter() {
        output.extend_from_slice(name.as_bytes());
        output.extend_from_slice(b": ");
        output.extend_from_slice(value.as_bytes());
        output.extend_from_slice(b"\r\n");
    }
    output.extend_from_slice(b"\r\n");
    output
}

async fn write_rejection<T: Transport>(transport: &mut T, error: &WsError) -> io::Result<()> {
    let status = match error {
        WsError::Handshake(rejection) => rejection.status,
        _ => silent_ws::HttpStatus::BadRequest,
    };
    let response = HandshakeResponse::rejection(HandshakeRejection::new(
        status,
        "websocket handshake rejected",
    ));
    transport.write_all(&response.to_bytes()).await
}

async fn write_plain<T: Transport>(
    transport: &mut T,
    status: StatusCode,
    body: &str,
) -> io::Result<()> {
    let head = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: text/plain; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        status.as_u16(),
        status.reason_phrase(),
        body.len()
    );
    let mut output = Vec::with_capacity(head.len() + body.len());
    output.extend_from_slice(head.as_bytes());
    output.extend_from_slice(body.as_bytes());
    transport.write_all(&output).await
}

async fn write_response<T: Transport>(
    transport: &mut T,
    encoder: &mut ResponseEncoder,
    context: RequestContext,
    is_head: bool,
    is_connect: bool,
    response: Response,
) -> io::Result<bool> {
    encoder.reset(context);
    let mut head = ResponseHead::new(response.status);
    head.headers = response.headers;
    let length = response.body.len() as u64;
    encoder
        .start(head, BodyKind::Fixed(length))
        .map_err(io::Error::other)?;
    let send_body =
        response.status.allows_body() && !is_head && !(is_connect && response.status.is_success());
    if send_body && !response.body.is_empty() {
        encoder.write(response.body).map_err(io::Error::other)?;
    }
    encoder.finish(&Headers::new()).map_err(io::Error::other)?;
    let keep_alive = encoder.keep_alive();
    let segments = encoder.take_output();
    if segments.len() == 1 {
        if let Some(segment) = segments.first() {
            transport.write_all(segment).await?;
        }
        return Ok(keep_alive);
    }
    let mut combined = BytesMut::with_capacity(segments.iter().map(Bytes::len).sum());
    for segment in segments {
        combined.extend_from_slice(&segment);
    }
    transport.write_all(&combined).await?;
    Ok(keep_alive)
}
