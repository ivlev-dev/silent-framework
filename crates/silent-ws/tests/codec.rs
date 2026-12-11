mod common;

use common::{
    client_frame, close_payload, oversized_client_header, raw_frame, server_frame, CLIENT_MASK,
};
use silent_ws::{
    apply_mask, parse_header, CloseCode, CloseFrame, Event, Frame, OpCode, ProtocolError, Role,
    WsCodec, WsConfig, WsError,
};
#[cfg(feature = "permessage-deflate")]
use silent_ws::{Extensions, PerMessageDeflateConfig};

fn codec(role: Role) -> WsCodec {
    WsCodec::new(role, WsConfig::default()).expect("codec configuration is valid")
}

fn codec_with(role: Role, config: WsConfig) -> WsCodec {
    WsCodec::new(role, config).expect("codec configuration is valid")
}

#[test]
fn server_decodes_masked_text_from_client() {
    let mut client = codec(Role::Client);
    let mut server = codec(Role::Server);
    let wire = client.encode_text("hello").expect("encode");
    assert!(wire[1] & 0x80 != 0, "client frame must be masked");
    let events = server.feed(&wire).expect("decode");
    assert_eq!(events, vec![Event::Text("hello".to_owned())]);
}

#[test]
fn server_decodes_masked_binary_from_client() {
    let payload = vec![0u8; 300];
    let mut client = codec(Role::Client);
    let mut server = codec(Role::Server);
    let wire = client.encode_binary(&payload).expect("encode");
    let (header, header_len) = parse_header(&wire).expect("header");
    assert_eq!(header.payload_len, 300);
    assert_eq!(header.encoded_len(), header_len);
    let events = server.feed(&wire).expect("decode");
    assert_eq!(events, vec![Event::Binary(payload)]);
}

#[test]
fn server_frames_are_not_masked() {
    let mut server = codec(Role::Server);
    let wire = server.encode_text("plain").expect("encode");
    assert_eq!(wire[1] & 0x80, 0);
    assert_eq!(wire.get(2..), Some(b"plain".as_slice()));
    let (header, _) = parse_header(&wire).expect("header");
    assert!(!header.masked);
}

#[test]
fn client_masks_payload_with_header_key() {
    let mut client = codec(Role::Client);
    let original = [0x00, 0xFF, 0x7F, 0x80, 0x01];
    let wire = client.encode_binary(&original).expect("encode");
    let (header, header_len) = parse_header(&wire).expect("header");
    let mask = header.mask.expect("client frame is masked");
    let mut payload = wire.get(header_len..).expect("payload").to_vec();
    apply_mask(&mut payload, mask);
    assert_eq!(payload, original);
}

#[test]
fn decodes_multiple_frames_in_one_feed() {
    let mut wire = client_frame(true, OpCode::Text, b"first");
    wire.extend_from_slice(&client_frame(true, OpCode::Binary, &[1, 2, 3]));
    let mut server = codec(Role::Server);
    let events = server.feed(&wire).expect("decode");
    assert_eq!(
        events,
        vec![
            Event::Text("first".to_owned()),
            Event::Binary(vec![1, 2, 3])
        ]
    );
}

#[test]
fn decodes_fragmented_text_with_interleaved_ping() {
    let mut wire = client_frame(false, OpCode::Text, b"Hel");
    wire.extend_from_slice(&client_frame(true, OpCode::Ping, b"p"));
    wire.extend_from_slice(&client_frame(false, OpCode::Continuation, b"lo"));
    wire.extend_from_slice(&client_frame(true, OpCode::Continuation, b"!"));
    let mut server = codec(Role::Server);
    let events = server.feed(&wire).expect("decode");
    assert_eq!(
        events,
        vec![Event::Ping(b"p".to_vec()), Event::Text("Hello!".to_owned())]
    );
}

#[test]
fn decodes_fragmented_binary() {
    let mut wire = client_frame(false, OpCode::Binary, &[1, 2]);
    wire.extend_from_slice(&client_frame(true, OpCode::Continuation, &[3, 4]));
    let mut server = codec(Role::Server);
    let events = server.feed(&wire).expect("decode");
    assert_eq!(events, vec![Event::Binary(vec![1, 2, 3, 4])]);
}

