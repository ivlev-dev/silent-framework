use bytes::Bytes;
use silent_http::{
    BodyKind, Headers, HttpError, Method, Progress, RequestDecoder, RequestHead, StatusCode,
    Version,
};

fn collect(progress: &Progress, head: &mut Option<RequestHead>, body: &mut Vec<Bytes>) -> bool {
    if let Some(parsed) = progress.head.clone() {
        *head = Some(parsed);
    }
    body.extend(progress.body.iter().cloned());
    progress.complete
}

fn parse(input: &[u8]) -> (RequestDecoder, RequestHead, Vec<Bytes>, Option<Headers>) {
    let mut decoder = RequestDecoder::new();
    let progress = decoder.feed(input).expect("request must parse");
    let head = progress.head.clone().expect("head must be parsed");
    (
        decoder,
        head,
        progress.body.clone(),
        progress.trailers.clone(),
    )
}

#[test]
fn parses_simple_get() {
    let input = b"GET /hello?x=1 HTTP/1.1\r\nHost: example.com\r\nUser-Agent: test\r\n\r\n";
    let (decoder, head, body, trailers) = parse(input);

    assert_eq!(head.method, Method::Get);
    assert_eq!(head.target, Bytes::from_static(b"/hello?x=1"));
    assert_eq!(head.path(), b"/hello");
    assert_eq!(head.version, Version::Http11);
    assert_eq!(
        head.headers.get_str("host").expect("host").as_bytes(),
        b"example.com"
    );
    assert_eq!(
        head.headers.get_str("user-agent").expect("ua").as_bytes(),
        b"test"
    );
    assert_eq!(head.body, BodyKind::None);
    assert!(head.is_keep_alive());
    assert!(!head.expects_continue());
    assert!(body.is_empty());
    assert!(trailers.is_none());
    assert_eq!(decoder.buffered(), 0);
}

#[test]
fn parses_fixed_body() {
    let input = b"POST /submit HTTP/1.1\r\nHost: a\r\nContent-Length: 11\r\n\r\nhello world";
    let mut decoder = RequestDecoder::new();
    let progress = decoder.feed(input).expect("request must parse");

    assert!(progress.complete);
    assert_eq!(
        progress.head.as_ref().expect("head").body,
        BodyKind::Fixed(11)
    );
    assert_eq!(progress.body_bytes(), Bytes::from_static(b"hello world"));
    assert_eq!(decoder.buffered(), 0);
}

#[test]
fn parses_chunked_body_with_extensions_and_trailers() {
    let input = b"POST /chunk HTTP/1.1\r\nHost: a\r\nTransfer-Encoding: chunked\r\n\r\n\
5;name=value\r\nhello\r\n6\r\n world\r\n0\r\nX-Trace: abc\r\n\r\n";
    let (decoder, head, body, trailers) = parse(input);

    assert_eq!(head.body, BodyKind::Chunked);
    let merged: Vec<u8> = body.iter().flat_map(|part| part.iter().copied()).collect();
    assert_eq!(merged, b"hello world");
    let trailers = trailers.expect("trailers");
    assert_eq!(
        trailers.get_str("x-trace").expect("x-trace").as_bytes(),
        b"abc"
    );
    assert_eq!(decoder.buffered(), 0);
}

#[test]
fn keep_alive_rules() {
    let (_, head, _, _) = parse(b"GET / HTTP/1.1\r\nHost: a\r\n\r\n");
    assert!(head.is_keep_alive());

    let (_, head, _, _) = parse(b"GET / HTTP/1.1\r\nHost: a\r\nConnection: close\r\n\r\n");
    assert!(!head.is_keep_alive());

    let (_, head, _, _) = parse(b"GET / HTTP/1.0\r\n\r\n");
    assert!(!head.is_keep_alive());

    let (_, head, _, _) = parse(b"GET / HTTP/1.0\r\nConnection: keep-alive\r\n\r\n");
    assert!(head.is_keep_alive());

    let (_, head, _, _) = parse(
        b"GET / HTTP/1.1\r\nHost: a\r\nConnection: Keep-Alive, Upgrade\r\nUpgrade: h2c\r\n\r\n",
    );
    assert!(head.is_keep_alive());
    assert!(head.is_upgrade());
}

