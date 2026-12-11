#![cfg(feature = "permessage-deflate")]

mod common;

use std::io::Write;

use common::{client_frame, raw_frame, CLIENT_MASK};
use silent_ws::{
    parse_header, CloseCode, CloseFrame, Event, Extensions, OpCode, PerMessageDeflateConfig,
    ProtocolError, Role, WsCodec, WsConfig, WsError,
};

fn pmd(
    server_max_window_bits: Option<u8>,
    client_max_window_bits: Option<u8>,
    server_no_context_takeover: bool,
    client_no_context_takeover: bool,
) -> PerMessageDeflateConfig {
    PerMessageDeflateConfig {
        server_max_window_bits,
        client_max_window_bits,
        server_no_context_takeover,
        client_no_context_takeover,
    }
}

fn config(pmd: PerMessageDeflateConfig) -> WsConfig {
    WsConfig {
        extensions: Extensions {
            permessage_deflate: Some(pmd),
        },
        ..WsConfig::default()
    }
}

fn pair(pmd: PerMessageDeflateConfig) -> (WsCodec, WsCodec) {
    let client = WsCodec::new(Role::Client, config(pmd)).expect("client codec");
    let server = WsCodec::new(Role::Server, config(pmd)).expect("server codec");
    (client, server)
}

fn deflate(input: &[u8]) -> Vec<u8> {
    let mut encoder =
        flate2::write::DeflateEncoder::new(Vec::new(), flate2::Compression::default());
    encoder.write_all(input).expect("write");
    encoder.finish().expect("finish")
}

fn frame_payload_len(wire: &[u8]) -> usize {
    let (header, _) = parse_header(wire).expect("header");
    usize::try_from(header.payload_len).expect("payload length")
}

#[test]
fn text_and_binary_roundtrip_through_compression() {
    let (mut client, mut server) = pair(pmd(None, None, false, false));
    let text = "silent-framework permessage-deflate ".repeat(8);
    let wire = client.encode_text(&text).expect("encode text");
    let (header, _) = parse_header(&wire).expect("header");
    assert!(header.rsv1, "text message must be compressed");
    assert_eq!(
        server.feed(&wire).expect("decode text"),
        vec![Event::Text(text)]
    );

    let binary = (0..512u16).map(|value| value as u8).collect::<Vec<_>>();
    let wire = client.encode_binary(&binary).expect("encode binary");
    let (header, _) = parse_header(&wire).expect("header");
    assert!(header.rsv1, "binary message must be compressed");
    assert_eq!(
        server.feed(&wire).expect("decode binary"),
        vec![Event::Binary(binary)]
    );
}

#[test]
fn server_to_client_compression_roundtrip() {
    let (mut client, mut server) = pair(pmd(None, None, false, false));
    let text = "server to client ".repeat(32);
    let wire = server.encode_text(&text).expect("encode");
    let (header, _) = parse_header(&wire).expect("header");
    assert!(header.rsv1);
    assert!(!header.masked);
    assert_eq!(client.feed(&wire).expect("decode"), vec![Event::Text(text)]);
}

#[test]
fn uncompressed_messages_still_roundtrip_when_negotiated() {
    let (mut client, mut server) = pair(pmd(None, None, false, false));
    let wire = client.encode_binary(&[1, 2, 3, 4]).expect("encode");
    let (header, _) = parse_header(&wire).expect("header");
    assert!(header.rsv1);
    let plain = raw_frame(true, false, OpCode::Text, b"plain", Some(CLIENT_MASK));
    assert_eq!(
        server.feed(&plain).expect("decode plain"),
        vec![Event::Text("plain".to_owned())]
    );
    assert_eq!(
        server.feed(&wire).expect("decode compressed"),
        vec![Event::Binary(vec![1, 2, 3, 4])]
    );
}

#[test]
fn empty_messages_are_not_compressed() {
    let (mut client, mut server) = pair(pmd(None, None, false, false));
    for message in ["", "x"] {
        let wire = client.encode_text(message).expect("encode");
        let (header, _) = parse_header(&wire).expect("header");
        assert_eq!(header.rsv1, !message.is_empty());
        assert_eq!(
            server.feed(&wire).expect("decode"),
            vec![Event::Text(message.to_owned())]
        );
    }

    let compressed_empty = raw_frame(true, true, OpCode::Text, &[0x00], Some(CLIENT_MASK));
    assert_eq!(
        server
            .feed(&compressed_empty)
            .expect("decode compressed empty"),
        vec![Event::Text(String::new())]
    );

    let wire = client.encode_binary(&[]).expect("encode");
    let (header, _) = parse_header(&wire).expect("header");
    assert!(!header.rsv1);
    assert_eq!(
        server.feed(&wire).expect("decode"),
        vec![Event::Binary(Vec::new())]
    );
}