#[test]
fn rejects_continuation_without_start() {
    let wire = client_frame(true, OpCode::Continuation, b"orphan");
    let mut server = codec(Role::Server);
    assert_eq!(
        server.feed(&wire).expect_err("must fail"),
        WsError::Protocol(ProtocolError::UnexpectedContinuation)
    );
}

#[test]
fn rejects_new_data_frame_during_fragmentation() {
    let mut wire = client_frame(false, OpCode::Text, b"start");
    wire.extend_from_slice(&client_frame(true, OpCode::Binary, b"end"));
    let mut server = codec(Role::Server);
    assert_eq!(
        server.feed(&wire).expect_err("must fail"),
        WsError::Protocol(ProtocolError::DataFrameDuringFragmentation)
    );
}

#[test]
fn rejects_invalid_utf8_text() {
    let wire = client_frame(true, OpCode::Text, &[0xF0, 0x28, 0x8C, 0x28]);
    let mut server = codec(Role::Server);
    let error = server.feed(&wire).expect_err("must fail");
    assert!(matches!(error, WsError::Utf8(_)));
    assert_eq!(error.close_code(), Some(1007));
}

#[test]
fn rejects_invalid_utf8_across_fragments() {
    let mut wire = client_frame(false, OpCode::Text, &[0xF0, 0x28]);
    wire.extend_from_slice(&client_frame(true, OpCode::Continuation, &[0x8C, 0x28]));
    let mut server = codec(Role::Server);
    let error = server.feed(&wire).expect_err("must fail");
    assert!(matches!(error, WsError::Utf8(_)));
}

#[test]
fn ping_and_pong_roundtrip() {
    let mut client = codec(Role::Client);
    let mut server = codec(Role::Server);
    let ping = client.encode_ping(b"hi").expect("encode ping");
    assert_eq!(
        server.feed(&ping).expect("decode ping"),
        vec![Event::Ping(b"hi".to_vec())]
    );
    let pong = server.encode_pong(b"hi").expect("encode pong");
    assert_eq!(
        client.feed(&pong).expect("decode pong"),
        vec![Event::Pong(b"hi".to_vec())]
    );
}

#[test]
fn control_frames_may_have_empty_payloads() {
    let mut client = codec(Role::Client);
    let mut server = codec(Role::Server);
    let ping = client.encode_ping(b"").expect("encode ping");
    assert_eq!(
        server.feed(&ping).expect("decode ping"),
        vec![Event::Ping(Vec::new())]
    );
}

#[test]
fn rejects_fragmented_control_frame() {
    let wire = raw_frame(false, false, OpCode::Ping, b"x", Some(CLIENT_MASK));
    let mut server = codec(Role::Server);
    assert_eq!(
        server.feed(&wire).expect_err("must fail"),
        WsError::Protocol(ProtocolError::FragmentedControlFrame)
    );
}

#[test]
fn rejects_oversized_control_payload() {
    let wire = client_frame(true, OpCode::Ping, &[0u8; 126]);
    let mut server = codec(Role::Server);
    assert_eq!(
        server.feed(&wire).expect_err("must fail"),
        WsError::Protocol(ProtocolError::ControlPayloadTooLarge)
    );
}

#[test]
fn close_with_code_and_reason() {
    let mut client = codec(Role::Client);
    let mut server = codec(Role::Server);
    let close = CloseFrame::new(Some(CloseCode::NORMAL), "bye");
    let wire = client.encode_close(&close).expect("encode close");
    let events = server.feed(&wire).expect("decode close");
    assert_eq!(
        events,
        vec![Event::Close(CloseFrame::new(
            Some(CloseCode::NORMAL),
            "bye"
        ))]
    );
    assert!(server.is_closed());
    assert_eq!(server.feed(&[]).expect_err("closed"), WsError::Closed);
}

