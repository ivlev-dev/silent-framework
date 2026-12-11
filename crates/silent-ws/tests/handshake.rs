use silent_ws::{
    accept_key, HandshakeOptions, HandshakeRejection, HandshakeRequest, HttpStatus, WsError,
};
#[cfg(feature = "permessage-deflate")]
use silent_ws::{Extensions, PerMessageDeflateConfig};

const KEY: &str = "dGhlIHNhbXBsZSBub25jZQ==";

fn request_text() -> String {
    format!(
        "GET /chat HTTP/1.1\r\n\
         Host: server.example.com\r\n\
         Upgrade: websocket\r\n\
         Connection: keep-alive, Upgrade\r\n\
         Sec-WebSocket-Key: {KEY}\r\n\
         Origin: http://example.com\r\n\
         Sec-WebSocket-Protocol: chat, superchat\r\n\
         Sec-WebSocket-Version: 13\r\n\
         Sec-WebSocket-Extensions: permessage-deflate; client_max_window_bits\r\n\
         \r\n"
    )
}

fn parse(text: &str) -> Result<HandshakeRequest, WsError> {
    HandshakeRequest::parse(text.as_bytes())
}

fn parse_ok(text: &str) -> HandshakeRequest {
    parse(text).expect("handshake request should parse")
}

fn rejection(error: WsError) -> HandshakeRejection {
    match error {
        WsError::Handshake(rejection) => rejection,
        other => panic!("expected handshake rejection, got {other:?}"),
    }
}

#[test]
fn rfc_accept_key_vector() {
    assert_eq!(accept_key(KEY), "s3pPLMBiTxaQ9kYGzzhZRbK+xOo=");
}

#[test]
fn valid_handshake_produces_switching_protocols() {
    let request = parse_ok(&request_text());
    assert_eq!(request.method(), "GET");
    assert_eq!(request.target(), "/chat");
    assert_eq!(request.http_version(), "HTTP/1.1");
    assert_eq!(request.sec_websocket_key(), KEY);
    assert_eq!(request.subprotocols(), ["chat", "superchat"]);

    let response = request
        .accept(&HandshakeOptions::default())
        .expect("handshake should be accepted");
    assert_eq!(response.status(), HttpStatus::SwitchingProtocols);
    assert_eq!(response.status().code(), 101);
    assert_eq!(response.header("Upgrade"), Some("websocket"));
    assert_eq!(response.header("Connection"), Some("Upgrade"));
    assert_eq!(
        response.header("Sec-WebSocket-Accept"),
        Some("s3pPLMBiTxaQ9kYGzzhZRbK+xOo=")
    );
    assert_eq!(response.header("Sec-WebSocket-Protocol"), None);

    let bytes = response.to_bytes();
    let text = String::from_utf8(bytes).expect("response is ASCII");
    assert!(text.starts_with("HTTP/1.1 101 Switching Protocols\r\n"));
    assert!(text.ends_with("\r\n\r\n"));
}

#[test]
fn selects_subprotocol_by_server_preference() {
    let request = parse_ok(&request_text());
    let options = HandshakeOptions {
        subprotocols: vec!["superchat".to_owned(), "chat".to_owned()],
        ..HandshakeOptions::default()
    };
    let response = request.accept(&options).expect("handshake should pass");
    assert_eq!(response.header("Sec-WebSocket-Protocol"), Some("superchat"));

    let options = HandshakeOptions {
        subprotocols: vec!["chat".to_owned()],
        ..HandshakeOptions::default()
    };
    let response = request.accept(&options).expect("handshake should pass");
    assert_eq!(response.header("Sec-WebSocket-Protocol"), Some("chat"));
}

#[test]
fn rejects_when_required_subprotocol_is_missing() {
    let request = parse_ok(&request_text());
    let options = HandshakeOptions {
        subprotocols: vec!["binary".to_owned()],
        require_subprotocol: true,
        ..HandshakeOptions::default()
    };
    let error = request
        .accept(&options)
        .expect_err("handshake must be rejected");
    let rejection = rejection(error);
    assert_eq!(rejection.status, HttpStatus::BadRequest);
    let response = rejection.response().to_bytes();
    let text = String::from_utf8(response).expect("response is ASCII");
    assert!(text.starts_with("HTTP/1.1 400 Bad Request\r\n"));
}