#[test]
fn pipelining_returns_messages_one_by_one() {
    let input = b"GET /one HTTP/1.1\r\nHost: a\r\n\r\nGET /two HTTP/1.1\r\nHost: b\r\n\r\n";
    let mut decoder = RequestDecoder::new();

    let first = decoder.feed(input).expect("first request");
    assert_eq!(
        first.head.as_ref().expect("first head").target,
        Bytes::from_static(b"/one")
    );
    assert!(first.complete);

    let second = decoder.poll().expect("second request");
    assert_eq!(
        second.head.as_ref().expect("second head").target,
        Bytes::from_static(b"/two")
    );
    assert!(second.complete);

    let pending = decoder.poll().expect("pending");
    assert!(pending.is_pending());
    assert_eq!(decoder.buffered(), 0);

    let third = decoder
        .feed(b"GET /three HTTP/1.1\r\nHost: c\r\n\r\n")
        .expect("third request");
    assert_eq!(
        third.head.as_ref().expect("third head").target,
        Bytes::from_static(b"/three")
    );
    assert!(third.complete);
}

#[test]
fn pipelining_with_bodies() {
    let input = b"POST /a HTTP/1.1\r\nHost: a\r\nContent-Length: 1\r\n\r\nX\
POST /b HTTP/1.1\r\nHost: b\r\nContent-Length: 2\r\n\r\nYZ";
    let mut decoder = RequestDecoder::new();

    let first = decoder.feed(input).expect("first");
    assert_eq!(first.body_bytes(), Bytes::from_static(b"X"));
    assert!(first.complete);

    let second = decoder.poll().expect("second");
    assert_eq!(second.body_bytes(), Bytes::from_static(b"YZ"));
    assert!(second.complete);
    assert_eq!(decoder.buffered(), 0);
}

#[test]
fn expect_continue_is_exposed() {
    let input =
        b"POST /upload HTTP/1.1\r\nHost: a\r\nExpect: 100-continue\r\nContent-Length: 0\r\n\r\n";
    let (_, head, _, _) = parse(input);
    assert!(head.expects_continue());
}

#[test]
fn connect_switches_to_tunnel() {
    let input =
        b"CONNECT example.com:443 HTTP/1.1\r\nHost: example.com:443\r\n\r\nTLS-CLIENT-HELLO";
    let mut decoder = RequestDecoder::new();
    let progress = decoder.feed(input).expect("connect");

    assert!(progress.complete);
    assert!(progress.head.as_ref().expect("head").is_connect());
    assert!(decoder.is_tunnel());
    assert_eq!(
        decoder.take_remaining(),
        Bytes::from_static(b"TLS-CLIENT-HELLO")
    );
}

#[test]
fn upgrade_switches_to_tunnel() {
    let input = b"GET /ws HTTP/1.1\r\nHost: a\r\nConnection: Upgrade\r\nUpgrade: websocket\r\n\r\nraw-bytes";
    let mut decoder = RequestDecoder::new();
    let progress = decoder.feed(input).expect("upgrade");

    assert!(progress.complete);
    let head = progress.head.as_ref().expect("head");
    assert!(head.is_upgrade());
    assert!(head.is_tunnel_candidate());
    assert!(decoder.is_tunnel());
    assert_eq!(decoder.take_remaining(), Bytes::from_static(b"raw-bytes"));
}

#[test]
fn feeding_after_tunnel_is_rejected() {
    let mut decoder = RequestDecoder::new();
    decoder
        .feed(b"CONNECT a:443 HTTP/1.1\r\nHost: a:443\r\n\r\n")
        .expect("connect");
    assert!(decoder.is_tunnel());
    assert!(matches!(
        decoder.feed(b"early-bytes"),
        Err(HttpError::TunnelActive)
    ));
    assert_eq!(decoder.buffered(), 0);
    assert!(decoder.feed(b"").expect("empty feed").is_pending());
}

#[test]
fn head_request_without_body() {
    let input = b"HEAD / HTTP/1.1\r\nHost: a\r\n\r\n";
    let (decoder, head, body, _) = parse(input);
    assert_eq!(head.method, Method::Head);
    assert_eq!(head.body, BodyKind::None);
    assert!(body.is_empty());
    assert_eq!(decoder.buffered(), 0);
}