#[test]
fn context_takeover_reduces_repeated_message_size() {
    let text = "abcdefghij".repeat(256);

    let second_with_takeover = {
        let (mut client, _) = pair(pmd(None, None, false, false));
        client.encode_text(&text).expect("first");
        let wire = client.encode_text(&text).expect("second");
        frame_payload_len(&wire)
    };
    let second_without_takeover = {
        let (mut client, _) = pair(pmd(None, None, false, true));
        client.encode_text(&text).expect("first");
        let wire = client.encode_text(&text).expect("second");
        frame_payload_len(&wire)
    };

    assert!(
        second_with_takeover < second_without_takeover,
        "takeover={second_with_takeover} independent={second_without_takeover}"
    );
}

#[test]
fn context_takeover_roundtrips_multiple_messages() {
    for take_over in [false, true] {
        let (mut client, mut server) = pair(pmd(None, None, false, !take_over));
        for index in 0..16 {
            let text = format!("message {index} {}", "payload ".repeat(64));
            let wire = client.encode_text(&text).expect("encode");
            assert_eq!(server.feed(&wire).expect("decode"), vec![Event::Text(text)]);
        }
    }
}

#[test]
fn roundtrips_every_negotiated_window_bits_value() {
    for bits in 8u8..=15 {
        let (mut client, mut server) = pair(pmd(Some(bits), Some(bits), false, false));
        let text = "window bits ".repeat(200);
        let wire = client.encode_text(&text).expect("encode");
        assert_eq!(
            server.feed(&wire).expect("decode"),
            vec![Event::Text(text)],
            "window bits {bits}"
        );
    }
}

#[test]
fn fragmented_compressed_messages_set_rsv1_only_on_first_frame() {
    let mut client_config = config(pmd(None, None, false, false));
    client_config.fragment_size = 8;
    let mut client = WsCodec::new(Role::Client, client_config).expect("client");
    let mut server =
        WsCodec::new(Role::Server, config(pmd(None, None, false, false))).expect("server");

    let text = "fragmented compressed payload ".repeat(64);
    let wire = client.encode_text(&text).expect("encode");
    let mut offset = 0;
    let mut frames = Vec::new();
    while offset < wire.len() {
        let (header, header_len) = parse_header(&wire[offset..]).expect("header");
        frames.push(header);
        offset += header_len + usize::try_from(header.payload_len).expect("length");
    }
    assert!(frames.len() > 1, "expected fragmentation");
    assert!(frames[0].rsv1);
    assert_eq!(frames[0].opcode, OpCode::Text);
    for header in &frames[1..] {
        assert!(!header.rsv1);
        assert_eq!(header.opcode, OpCode::Continuation);
    }
    assert_eq!(server.feed(&wire).expect("decode"), vec![Event::Text(text)]);
}

#[test]
fn fragmented_compressed_message_decodes_byte_by_byte() {
    let mut client_config = config(pmd(None, None, false, false));
    client_config.fragment_size = 8;
    let mut client = WsCodec::new(Role::Client, client_config).expect("client");
    let mut server =
        WsCodec::new(Role::Server, config(pmd(None, None, false, false))).expect("server");

    let text = "byte by byte compressed ".repeat(32);
    let wire = client.encode_text(&text).expect("encode");
    let mut events = Vec::new();
    for byte in &wire {
        events.extend(server.feed(std::slice::from_ref(byte)).expect("decode"));
    }
    assert_eq!(events, vec![Event::Text(text)]);
}

#[test]
fn ping_pong_and_close_are_never_compressed() {
    let (mut client, mut server) = pair(pmd(None, None, false, false));
    let ping = client.encode_ping(b"ping").expect("ping");
    let (header, _) = parse_header(&ping).expect("header");
    assert!(!header.rsv1);
    assert_eq!(
        server.feed(&ping).expect("decode"),
        vec![Event::Ping(b"ping".to_vec())]
    );

    let pong = server.encode_pong(b"pong").expect("pong");
    let (header, _) = parse_header(&pong).expect("header");
    assert!(!header.rsv1);
    assert_eq!(
        client.feed(&pong).expect("decode"),
        vec![Event::Pong(b"pong".to_vec())]
    );

    let close = client
        .encode_close(&CloseFrame::new(Some(CloseCode::NORMAL), "bye"))
        .expect("close");
    let (header, _) = parse_header(&close).expect("header");
    assert!(!header.rsv1);
    assert_eq!(
        server.feed(&close).expect("decode"),
        vec![Event::Close(CloseFrame::new(
            Some(CloseCode::NORMAL),
            "bye"
        ))]
    );
}

#[test]
fn compressed_message_above_decompression_limit_is_rejected() {
    let bomb = deflate(&vec![b'a'; 1024 * 1024]);
    assert!(
        bomb.len() < 1024 * 1024,
        "test payload must actually compress"
    );
    let mut server = WsCodec::new(
        Role::Server,
        WsConfig {
            max_message_size: 1024,
            ..config(pmd(None, None, false, false))
        },
    )
    .expect("server");
    let wire = raw_frame(true, true, OpCode::Binary, &bomb, Some(CLIENT_MASK));
    let error = server.feed(&wire).expect_err("bomb must be rejected");
    assert_eq!(error, WsError::MessageTooLarge { limit: 1024 });
    assert_eq!(error.close_code(), Some(1009));
    assert!(server.is_failed());
}