#[test]
fn rejects_non_get_method() {
    let text = request_text().replace("GET /chat", "POST /chat");
    let error = parse(&text).expect_err("POST must be rejected");
    assert_eq!(rejection(error).status, HttpStatus::MethodNotAllowed);
}

#[test]
fn rejects_http_1_0() {
    let text = request_text().replace("HTTP/1.1", "HTTP/1.0");
    let error = parse(&text).expect_err("HTTP/1.0 must be rejected");
    assert_eq!(rejection(error).status, HttpStatus::BadRequest);
}

#[test]
fn rejects_missing_upgrade_header() {
    let text = request_text().replace("Upgrade: websocket\r\n", "");
    let error = parse(&text).expect_err("missing Upgrade must be rejected");
    assert_eq!(rejection(error).status, HttpStatus::BadRequest);
}

#[test]
fn rejects_missing_connection_upgrade_token() {
    let text = request_text().replace("keep-alive, Upgrade", "keep-alive");
    let error = parse(&text).expect_err("missing Connection token must be rejected");
    assert_eq!(rejection(error).status, HttpStatus::BadRequest);
}

#[test]
fn rejects_missing_key() {
    let text = request_text().replace(&format!("Sec-WebSocket-Key: {KEY}\r\n"), "");
    let error = parse(&text).expect_err("missing key must be rejected");
    assert_eq!(rejection(error).status, HttpStatus::BadRequest);
}

#[test]
fn rejects_invalid_base64_key() {
    let text = request_text().replace(KEY, "not-base64!");
    let error = parse(&text).expect_err("invalid key must be rejected");
    assert_eq!(rejection(error).status, HttpStatus::BadRequest);
}

#[test]
fn rejects_key_with_wrong_decoded_length() {
    let text = request_text().replace(KEY, "AAAAAAAAAAAAAAAAAAAA");
    let error = parse(&text).expect_err("wrong key length must be rejected");
    assert_eq!(rejection(error).status, HttpStatus::BadRequest);
}

#[test]
fn rejects_duplicate_key_header() {
    let text = request_text().replace(
        &format!("Sec-WebSocket-Key: {KEY}\r\n"),
        &format!("Sec-WebSocket-Key: {KEY}\r\nSec-WebSocket-Key: {KEY}\r\n"),
    );
    let error = parse(&text).expect_err("duplicate key must be rejected");
    assert_eq!(rejection(error).status, HttpStatus::BadRequest);
}

#[test]
fn rejects_missing_version() {
    let text = request_text().replace("Sec-WebSocket-Version: 13\r\n", "");
    let error = parse(&text).expect_err("missing version must be rejected");
    assert_eq!(rejection(error).status, HttpStatus::BadRequest);
}

#[test]
fn rejects_duplicate_version() {
    let text = request_text().replace(
        "Sec-WebSocket-Version: 13\r\n",
        "Sec-WebSocket-Version: 13\r\nSec-WebSocket-Version: 13\r\n",
    );
    let error = parse(&text).expect_err("duplicate version must be rejected");
    assert_eq!(rejection(error).status, HttpStatus::BadRequest);
}

#[test]
fn rejects_old_version_with_upgrade_required() {
    let text = request_text().replace("Sec-WebSocket-Version: 13", "Sec-WebSocket-Version: 8");
    let error = parse(&text).expect_err("version 8 must be rejected");
    let rejection = rejection(error);
    assert_eq!(rejection.status, HttpStatus::UpgradeRequired);
    let bytes = rejection.response().to_bytes();
    let text = String::from_utf8(bytes).expect("response is ASCII");
    assert!(text.starts_with("HTTP/1.1 426 Upgrade Required\r\n"));
    assert!(text.contains("Sec-WebSocket-Version: 13\r\n"));
}