#[test]
fn custom_method_and_target_forms() {
    let (_, head, _, _) = parse(b"PURGE /cache HTTP/1.1\r\nHost: a\r\n\r\n");
    assert_eq!(head.method.as_str(), "PURGE");
    assert!(matches!(head.method, Method::Other(_)));

    let (_, head, _, _) =
        parse(b"GET http://example.com/a?b=c HTTP/1.1\r\nHost: example.com\r\n\r\n");
    assert_eq!(head.target, Bytes::from_static(b"http://example.com/a?b=c"));

    let (_, head, _, _) = parse(b"OPTIONS * HTTP/1.1\r\nHost: a\r\n\r\n");
    assert_eq!(head.target, Bytes::from_static(b"*"));
}

#[test]
fn http10_without_host_is_allowed() {
    let limits = silent_http::Limits {
        require_host: false,
        ..silent_http::Limits::default()
    };
    let mut decoder = RequestDecoder::with_limits(limits);
    let progress = decoder
        .feed(b"GET / HTTP/1.1\r\n\r\n")
        .expect("host optional");
    assert!(progress.complete);
}

#[test]
fn collect_across_multiple_feeds() {
    let mut decoder = RequestDecoder::new();
    let mut head = None;
    let mut body = Vec::new();
    let mut complete = false;

    for chunk in [
        &b"POST /x HTTP/1.1\r\nHo"[..],
        &b"st: a\r\nContent-Le"[..],
        &b"ngth: 3\r\n\r\nab"[..],
        &b"c"[..],
    ] {
        let progress = decoder.feed(chunk).expect("chunk");
        complete |= collect(&progress, &mut head, &mut body);
    }

    assert!(complete);
    assert_eq!(head.expect("head").method, Method::Post);
    let merged: Vec<u8> = body.iter().flat_map(|part| part.iter().copied()).collect();
    assert_eq!(merged, b"abc");
    assert_eq!(decoder.buffered(), 0);
}

#[test]
fn reuses_identical_head_without_hiding_different_requests() {
    let mut decoder = RequestDecoder::new();
    let first = b"GET /a HTTP/1.1\r\nHost: x\r\n\r\n";
    let second = b"GET /b HTTP/1.1\r\nHost: x\r\n\r\n";

    for _ in 0..2 {
        let progress = decoder.feed(first).expect("first request must parse");
        let head = progress.head.expect("head");
        assert_eq!(head.target, Bytes::from_static(b"/a"));
        assert_eq!(head.headers.get_str("host").expect("host").as_bytes(), b"x");
        assert!(progress.complete);
    }

    for _ in 0..2 {
        let progress = decoder.feed(second).expect("second request must parse");
        let head = progress.head.expect("head");
        assert_eq!(head.target, Bytes::from_static(b"/b"));
        assert!(progress.complete);
    }
    assert_eq!(decoder.buffered(), 0);
}

#[test]
fn special_header_index_keeps_unknown_headers() {
    let mut headers = Headers::new();
    headers
        .append_str("X-Custom", "value")
        .expect("custom header");
    headers
        .append_str("Connection", "close")
        .expect("connection header");

    assert_eq!(
        headers.get_str("x-custom").expect("custom").as_bytes(),
        b"value"
    );
    assert!(headers.contains_str("x-custom"));
    assert_eq!(headers.count_str("x-custom"), 1);

    headers.remove_str("x-custom");
    assert!(headers.get_str("x-custom").is_none());
    assert!(headers.get_str("connection").is_some());
}

#[test]
fn status_code_helpers() {
    assert_eq!(StatusCode::OK.as_u16(), 200);
    assert_eq!(StatusCode::OK.reason_phrase(), "OK");
    assert!(!StatusCode::NO_CONTENT.allows_body());
    assert!(!StatusCode::NOT_MODIFIED.allows_body());
    assert!(StatusCode::OK.allows_body());
    assert_eq!(StatusCode::from_u16(99), None);
    assert_eq!(StatusCode::from_u16(1000), None);
    assert!(StatusCode::from_u16(599).is_some());
}