#[test]
fn close_without_code_or_reason() {
    let wire = client_frame(true, OpCode::Close, &[]);
    let mut server = codec(Role::Server);
    let events = server.feed(&wire).expect("decode close");
    assert_eq!(events, vec![Event::Close(CloseFrame::empty())]);
}

#[test]
fn rejects_close_payload_with_single_byte() {
    let wire = client_frame(true, OpCode::Close, &[0x03]);
    let mut server = codec(Role::Server);
    assert_eq!(
        server.feed(&wire).expect_err("must fail"),
        WsError::Protocol(ProtocolError::InvalidCloseFrameLength)
    );
}

#[test]
fn rejects_reserved_close_codes() {
    for code in [1004u16, 1005, 1006, 1015, 2999, 5000] {
        let wire = client_frame(true, OpCode::Close, &close_payload(Some(code), ""));
        let mut server = codec(Role::Server);
        assert_eq!(
            server.feed(&wire).expect_err("must fail"),
            WsError::Protocol(ProtocolError::InvalidCloseCode(code)),
            "code {code} must be rejected"
        );
    }
}

#[test]
fn accepts_application_close_codes() {
    for code in [1000u16, 1011, 3000, 3999, 4999] {
        let wire = client_frame(true, OpCode::Close, &close_payload(Some(code), "ok"));
        let mut server = codec(Role::Server);
        let events = server.feed(&wire).expect("decode close");
        match events.as_slice() {
            [Event::Close(frame)] => {
                assert_eq!(frame.code.map(CloseCode::get), Some(code));
                assert_eq!(frame.reason, "ok");
            }
            other => panic!("unexpected events {other:?}"),
        }
    }
}

#[test]
fn rejects_invalid_utf8_close_reason() {
    let wire = client_frame(true, OpCode::Close, &[0x03, 0xE8, 0xFF, 0xFE]);
    let mut server = codec(Role::Server);
    assert_eq!(
        server.feed(&wire).expect_err("must fail"),
        WsError::Protocol(ProtocolError::InvalidCloseReason)
    );
}

#[test]
fn rejects_unmasked_client_frame() {
    let wire = server_frame(true, OpCode::Text, b"unmasked");
    let mut server = codec(Role::Server);
    assert_eq!(
        server.feed(&wire).expect_err("must fail"),
        WsError::Protocol(ProtocolError::UnmaskedClientFrame)
    );
}

#[test]
fn rejects_masked_server_frame() {
    let wire = client_frame(true, OpCode::Text, b"masked");
    let mut client = codec(Role::Client);
    assert_eq!(
        client.feed(&wire).expect_err("must fail"),
        WsError::Protocol(ProtocolError::MaskedServerFrame)
    );
}

#[test]
fn rejects_oversized_frame_from_header_without_payload() {
    let wire = oversized_client_header(1u64 << 40);
    let mut server = codec(Role::Server);
    let error = server.feed(&wire).expect_err("must fail");
    assert!(
        matches!(error, WsError::FrameTooLarge { .. }),
        "unexpected error {error:?}"
    );
    assert_eq!(error.close_code(), Some(1009));
    assert!(server.is_failed());
    assert_eq!(
        server.feed(&[]).expect_err("sticky failure"),
        WsError::FrameTooLarge {
            limit: WsConfig::default().max_frame_size,
            actual: 1u64 << 40,
        }
    );
}

#[test]
fn rejects_frame_above_configured_frame_limit() {
    let config = WsConfig {
        max_frame_size: 125,
        ..WsConfig::default()
    };
    let wire = client_frame(true, OpCode::Text, &[b'a'; 126]);
    let mut server = codec_with(Role::Server, config);
    assert_eq!(
        server.feed(&wire).expect_err("must fail"),
        WsError::FrameTooLarge {
            limit: 125,
            actual: 126,
        }
    );
}

#[test]
fn rejects_single_message_above_limit() {
    let config = WsConfig {
        max_message_size: 4,
        ..WsConfig::default()
    };
    let wire = client_frame(true, OpCode::Text, b"12345");
    let mut server = codec_with(Role::Server, config);
    assert_eq!(
        server.feed(&wire).expect_err("must fail"),
        WsError::MessageTooLarge { limit: 4 }
    );
}