#[test]
fn accepts_case_insensitive_header_names_and_token_values() {
    let text = format!(
        "GET / HTTP/1.1\r\n\
         host: example.com\r\n\
         upgrade: WebSocket\r\n\
         connection: keep-alive, UPGRADE\r\n\
         sec-websocket-key: {KEY}\r\n\
         sec-websocket-version: 13\r\n\
         \r\n"
    );
    let request = parse_ok(&text);
    assert_eq!(request.headers().get("HOST"), Some("example.com"));
    assert_eq!(
        request.headers().tokens("connection"),
        ["keep-alive", "UPGRADE"]
    );
}

#[test]
fn returns_incomplete_for_unfinished_head() {
    let error = parse("GET / HTTP/1.1\r\nUpgrade: websocket\r\n").expect_err("must be incomplete");
    assert_eq!(error, WsError::Incomplete);
}

#[test]
fn rejects_non_utf8_request_head() {
    let mut bytes = b"GET / HTTP/1.1\r\nX-Test: ".to_vec();
    bytes.push(0xFF);
    bytes.extend_from_slice(b"\r\n\r\n");
    let error = HandshakeRequest::parse(&bytes).expect_err("invalid UTF-8 must be rejected");
    assert_eq!(rejection(error).status, HttpStatus::BadRequest);
}

#[test]
fn parses_extension_offer() {
    let request = parse_ok(&request_text());
    assert!(request.offers_permessage_deflate());
    let offer = request
        .extensions()
        .iter()
        .find(|offer| offer.name == "permessage-deflate")
        .expect("extension offer");
    assert_eq!(offer.parameters.len(), 1);
    assert_eq!(offer.parameters[0].name, "client_max_window_bits");
    assert_eq!(offer.parameters[0].value, None);
}

#[cfg(feature = "permessage-deflate")]
#[test]
fn negotiates_permessage_deflate_with_offer_parameters() {
    let text = request_text().replace(
        "Sec-WebSocket-Extensions: permessage-deflate; client_max_window_bits\r\n",
        "Sec-WebSocket-Extensions: permessage-deflate; client_no_context_takeover; \
         server_no_context_takeover; client_max_window_bits=12; server_max_window_bits=10\r\n",
    );
    let request = parse_ok(&text);
    let options = HandshakeOptions {
        extensions: Extensions {
            permessage_deflate: Some(PerMessageDeflateConfig {
                server_max_window_bits: Some(9),
                client_max_window_bits: Some(11),
                server_no_context_takeover: false,
                client_no_context_takeover: false,
            }),
        },
        ..HandshakeOptions::default()
    };
    let response = request.accept(&options).expect("handshake should pass");
    assert_eq!(response.status(), HttpStatus::SwitchingProtocols);
    assert_eq!(
        response.header("Sec-WebSocket-Extensions"),
        Some(
            "permessage-deflate; server_max_window_bits=9; client_max_window_bits=11; \
             server_no_context_takeover; client_no_context_takeover"
        )
    );
    let negotiated = response
        .extensions()
        .permessage_deflate
        .expect("extension negotiated");
    assert_eq!(negotiated.server_max_window_bits, Some(9));
    assert_eq!(negotiated.client_max_window_bits, Some(11));
    assert!(negotiated.server_no_context_takeover);
    assert!(negotiated.client_no_context_takeover);
}

#[cfg(feature = "permessage-deflate")]
#[test]
fn negotiates_permessage_deflate_with_default_configuration() {
    let request = parse_ok(&request_text());
    let options = HandshakeOptions {
        extensions: Extensions {
            permessage_deflate: Some(PerMessageDeflateConfig::default()),
        },
        ..HandshakeOptions::default()
    };
    let response = request.accept(&options).expect("handshake should pass");
    assert_eq!(
        response.header("Sec-WebSocket-Extensions"),
        Some("permessage-deflate; client_max_window_bits=15")
    );
    let negotiated = response
        .extensions()
        .permessage_deflate
        .expect("extension negotiated");
    assert_eq!(negotiated.client_max_window_bits, Some(15));
    assert_eq!(negotiated.server_max_window_bits, None);
}

