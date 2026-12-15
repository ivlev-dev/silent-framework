use std::io;
use std::time::Instant;

use bytes::Bytes;
use silent_http::{
    BodyKind, Headers, Method, Progress, RequestContext, RequestDecoder, RequestHead,
    ResponseEncoder, ResponseHead, StatusCode, Version,
};
use silent_ws::{
    HandshakeOptions, HandshakeRejection, HandshakeRequest, HandshakeResponse, Role, WsCodec,
    WsError,
};

use crate::drain::{read_buf_or_deadline, read_buf_or_shutdown};
use crate::service::{Request, Response, Service, WebSocketUpgrade};
use crate::shutdown::{Shutdown, ShutdownConfig};
use crate::transport::Transport;

const READ_CHUNK: usize = 16 * 1024;
const MAX_WRITE_PARTS: usize = 8;
const INLINE_BODY_MAX: usize = 512;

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

pub(crate) async fn serve_inner<T: Transport, S: Service>(
    transport: &mut T,
    service: &S,
    limits: silent_http::Limits,
    shutdown: Option<&Shutdown>,
    config: &ShutdownConfig,
) -> io::Result<()> {
    let mut decoder = RequestDecoder::with_limits(limits);
    let mut encoder = ResponseEncoder::new(RequestContext::new(Method::Get, Version::Http11));
    let mut output: Vec<Bytes> = Vec::new();
    let mut pending_head: Option<RequestHead> = None;
    let mut pending_body = Vec::new();
    let mut continue_sent = false;
    let mut drain_deadline: Option<Instant> = None;
    let mut progress = Progress::default();
    decoder.poll_into(&mut progress).map_err(io::Error::other)?;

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
                let _ = write_response(
                    transport,
                    &mut encoder,
                    &mut output,
                    context,
                    is_head,
                    true,
                    response,
                )
                .await;
                return Ok(());
            }
            pending_head = Some(head);
        }

        if !progress.body.is_empty() {
            for chunk in progress.body.drain(..) {
                pending_body.extend_from_slice(&chunk);
            }
        }

        if progress.complete {
            let head = pending_head
                .take()
                .ok_or_else(|| io::Error::other("HTTP/1.1: тело без head"))?;
            let body = if pending_body.is_empty() {
                Bytes::new()
            } else {
                Bytes::from(std::mem::take(&mut pending_body))
            };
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
                    Some(head) => Box::pin(serve_upgrade(transport, &head, upgrade, early)).await,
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
            let keep_alive = if response.stream.is_some() {
                write_stream_response(
                    transport,
                    &mut encoder,
                    &mut output,
                    context,
                    is_head,
                    is_connect,
                    response,
                )
                .await?
            } else {
                let outcome = write_fixed_sync(
                    transport,
                    &mut encoder,
                    context,
                    is_head,
                    is_connect,
                    response,
                )?;
                finish_fixed(transport, &mut encoder, outcome).await?
            };
            if !keep_alive || upgrade_requested || draining {
                return Ok(());
            }
            if decoder.buffered() == 0 {
                progress.reset();
            } else {
                decoder.poll_into(&mut progress).map_err(io::Error::other)?;
            }
            continue;
        }

        let read = match shutdown {
            Some(shutdown) if shutdown.is_triggered() => {
                let deadline = *drain_deadline.get_or_insert_with(|| config.deadline());
                match read_buf_or_deadline(transport, decoder.read_buffer(), READ_CHUNK, deadline)
                    .await?
                {
                    Some(read) => read,
                    None => return Ok(()),
                }
            }
            Some(shutdown) => {
                match read_buf_or_shutdown(transport, decoder.read_buffer(), READ_CHUNK, shutdown)
                    .await?
                {
                    Some(read) => read,
                    None => continue,
                }
            }
            None => {
                if let Some(read) =
                    transport.try_read_buf_limited(decoder.read_buffer(), READ_CHUNK)?
                {
                    read
                } else {
                    transport
                        .read_buf_limited(decoder.read_buffer(), READ_CHUNK)
                        .await?
                }
            }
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
        decoder.poll_into(&mut progress).map_err(io::Error::other)?;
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

enum FixedWrite {
    Done(bool),
    Pending { keep_alive: bool, written: usize },
}

fn write_fixed_sync<T: Transport>(
    transport: &mut T,
    encoder: &mut ResponseEncoder,
    context: RequestContext,
    is_head: bool,
    is_connect: bool,
    response: Response,
) -> io::Result<FixedWrite> {
    encoder.reset(context);
    let Response {
        status,
        headers,
        body,
        ..
    } = response;
    let head = ResponseHead {
        version: Version::Http11,
        status,
        reason: None,
        headers,
    };
    let send_body = status.allows_body() && !is_head && !(is_connect && status.is_success());
    let length = body.len() as u64;
    encoder
        .start(head, BodyKind::Fixed(length))
        .map_err(io::Error::other)?;
    if send_body && !body.is_empty() {
        if body.len() <= INLINE_BODY_MAX {
            encoder.write_inline(&body).map_err(io::Error::other)?;
        } else {
            encoder.write(body).map_err(io::Error::other)?;
        }
    }
    encoder.finish(&Headers::new()).map_err(io::Error::other)?;
    let keep_alive = encoder.keep_alive();
    if let Some((head, body)) = encoder.fixed_output() {
        if body.is_empty() {
            return match transport.try_write_all(head)? {
                Some(written) if written == head.len() => Ok(FixedWrite::Done(keep_alive)),
                Some(written) => Ok(FixedWrite::Pending {
                    keep_alive,
                    written,
                }),
                None => Ok(FixedWrite::Pending {
                    keep_alive,
                    written: 0,
                }),
            };
        }
        if body.len() + usize::from(!head.is_empty()) <= MAX_WRITE_PARTS {
            let mut parts: [&[u8]; MAX_WRITE_PARTS] = [&[]; MAX_WRITE_PARTS];
            let mut count = 0usize;
            let mut total = 0usize;
            if !head.is_empty() {
                parts[count] = head;
                count += 1;
                total += head.len();
            }
            for segment in body {
                if !segment.is_empty() {
                    parts[count] = segment;
                    count += 1;
                    total += segment.len();
                }
            }
            if count > 0 {
                if let Some(written) = transport.try_write_all_vectored(&parts[..count])? {
                    if written == total {
                        return Ok(FixedWrite::Done(keep_alive));
                    }
                    return Ok(FixedWrite::Pending {
                        keep_alive,
                        written,
                    });
                }
            }
        }
    }
    Ok(FixedWrite::Pending {
        keep_alive,
        written: 0,
    })
}

async fn finish_fixed<T: Transport>(
    transport: &mut T,
    encoder: &mut ResponseEncoder,
    outcome: FixedWrite,
) -> io::Result<bool> {
    match outcome {
        FixedWrite::Done(keep_alive) => Ok(keep_alive),
        FixedWrite::Pending {
            keep_alive,
            written,
        } => {
            let (head, body) = encoder
                .fixed_output()
                .ok_or_else(|| io::Error::other("HTTP/1.1: отсутствует буфер ответа"))?;
            if written == 0 {
                write_parts(transport, head, body).await?;
            } else if written < head.len() {
                transport.write_all(&head[written..]).await?;
                if !body.is_empty() {
                    write_parts(transport, b"", body).await?;
                }
            } else {
                let mut skip = written - head.len();
                let mut start = 0usize;
                while start < body.len() && skip >= body[start].len() {
                    skip -= body[start].len();
                    start += 1;
                }
                if start < body.len() {
                    if skip == 0 {
                        write_parts(transport, b"", &body[start..]).await?;
                    } else {
                        transport.write_all(&body[start][skip..]).await?;
                        write_parts(transport, b"", &body[start + 1..]).await?;
                    }
                }
            }
            Ok(keep_alive)
        }
    }
}

async fn write_response<T: Transport>(
    transport: &mut T,
    encoder: &mut ResponseEncoder,
    output: &mut Vec<Bytes>,
    context: RequestContext,
    is_head: bool,
    is_connect: bool,
    response: Response,
) -> io::Result<bool> {
    if response.stream.is_some() {
        return write_stream_response(
            transport, encoder, output, context, is_head, is_connect, response,
        )
        .await;
    }
    let outcome = write_fixed_sync(transport, encoder, context, is_head, is_connect, response)?;
    finish_fixed(transport, encoder, outcome).await
}

async fn write_stream_response<T: Transport>(
    transport: &mut T,
    encoder: &mut ResponseEncoder,
    output: &mut Vec<Bytes>,
    context: RequestContext,
    is_head: bool,
    is_connect: bool,
    response: Response,
) -> io::Result<bool> {
    encoder.reset(context);
    let Response {
        status,
        headers,
        stream,
        ..
    } = response;
    let head = ResponseHead {
        version: Version::Http11,
        status,
        reason: None,
        headers,
    };
    let send_body = status.allows_body() && !is_head && !(is_connect && status.is_success());
    let Some(mut stream) = stream else {
        return Err(io::Error::other("HTTP/1.1: отсутствует потоковый ответ"));
    };
    let plan = if send_body {
        BodyKind::Chunked
    } else {
        BodyKind::None
    };
    encoder.start(head, plan).map_err(io::Error::other)?;
    output.clear();
    encoder.take_output_into(output);
    write_parts(transport, &[], output).await?;
    if send_body {
        loop {
            match stream.next().await {
                Some(Ok(chunk)) => {
                    if chunk.is_empty() {
                        continue;
                    }
                    encoder.write(chunk).map_err(io::Error::other)?;
                    output.clear();
                    encoder.take_output_into(output);
                    write_parts(transport, &[], output).await?;
                }
                Some(Err(error)) => return Err(io::Error::new(error.kind(), error)),
                None => break,
            }
        }
    }
    encoder.finish(&Headers::new()).map_err(io::Error::other)?;
    let keep_alive = encoder.keep_alive();
    output.clear();
    encoder.take_output_into(output);
    write_parts(transport, &[], output).await?;
    Ok(keep_alive)
}

async fn write_parts<T: Transport>(
    transport: &mut T,
    head: &[u8],
    body: &[Bytes],
) -> io::Result<()> {
    if body.is_empty() {
        if head.is_empty() {
            return Ok(());
        }
        return transport.write_all(head).await;
    }
    if head.is_empty() && body.len() == 1 {
        if body[0].is_empty() {
            return Ok(());
        }
        return transport.write_all(&body[0]).await;
    }
    if body.len() + 1 > MAX_WRITE_PARTS {
        if !head.is_empty() {
            transport.write_all(head).await?;
        }
        for segment in body {
            transport.write_all(segment).await?;
        }
        return Ok(());
    }
    let mut parts: [&[u8]; MAX_WRITE_PARTS] = [&[]; MAX_WRITE_PARTS];
    let mut count = 0usize;
    if !head.is_empty() {
        parts[count] = head;
        count += 1;
    }
    for segment in body {
        if !segment.is_empty() {
            parts[count] = segment;
            count += 1;
        }
    }
    if count == 0 {
        return Ok(());
    }
    if count == 1 {
        return transport.write_all(parts[0]).await;
    }
    transport.write_vectored_all(&parts[..count]).await
}