#[test]
fn compressed_input_above_hard_limit_is_rejected() {
    let mut server = WsCodec::new(
        Role::Server,
        WsConfig {
            max_message_size: 8,
            max_frame_size: 4096,
            ..config(pmd(None, None, false, false))
        },
    )
    .expect("server");
    let wire = raw_frame(true, true, OpCode::Binary, &[0u8; 4096], Some(CLIENT_MASK));
    let error = server
        .feed(&wire)
        .expect_err("compressed input must be bounded");
    assert!(matches!(error, WsError::MessageTooLarge { .. }));
    assert_eq!(error.close_code(), Some(1009));
}

#[test]
fn corrupt_compressed_data_is_a_protocol_error() {
    let mut server =
        WsCodec::new(Role::Server, config(pmd(None, None, false, false))).expect("server");
    for payload in [
        vec![0xff; 16],
        vec![0x00, 0x01, 0x02, 0x03],
        vec![0xed, 0xc1, 0x01],
    ] {
        let wire = raw_frame(true, true, OpCode::Text, &payload, Some(CLIENT_MASK));
        let error = server.feed(&wire).expect_err("corrupt data must fail");
        assert_eq!(
            error,
            WsError::Protocol(ProtocolError::InvalidCompressedData)
        );
        assert_eq!(error.close_code(), Some(1002));
    }
}

#[test]
fn rsv1_without_negotiation_is_a_protocol_error() {
    let wire = raw_frame(true, true, OpCode::Text, b"x", Some(CLIENT_MASK));
    let mut server = WsCodec::new(Role::Server, WsConfig::default()).expect("server");
    assert_eq!(
        server.feed(&wire).expect_err("rsv1 is not negotiated"),
        WsError::Protocol(ProtocolError::ReservedBits)
    );
}

#[test]
fn rsv1_on_control_or_continuation_frames_is_a_protocol_error() {
    let mut server =
        WsCodec::new(Role::Server, config(pmd(None, None, false, false))).expect("server");
    let control = raw_frame(true, true, OpCode::Ping, b"x", Some(CLIENT_MASK));
    assert_eq!(
        server.feed(&control).expect_err("control rsv1"),
        WsError::Protocol(ProtocolError::ReservedBits)
    );

    let mut server =
        WsCodec::new(Role::Server, config(pmd(None, None, false, false))).expect("server");
    let mut wire = raw_frame(false, true, OpCode::Text, b"x", Some(CLIENT_MASK));
    wire.extend_from_slice(&raw_frame(
        true,
        true,
        OpCode::Continuation,
        b"y",
        Some(CLIENT_MASK),
    ));
    assert_eq!(
        server.feed(&wire).expect_err("continuation rsv1"),
        WsError::Protocol(ProtocolError::ReservedBits)
    );
}

#[test]
fn mutated_compressed_streams_never_panic() {
    let (mut client, _) = pair(pmd(None, None, false, false));
    let mut stream = client
        .encode_text(&"mutation target ".repeat(64))
        .expect("encode");
    stream.extend_from_slice(&client.encode_binary(&[1, 2, 3, 4, 5]).expect("encode"));

    let mut seed = 0x5EED_u64;
    for _ in 0..500 {
        let mut mutated = stream.clone();
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        let index = usize::try_from(seed % mutated.len() as u64).expect("index");
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        mutated[index] ^= 1 << (seed % 8);
        let mut server =
            WsCodec::new(Role::Server, config(pmd(None, None, false, false))).expect("server");
        let _ = server.feed(&mutated);
    }
}

#[test]
fn random_rsv1_frames_never_panic() {
    let mut seed = 0xABCD_u64;
    for _ in 0..500 {
        seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
        let length = usize::try_from(seed % 64).expect("length");
        let payload = (0..length)
            .map(|_| {
                seed = seed.wrapping_mul(6364136223846793005).wrapping_add(1);
                seed as u8
            })
            .collect::<Vec<_>>();
        let opcode = if seed & 1 == 0 {
            OpCode::Text
        } else {
            OpCode::Binary
        };
        let wire = raw_frame(true, true, opcode, &payload, Some(CLIENT_MASK));
        let mut server =
            WsCodec::new(Role::Server, config(pmd(None, None, false, false))).expect("server");
        let _ = server.feed(&wire);
    }
}

#[test]
fn compressed_client_frame_roundtrips_with_partial_feed() {
    let (mut client, mut server) = pair(pmd(None, None, false, false));
    let wire = client
        .encode_text("partial compressed feed")
        .expect("encode");
    let mut events = Vec::new();
    for byte in &wire {
        events.extend(server.feed(std::slice::from_ref(byte)).expect("decode"));
    }
    assert_eq!(
        events,
        vec![Event::Text("partial compressed feed".to_owned())]
    );
}

#[test]
fn plain_binary_frame_still_decodes_with_compression_negotiated() {
    let mut server =
        WsCodec::new(Role::Server, config(pmd(None, None, false, false))).expect("server");
    let wire = client_frame(true, OpCode::Binary, b"uncompressed");
    assert_eq!(
        server.feed(&wire).expect("decode"),
        vec![Event::Binary(b"uncompressed".to_vec())]
    );
}