#[test]
fn rejects_fragmented_message_above_limit() {
    let config = WsConfig {
        max_message_size: 8,
        ..WsConfig::default()
    };
    let mut wire = client_frame(false, OpCode::Text, b"12345");
    wire.extend_from_slice(&client_frame(true, OpCode::Continuation, b"6789"));
    let mut server = codec_with(Role::Server, config);
    assert_eq!(
        server.feed(&wire).expect_err("must fail"),
        WsError::MessageTooLarge { limit: 8 }
    );
}

#[test]
fn accepts_message_exactly_at_limit() {
    let config = WsConfig {
        max_message_size: 5,
        ..WsConfig::default()
    };
    let wire = client_frame(true, OpCode::Binary, b"12345");
    let mut server = codec_with(Role::Server, config);
    assert_eq!(
        server.feed(&wire).expect("within limit"),
        vec![Event::Binary(b"12345".to_vec())]
    );
}

#[test]
fn partial_feed_one_byte_at_a_time() {
    let mut client = codec(Role::Client);
    let wire = client.encode_text("partial").expect("encode");
    let mut server = codec(Role::Server);
    let mut events = Vec::new();
    for (index, byte) in wire.iter().enumerate() {
        let fed = server.feed(std::slice::from_ref(byte)).expect("decode");
        if index + 1 < wire.len() {
            assert!(fed.is_empty(), "no event before the last byte");
        }
        events.extend(fed);
    }
    assert_eq!(events, vec![Event::Text("partial".to_owned())]);
}

#[test]
fn partial_feed_of_fragmented_message() {
    let mut wire = client_frame(false, OpCode::Text, b"ab");
    wire.extend_from_slice(&client_frame(true, OpCode::Continuation, b"cd"));
    let mut server = codec(Role::Server);
    let mut events = Vec::new();
    for byte in &wire {
        events.extend(server.feed(std::slice::from_ref(byte)).expect("decode"));
    }
    assert_eq!(events, vec![Event::Text("abcd".to_owned())]);
}

#[test]
fn encodes_fragmented_message() {
    let config = WsConfig {
        fragment_size: 4,
        ..WsConfig::default()
    };
    let mut client = codec_with(Role::Client, config);
    let wire = client.encode_text("abcdefghij").expect("encode");
    let mut offset = 0;
    let mut opcodes = Vec::new();
    let mut lengths = Vec::new();
    while offset < wire.len() {
        let (header, header_len) = parse_header(&wire[offset..]).expect("header");
        assert!(header.masked);
        opcodes.push(header.opcode);
        lengths.push(header.payload_len);
        offset += header_len + usize::try_from(header.payload_len).expect("length fits");
    }
    assert_eq!(
        opcodes,
        vec![OpCode::Text, OpCode::Continuation, OpCode::Continuation]
    );
    assert_eq!(lengths, vec![4, 4, 2]);

    let mut server = codec(Role::Server);
    assert_eq!(
        server.feed(&wire).expect("decode"),
        vec![Event::Text("abcdefghij".to_owned())]
    );
}

#[test]
fn auto_fragments_messages_above_frame_limit() {
    let config = WsConfig {
        max_frame_size: 125,
        ..WsConfig::default()
    };
    let mut server = codec_with(Role::Server, config);
    let payload = vec![b'x'; 200];
    let wire = server.encode_binary(&payload).expect("encode");
    let mut offset = 0;
    let mut opcodes = Vec::new();
    while offset < wire.len() {
        let (header, header_len) = parse_header(&wire[offset..]).expect("header");
        opcodes.push(header.opcode);
        offset += header_len + usize::try_from(header.payload_len).expect("length fits");
    }
    assert_eq!(opcodes, vec![OpCode::Binary, OpCode::Continuation]);

    let mut client = codec(Role::Client);
    assert_eq!(
        client.feed(&wire).expect("decode"),
        vec![Event::Binary(payload)]
    );
}