#[cfg(feature = "permessage-deflate")]
#[test]
fn does_not_advertise_client_window_bits_when_not_offered() {
    let text = request_text().replace(
        "Sec-WebSocket-Extensions: permessage-deflate; client_max_window_bits\r\n",
        "Sec-WebSocket-Extensions: permessage-deflate\r\n",
    );
    let request = parse_ok(&text);
    let options = HandshakeOptions {
        extensions: Extensions {
            permessage_deflate: Some(PerMessageDeflateConfig {
                client_max_window_bits: Some(9),
                ..PerMessageDeflateConfig::default()
            }),
        },
        ..HandshakeOptions::default()
    };
    let response = request.accept(&options).expect("handshake should pass");
    assert_eq!(
        response.header("Sec-WebSocket-Extensions"),
        Some("permessage-deflate")
    );
    let negotiated = response
        .extensions()
        .permessage_deflate
        .expect("extension negotiated");
    assert_eq!(negotiated.client_max_window_bits, None);
}

#[cfg(feature = "permessage-deflate")]
#[test]
fn declines_invalid_permessage_deflate_offers() {
    let invalid = [
        "permessage-deflate; unknown_parameter",
        "permessage-deflate; client_max_window_bits; client_max_window_bits",
        "permessage-deflate; server_max_window_bits=7",
        "permessage-deflate; server_max_window_bits=16",
        "permessage-deflate; server_max_window_bits",
        "permessage-deflate; client_max_window_bits=09",
        "permessage-deflate; server_no_context_takeover=1",
        "permessage-deflate; client_no_context_takeover; client_no_context_takeover",
    ];
    let options = HandshakeOptions {
        extensions: Extensions {
            permessage_deflate: Some(PerMessageDeflateConfig::default()),
        },
        ..HandshakeOptions::default()
    };
    for offer in invalid {
        let text = request_text().replace(
            "Sec-WebSocket-Extensions: permessage-deflate; client_max_window_bits\r\n",
            &format!("Sec-WebSocket-Extensions: {offer}\r\n"),
        );
        let request = parse_ok(&text);
        let response = request
            .accept(&options)
            .unwrap_or_else(|error| panic!("handshake must still pass for {offer}: {error}"));
        assert_eq!(response.status(), HttpStatus::SwitchingProtocols);
        assert_eq!(
            response.header("Sec-WebSocket-Extensions"),
            None,
            "offer must be declined: {offer}"
        );
        assert!(response.extensions().is_empty(), "offer: {offer}");
    }
}

#[cfg(feature = "permessage-deflate")]
#[test]
fn rejects_invalid_server_permessage_deflate_configuration() {
    let request = parse_ok(&request_text());
    for config in [
        PerMessageDeflateConfig {
            server_max_window_bits: Some(7),
            ..PerMessageDeflateConfig::default()
        },
        PerMessageDeflateConfig {
            client_max_window_bits: Some(16),
            ..PerMessageDeflateConfig::default()
        },
    ] {
        let options = HandshakeOptions {
            extensions: Extensions {
                permessage_deflate: Some(config),
            },
            ..HandshakeOptions::default()
        };
        let error = request
            .accept(&options)
            .expect_err("invalid configuration must be rejected");
        assert!(matches!(error, WsError::InvalidConfig(_)), "{error:?}");
    }
}

#[test]
fn ignores_unrequested_extension_offers() {
    let text = request_text().replace(
        "Sec-WebSocket-Extensions: permessage-deflate; client_max_window_bits\r\n",
        "",
    );
    let request = parse_ok(&text);
    assert!(!request.offers_permessage_deflate());
    let response = request
        .accept(&HandshakeOptions::default())
        .expect("handshake should pass");
    assert_eq!(response.header("Sec-WebSocket-Extensions"), None);
}

#[test]
fn request_accept_matches_response_accept() {
    let request = parse_ok(&request_text());
    let options = HandshakeOptions {
        subprotocols: vec!["chat".to_owned()],
        ..HandshakeOptions::default()
    };
    let from_request = request.accept(&options).expect("accepted");
    let from_response = silent_ws::HandshakeResponse::accept(&request, &options).expect("accepted");
    assert_eq!(from_request, from_response);
}