#[test]
fn rejects_masked_server_outbound_frame() {
    let server = codec(Role::Server);
    let frame = Frame {
        fin: true,
        opcode: OpCode::Text,
        payload: b"x".to_vec(),
        mask: Some(CLIENT_MASK),
    };
    assert_eq!(
        server.encode_frame(&frame).expect_err("must fail"),
        WsError::MaskForbidden
    );
}

#[test]
fn rejects_unmasked_client_outbound_frame() {
    let client = codec(Role::Client);
    let frame = Frame::new(OpCode::Text, b"x");
    assert_eq!(
        client.encode_frame(&frame).expect_err("must fail"),
        WsError::MaskRequired
    );
}

#[test]
fn rejects_invalid_outbound_control_frame() {
    let mut server = codec(Role::Server);
    assert_eq!(
        server.encode_ping(&[0u8; 126]).expect_err("must fail"),
        WsError::Protocol(ProtocolError::ControlPayloadTooLarge)
    );
    let frame = Frame {
        fin: false,
        opcode: OpCode::Ping,
        payload: Vec::new(),
        mask: None,
    };
    assert_eq!(
        server.encode_frame(&frame).expect_err("must fail"),
        WsError::Protocol(ProtocolError::FragmentedControlFrame)
    );
}

#[test]
fn close_frame_encoding_limits() {
    let mut client = codec(Role::Client);
    let long_reason = "x".repeat(124);
    let close = CloseFrame::new(Some(CloseCode::NORMAL), long_reason);
    assert_eq!(
        client.encode_close(&close).expect_err("must fail"),
        WsError::Protocol(ProtocolError::ControlPayloadTooLarge)
    );
    let close = CloseFrame::new(None, "reason");
    assert_eq!(
        client.encode_close(&close).expect_err("must fail"),
        WsError::Protocol(ProtocolError::InvalidCloseFrame)
    );
}

#[test]
fn validates_close_code_ranges() {
    for code in [1000u16, 1003, 1007, 1014, 3000, 4999] {
        assert!(CloseCode::new(code).is_ok(), "{code} must be valid");
    }
    for code in [0u16, 999, 1004, 1005, 1006, 1015, 2999, 5000, 65535] {
        assert!(CloseCode::new(code).is_err(), "{code} must be invalid");
    }
}

#[test]
fn supports_64_bit_length_frames() {
    let payload = vec![0xA5u8; 65_536];
    let mut client = codec(Role::Client);
    let wire = client.encode_binary(&payload).expect("encode");
    assert_eq!(wire[1] & 0x7F, 127);
    let (header, header_len) = parse_header(&wire).expect("header");
    assert_eq!(header.payload_len, 65_536);
    assert_eq!(header.encoded_len(), header_len);
    let mut server = codec(Role::Server);
    assert_eq!(
        server.feed(&wire).expect("decode"),
        vec![Event::Binary(payload)]
    );
}

#[test]
fn encode_alias_matches_encode_message() {
    let mut first = codec(Role::Server);
    let mut second = codec(Role::Server);
    let message = silent_ws::Message::text("alias");
    assert_eq!(
        first.encode(&message).expect("encode"),
        second.encode_message(&message).expect("encode")
    );
}

#[test]
fn rejects_invalid_opcode() {
    let mut wire = vec![0x83, 0x80];
    wire.extend_from_slice(&CLIENT_MASK);
    let mut server = codec(Role::Server);
    assert_eq!(
        server.feed(&wire).expect_err("must fail"),
        WsError::Protocol(ProtocolError::InvalidOpcode(3))
    );
}

#[test]
fn rejects_reserved_bits() {
    let wire = raw_frame(true, true, OpCode::Text, b"x", Some(CLIENT_MASK));
    let mut server = codec(Role::Server);
    assert_eq!(
        server.feed(&wire).expect_err("must fail"),
        WsError::Protocol(ProtocolError::ReservedBits)
    );
}

#[test]
fn rejects_non_minimal_length_encoding() {
    let mut wire = vec![0x81, 0x80 | 126, 0x00, 0x05];
    wire.extend_from_slice(&CLIENT_MASK);
    let mut server = codec(Role::Server);
    assert_eq!(
        server.feed(&wire).expect_err("must fail"),
        WsError::Protocol(ProtocolError::InvalidFrameLength)
    );
}

#[test]
fn rejects_length_with_high_bit_set() {
    let mut wire = vec![0x81, 0x80 | 127];
    wire.extend_from_slice(&(1u64 << 63).to_be_bytes());
    wire.extend_from_slice(&CLIENT_MASK);
    let mut server = codec(Role::Server);
    assert_eq!(
        server.feed(&wire).expect_err("must fail"),
        WsError::Protocol(ProtocolError::InvalidFrameLength)
    );
}

#[test]
fn empty_text_and_binary_messages() {
    let mut client = codec(Role::Client);
    let mut server = codec(Role::Server);
    let text = client.encode_text("").expect("encode");
    assert_eq!(
        server.feed(&text).expect("decode"),
        vec![Event::Text(String::new())]
    );
    let binary = client.encode_binary(&[]).expect("encode");
    assert_eq!(
        server.feed(&binary).expect("decode"),
        vec![Event::Binary(Vec::new())]
    );
}

#[test]
fn empty_feed_is_noop() {
    let mut server = codec(Role::Server);
    assert!(server.feed(&[]).expect("feed").is_empty());
    assert_eq!(server.buffered_bytes(), 0);
}

#[test]
fn failure_is_sticky() {
    let mut server = codec(Role::Server);
    let wire = vec![0x83, 0x80];
    let first = server.feed(&wire).expect_err("must fail");
    let second = server.feed(&[]).expect_err("must stay failed");
    assert_eq!(first, second);
}

#[test]
fn rejects_invalid_configuration() {
    assert_eq!(
        WsCodec::new(
            Role::Server,
            WsConfig {
                max_frame_size: 124,
                ..WsConfig::default()
            }
        )
        .expect_err("invalid"),
        WsError::InvalidConfig("max_frame_size must be at least 125 bytes")
    );
    assert_eq!(
        WsCodec::new(
            Role::Server,
            WsConfig {
                max_message_size: 0,
                ..WsConfig::default()
            }
        )
        .expect_err("invalid"),
        WsError::InvalidConfig("max_message_size must be greater than zero")
    );
    assert_eq!(
        WsCodec::new(
            Role::Server,
            WsConfig {
                max_frame_size: 125,
                fragment_size: 126,
                ..WsConfig::default()
            }
        )
        .expect_err("invalid"),
        WsError::InvalidConfig("fragment_size must not exceed max_frame_size")
    );
}

#[cfg(feature = "permessage-deflate")]
#[test]
fn accepts_permessage_deflate_configuration() {
    let config = WsConfig {
        extensions: Extensions {
            permessage_deflate: Some(PerMessageDeflateConfig::default()),
        },
        ..WsConfig::default()
    };
    let codec = WsCodec::new(Role::Server, config).expect("configuration is supported");
    assert_eq!(
        codec.config().extensions.permessage_deflate,
        Some(PerMessageDeflateConfig::default())
    );
}

#[cfg(feature = "permessage-deflate")]
#[test]
fn rejects_invalid_permessage_deflate_window_bits() {
    for bits in [7u8, 16] {
        let config = WsConfig {
            extensions: Extensions {
                permessage_deflate: Some(PerMessageDeflateConfig {
                    server_max_window_bits: Some(bits),
                    ..PerMessageDeflateConfig::default()
                }),
            },
            ..WsConfig::default()
        };
        assert!(matches!(
            WsCodec::new(Role::Server, config).expect_err("invalid window bits"),
            WsError::InvalidConfig(_)
        ));
    }
}

#[test]
fn message_helpers_expose_kind_and_payload() {
    let text = silent_ws::Message::text("value");
    assert_eq!(text.kind(), silent_ws::MessageKind::Text);
    assert_eq!(text.payload(), b"value");
    let binary = silent_ws::Message::binary(vec![1u8, 2]);
    assert_eq!(binary.kind(), silent_ws::MessageKind::Binary);
    assert_eq!(binary.payload(), &[1, 2]);
}
