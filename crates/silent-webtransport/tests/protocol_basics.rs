use bytes::Bytes;
use silent_h3::Field;
use silent_webtransport::{
    application_error_to_http3, decode_datagram, decode_stream_preamble, encode_capsule,
    encode_datagram, encode_stream_preamble, http3_error_to_application, is_webtransport_error,
    Capsule, CapsuleDecoder, CapsuleError, ControlCapsule, ControlError, SessionError, SessionId,
    StreamKind, WebTransportRequest, MAX_CLOSE_MESSAGE, STREAM_SIGNAL_BIDI, STREAM_TYPE_UNI,
    WT_APPLICATION_ERROR_FIRST, WT_APPLICATION_ERROR_LAST, WT_BUFFERED_STREAM_REJECTED,
    WT_CLOSE_SESSION, WT_DATA_BLOCKED, WT_DRAIN_SESSION, WT_MAX_DATA, WT_MAX_STREAMS_BIDI,
    WT_MAX_STREAMS_UNI, WT_STREAMS_BLOCKED_BIDI, WT_STREAMS_BLOCKED_UNI,
};

const VARINT_MAX: u64 = (1 << 62) - 1;
const BIDI_TYPE_WIRE: [u8; 2] = [0x40, 0x41];
const UNI_TYPE_WIRE: [u8; 2] = [0x40, 0x54];

struct Lcg(u64);

impl Lcg {
    fn next_u64(&mut self) -> u64 {
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0
    }

    fn below(&mut self, limit: u64) -> u64 {
        if limit == 0 {
            0
        } else {
            (self.next_u64() >> 11) % limit
        }
    }

    fn byte(&mut self) -> u8 {
        (self.next_u64() >> 56).to_le_bytes()[0]
    }

    fn fill(&mut self, buffer: &mut [u8]) {
        for slot in buffer {
            *slot = self.byte();
        }
    }

    fn code(&mut self) -> u32 {
        u32::try_from(self.next_u64() >> 32).expect("верхние 32 бита влезают в u32")
    }
}

fn field(name: &str, value: &[u8]) -> Field {
    Field {
        name: name.as_bytes().to_vec(),
        value: value.to_vec(),
        sensitive: false,
    }
}

fn valid_fields() -> Vec<Field> {
    vec![
        field(":method", b"CONNECT"),
        field(":protocol", b"webtransport-h3"),
        field(":scheme", b"https"),
        field(":authority", b"example.com"),
        field(":path", b"/chat"),
        field("origin", b"https://example.com"),
        field("wt-available-protocols", b"\"chat\", \"chat-v2\""),
    ]
}

fn mandatory_names() -> Vec<&'static str> {
    vec![":method", ":protocol", ":scheme", ":authority", ":path"]
}

fn parsed_request() -> WebTransportRequest {
    WebTransportRequest::parse(&valid_fields()).expect("валидный набор полей должен разбираться")
}

fn protocols_of(value: &[u8]) -> Vec<String> {
    let mut fields = vec![
        field(":method", b"CONNECT"),
        field(":protocol", b"webtransport-h3"),
        field(":scheme", b"https"),
        field(":authority", b"example.com"),
        field(":path", b"/"),
    ];
    fields.push(field("wt-available-protocols", value));
    WebTransportRequest::parse(&fields)
        .expect("список протоколов не должен ломать разбор запроса")
        .available_protocols
}

fn preamble(kind: StreamKind, session_id: SessionId) -> Vec<u8> {
    let mut wire = Vec::new();
    encode_stream_preamble(kind, session_id, &mut wire).expect("кодирование преамбулы");
    wire
}

fn datagram(session_id: SessionId, payload: &[u8]) -> Vec<u8> {
    let mut wire = Vec::new();
    encode_datagram(session_id, payload, &mut wire).expect("кодирование датаграммы");
    wire
}

fn decode_all(wire: &[u8], max_capsule_size: usize) -> Vec<Capsule> {
    let mut decoder = CapsuleDecoder::new(max_capsule_size);
    decoder.feed(wire).expect("декодирование капсул")
}

fn control_of(capsule: Capsule) -> Option<ControlCapsule> {
    ControlCapsule::parse(&capsule).expect("известный тип капсулы должен разбираться")
}

fn control_wire(capsule: &ControlCapsule) -> Vec<u8> {
    let mut wire = Vec::new();
    capsule
        .encode(&mut wire)
        .expect("кодирование управляющей капсулы");
    wire
}

fn type_bytes(kind: StreamKind) -> [u8; 2] {
    match kind {
        StreamKind::Bidirectional => BIDI_TYPE_WIRE,
        StreamKind::Unidirectional => UNI_TYPE_WIRE,
    }
}

#[test]
fn request_parses_full_valid_field_set() {
    let request = parsed_request();
    assert_eq!(request.authority, "example.com");
    assert_eq!(request.path, "/chat");
    assert_eq!(request.origin.as_deref(), Some("https://example.com"));
    assert_eq!(request.available_protocols, vec!["chat", "chat-v2"]);
}

#[test]
fn request_without_optional_fields_keeps_defaults() {
    let fields = vec![
        field(":method", b"CONNECT"),
        field(":protocol", b"webtransport-h3"),
        field(":scheme", b"https"),
        field(":authority", b"example.com"),
        field(":path", b"/"),
    ];
    let request =
        WebTransportRequest::parse(&fields).expect("origin и список протоколов опциональны");
    assert_eq!(request.origin, None);
    assert!(request.available_protocols.is_empty());
}

#[test]
fn request_requires_every_mandatory_pseudo_header() {
    for name in mandatory_names() {
        let fields: Vec<Field> = valid_fields()
            .into_iter()
            .filter(|candidate| candidate.name.as_slice() != name.as_bytes())
            .collect();
        assert_eq!(fields.len(), valid_fields().len() - 1);
        let error = WebTransportRequest::parse(&fields)
            .expect_err("без псевдозаголовка запрос обязан отклоняться");
        assert!(
            matches!(error, SessionError::InvalidRequest(_)),
            "для {name} ожидался InvalidRequest, получено {error}"
        );
    }
    let error = WebTransportRequest::parse(&[]).expect_err("пустой набор полей недопустим");
    assert!(matches!(error, SessionError::InvalidRequest(_)));
}

#[test]
fn request_rejects_duplicate_pseudo_headers_and_origin() {
    for name in mandatory_names() {
        let mut fields = valid_fields();
        fields.push(field(name, b"duplicate"));
        let error = WebTransportRequest::parse(&fields)
            .expect_err("дубликат псевдозаголовка обязан отклоняться");
        assert!(
            matches!(error, SessionError::InvalidRequest(_)),
            "для {name} ожидался InvalidRequest, получено {error}"
        );
    }
    let mut fields = valid_fields();
    fields.push(field("origin", b"https://other.example"));
    assert!(matches!(
        WebTransportRequest::parse(&fields),
        Err(SessionError::InvalidRequest(_))
    ));
}

#[test]
fn request_accumulates_repeated_available_protocols_field() {
    let fields = vec![
        field(":method", b"CONNECT"),
        field(":protocol", b"webtransport-h3"),
        field(":scheme", b"https"),
        field(":authority", b"example.com"),
        field(":path", b"/"),
        field("wt-available-protocols", b"chat"),
        field("wt-available-protocols", b"chat-v2,chat-v3"),
    ];
    let request = WebTransportRequest::parse(&fields).expect("повтор списка протоколов допустим");
    assert_eq!(
        request.available_protocols,
        vec![
            "chat".to_string(),
            "chat-v2".to_string(),
            "chat-v3".to_string()
        ]
    );
}

#[test]
fn request_rejects_invalid_pseudo_header_values() {
    let cases: [(&str, &[u8]); 8] = [
        (":method", b"POST"),
        (":method", b"connect"),
        (":method", b""),
        (":protocol", b"webtransport-h2"),
        (":protocol", b""),
        (":scheme", b"http"),
        (":scheme", b"wss"),
        (":scheme", b""),
    ];
    for (name, value) in cases {
        let mut fields: Vec<Field> = valid_fields()
            .into_iter()
            .filter(|candidate| candidate.name.as_slice() != name.as_bytes())
            .collect();
        fields.push(field(name, value));
        let result = WebTransportRequest::parse(&fields);
        assert!(
            matches!(result, Err(SessionError::InvalidRequest(_))),
            "{name}: {value:?} должно отклоняться, получено {result:?}"
        );
    }
}

#[test]
fn request_rejects_non_utf8_authority_path_and_origin() {
    for name in [":authority", ":path", "origin"] {
        let mut fields: Vec<Field> = valid_fields()
            .into_iter()
            .filter(|candidate| candidate.name.as_slice() != name.as_bytes())
            .collect();
        fields.push(field(name, &[0x65, 0xff, 0xfe, 0x72]));
        let result = WebTransportRequest::parse(&fields);
        assert!(
            matches!(result, Err(SessionError::InvalidUtf8)),
            "для {name} ожидался InvalidUtf8, получено {result:?}"
        );
    }
}

#[test]
fn request_rejects_non_utf8_available_protocols() {
    let fields = vec![
        field(":method", b"CONNECT"),
        field(":protocol", b"webtransport-h3"),
        field(":scheme", b"https"),
        field(":authority", b"example.com"),
        field(":path", b"/"),
        field("wt-available-protocols", &[b'a', 0xc3, 0x28, b'b']),
    ];
    assert!(matches!(
        WebTransportRequest::parse(&fields),
        Err(SessionError::InvalidUtf8)
    ));
}

#[test]
fn request_available_protocols_parsing_is_lenient() {
    assert_eq!(protocols_of(b"chat,chat-v2"), vec!["chat", "chat-v2"]);
    assert_eq!(
        protocols_of(b"\"chat\",\"chat-v2\""),
        vec!["chat", "chat-v2"]
    );
    assert_eq!(
        protocols_of(b"   chat \t, \n chat-v2   "),
        vec!["chat", "chat-v2"]
    );
    assert_eq!(protocols_of(b",,chat,,"), vec!["chat"]);
    assert_eq!(protocols_of(b""), Vec::<String>::new());
    assert_eq!(protocols_of(b"   "), Vec::<String>::new());
    assert_eq!(protocols_of(b"\"\""), Vec::<String>::new());
    assert_eq!(protocols_of(b"\" \",\"\""), vec![" ".to_string()]);
    assert_eq!(protocols_of(b"chat,chat"), vec!["chat".to_string(); 2]);
    assert_eq!(protocols_of(b"\"chat v2\""), vec!["chat v2".to_string()]);
    assert_eq!(
        protocols_of(b"chat \"two\""),
        vec!["chat \"two".to_string()]
    );
    assert_eq!(protocols_of(b"\"a\"b\""), vec!["a\"b".to_string()]);
    assert_eq!(protocols_of(b"\"chat"), vec!["chat".to_string()]);
    assert_eq!(protocols_of(b"chat\""), vec!["chat".to_string()]);
    assert_eq!(protocols_of(b"chat,,chat-v2"), vec!["chat", "chat-v2"]);
}

#[test]
fn request_ignores_unrelated_fields_and_keeps_known_ones() {
    let mut fields = valid_fields();
    fields.push(field("user-agent", b"curl/8.9"));
    fields.push(field("content-type", b"application/octet-stream"));
    fields.push(field(":method-too", b"CONNECT"));
    fields.push(Field::sensitive("cookie", b"a=b"));
    let request = WebTransportRequest::parse(&fields).expect("посторонние поля игнорируются");
    assert_eq!(request.authority, "example.com");
    assert_eq!(request.path, "/chat");
    assert_eq!(request.available_protocols, vec!["chat", "chat-v2"]);
}

#[test]
fn request_accepts_empty_authority_and_path_without_leading_slash() {
    let mut fields: Vec<Field> = valid_fields()
        .into_iter()
        .filter(|candidate| {
            candidate.name.as_slice() != b":authority".as_slice()
                && candidate.name.as_slice() != b":path".as_slice()
        })
        .collect();
    fields.push(field(":authority", b""));
    fields.push(field(":path", b"chat"));
    let request =
        WebTransportRequest::parse(&fields).expect("пустые значения псевдозаголовков принимаются");
    assert_eq!(request.authority, "");
    assert_eq!(request.path, "chat");
}

#[test]
fn response_contains_status_and_optional_protocol() {
    let request = parsed_request();
    assert_eq!(
        request.response(Some("chat")),
        vec![
            Field::new(":status", "200"),
            Field::new("wt-protocol", "chat"),
        ]
    );
    assert_eq!(request.response(None), vec![Field::new(":status", "200")]);
    assert_eq!(
        request.response(Some("")).len(),
        2,
        "пустое имя протокола всё равно добавляет wt-protocol"
    );
}

#[test]
fn response_is_independent_of_request_fields() {
    let fields = vec![
        field(":method", b"CONNECT"),
        field(":protocol", b"webtransport-h3"),
        field(":scheme", b"https"),
        field(":authority", b"other.example"),
        field(":path", b"/other"),
    ];
    let request = WebTransportRequest::parse(&fields).expect("минимальный набор полей");
    let response = request.response(Some("draft"));
    assert_eq!(response.len(), 2);
    assert_eq!(response[0].name.as_slice(), b":status");
    assert_eq!(response[0].value.as_slice(), b"200");
    assert_eq!(response[1].name.as_slice(), b"wt-protocol");
    assert_eq!(response[1].value.as_slice(), b"draft");
}

#[test]
fn stream_preamble_wire_layout_is_two_byte_type_plus_session_varint() {
    assert_eq!(STREAM_SIGNAL_BIDI, 0x41_u64);
    assert_eq!(STREAM_TYPE_UNI, 0x54_u64);
    assert_eq!(
        preamble(StreamKind::Bidirectional, SessionId(0)),
        vec![BIDI_TYPE_WIRE[0], BIDI_TYPE_WIRE[1], 0x00]
    );
    assert_eq!(
        preamble(StreamKind::Unidirectional, SessionId(0)),
        vec![UNI_TYPE_WIRE[0], UNI_TYPE_WIRE[1], 0x00]
    );
    assert_eq!(
        preamble(StreamKind::Unidirectional, SessionId(4)),
        vec![UNI_TYPE_WIRE[0], UNI_TYPE_WIRE[1], 0x04]
    );
    assert_eq!(
        preamble(StreamKind::Bidirectional, SessionId(63)),
        vec![BIDI_TYPE_WIRE[0], BIDI_TYPE_WIRE[1], 0x3f]
    );
    assert_eq!(
        preamble(StreamKind::Bidirectional, SessionId(64)),
        vec![BIDI_TYPE_WIRE[0], BIDI_TYPE_WIRE[1], 0x40, 0x40]
    );
    let mut wire = vec![0xaa];
    encode_stream_preamble(StreamKind::Bidirectional, SessionId(0), &mut wire)
        .expect("кодирование в непустой буфер");
    assert_eq!(wire, vec![0xaa, 0x40, 0x41, 0x00]);
}

#[test]
fn stream_preamble_roundtrip_for_both_kinds_and_varint_widths() {
    let session_ids = [
        0,
        4,
        12,
        1_000,
        16_380,
        16_384,
        1_073_741_820,
        VARINT_MAX - 3,
    ];
    let expected_lengths = [3usize, 3, 3, 4, 4, 6, 6, 10];
    for kind in [StreamKind::Bidirectional, StreamKind::Unidirectional] {
        for (session_id, expected) in session_ids.into_iter().zip(expected_lengths) {
            let wire = preamble(kind, SessionId(session_id));
            assert_eq!(wire.len(), expected, "длина преамбулы для {session_id}");
            let (decoded_kind, decoded_session, consumed) =
                decode_stream_preamble(&wire).expect("полная преамбула обязана декодироваться");
            assert_eq!(decoded_kind, kind);
            assert_eq!(decoded_session, SessionId(session_id));
            assert_eq!(consumed, wire.len());
        }
    }
}

#[test]
fn stream_preamble_rejects_unknown_stream_type() {
    let cases: [Vec<u8>; 5] = [
        vec![0x00, 0x00],
        vec![0x01, 0x00],
        vec![0x40, 0x42, 0x00],
        vec![0x40, 0x55, 0x00],
        vec![0x80, 0x00, 0x00, 0x99, 0x00],
    ];
    for wire in cases {
        let result = decode_stream_preamble(&wire);
        assert!(
            matches!(result, Err(SessionError::InvalidRequest(_))),
            "для {wire:?} ожидался InvalidRequest, получено {result:?}"
        );
    }
}

#[test]
fn stream_preamble_rejects_session_ids_that_are_not_client_bidi() {
    for kind in [StreamKind::Bidirectional, StreamKind::Unidirectional] {
        for session in [1u64, 2, 3, 5, 6, 7, 9, 63, 1_000_000_001, VARINT_MAX] {
            let wire = preamble(kind, SessionId(session));
            let result = decode_stream_preamble(&wire);
            assert!(
                matches!(result, Err(SessionError::InvalidRequest(_))),
                "для session id {session} ожидался InvalidRequest, получено {result:?}"
            );
        }
    }
    let non_canonical = vec![BIDI_TYPE_WIRE[0], BIDI_TYPE_WIRE[1], 0x40, 0x03];
    assert!(matches!(
        decode_stream_preamble(&non_canonical),
        Err(SessionError::InvalidRequest(_))
    ));
}

#[test]
fn stream_preamble_reports_incomplete_for_every_truncation() {
    assert!(matches!(
        decode_stream_preamble(&[]),
        Err(SessionError::Incomplete)
    ));
    for session_id in [0u64, 4, 12, 1_000, 1_073_741_820, VARINT_MAX - 3] {
        for kind in [StreamKind::Bidirectional, StreamKind::Unidirectional] {
            let wire = preamble(kind, SessionId(session_id));
            for length in 0..wire.len() {
                let result = decode_stream_preamble(&wire[..length]);
                assert!(
                    matches!(result, Err(SessionError::Incomplete)),
                    "усечение длины {length} для {session_id}: {result:?}"
                );
            }
        }
    }
    assert!(matches!(
        decode_stream_preamble(&[0x40]),
        Err(SessionError::Incomplete)
    ));
    assert!(matches!(
        decode_stream_preamble(&[BIDI_TYPE_WIRE[0], BIDI_TYPE_WIRE[1], 0x80, 0x00]),
        Err(SessionError::Incomplete)
    ));
    assert!(matches!(
        decode_stream_preamble(&[UNI_TYPE_WIRE[0], UNI_TYPE_WIRE[1], 0xc0, 0x00]),
        Err(SessionError::Incomplete)
    ));
}

#[test]
fn stream_preamble_reports_consumed_bytes_with_trailing_data() {
    for session_id in [0u64, 4, 1_000, VARINT_MAX - 3] {
        for kind in [StreamKind::Bidirectional, StreamKind::Unidirectional] {
            let mut wire = preamble(kind, SessionId(session_id));
            let preamble_len = wire.len();
            wire.extend_from_slice(&[0xff, 0xff, b' ', b'p', b'a', b'y', b'l', b'o', b'a', b'd']);
            let (decoded_kind, decoded_session, consumed) =
                decode_stream_preamble(&wire).expect("лишние байты не мешают декодированию");
            assert_eq!(decoded_kind, kind);
            assert_eq!(decoded_session, SessionId(session_id));
            assert_eq!(consumed, preamble_len);
            assert_eq!(
                &wire[consumed..],
                &[0xff, 0xff, b' ', b'p', b'a', b'y', b'l', b'o', b'a', b'd'][..]
            );
        }
    }
}

#[test]
fn stream_preamble_accepts_non_minimal_varints() {
    let (kind, session_id, consumed) =
        decode_stream_preamble(&[0x80, 0x00, 0x00, 0x41, 0x00]).expect("неканонический varint");
    assert_eq!(kind, StreamKind::Bidirectional);
    assert_eq!(session_id, SessionId(0));
    assert_eq!(consumed, 5);
    let (kind, session_id, consumed) =
        decode_stream_preamble(&[0xc0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x54, 0x04])
            .expect("восьмибайтный неканонический varint");
    assert_eq!(kind, StreamKind::Unidirectional);
    assert_eq!(session_id, SessionId(4));
    assert_eq!(consumed, 9);
}

#[test]
fn stream_preamble_rejects_session_id_above_varint_limit_and_leaves_partial_output() {
    for session_id in [VARINT_MAX + 1, VARINT_MAX + 3, u64::MAX] {
        let mut wire = Vec::new();
        let error =
            encode_stream_preamble(StreamKind::Bidirectional, SessionId(session_id), &mut wire)
                .expect_err("session id выше предела varint недопустим");
        assert!(matches!(error, SessionError::VarInt(_)));
        assert_eq!(wire, vec![0x40, 0x41], "байты типа остаются в буфере");
    }
    let wire = preamble(StreamKind::Bidirectional, SessionId(VARINT_MAX));
    assert!(matches!(
        decode_stream_preamble(&wire),
        Err(SessionError::InvalidRequest(_))
    ));
}

#[test]
fn datagram_wire_layout_matches_quarter_id_varint() {
    assert_eq!(datagram(SessionId(0), b"ab"), vec![0x00, b'a', b'b']);
    assert_eq!(datagram(SessionId(8), b"ab"), vec![0x02, b'a', b'b']);
    assert_eq!(datagram(SessionId(4), b""), vec![0x01]);
    let wide = datagram(SessionId(VARINT_MAX - 3), b"x");
    assert_eq!(wide.len(), 9);
    assert_eq!(
        &wide[..8],
        &[0xcf, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff][..]
    );
    assert_eq!(wide[8], b'x');
    assert_eq!(datagram(SessionId(u64::MAX), b""), vec![0xff; 8]);
    assert_eq!(SessionId(4).datagram_quarter_id(), 1);
    assert_eq!(SessionId(u64::MAX).datagram_quarter_id(), VARINT_MAX);
}

#[test]
fn datagram_roundtrip_for_payload_sizes() {
    for session_id in [0u64, 4, 8, 1_000, VARINT_MAX - 3, u64::MAX] {
        for payload_len in [0usize, 1, 63, 64, 1_200, 16_384, 70_000] {
            let payload: Vec<u8> = (0..payload_len).map(|index| (index % 251) as u8).collect();
            let wire = datagram(SessionId(session_id), &payload);
            let decoded_payload =
                decode_datagram(SessionId(session_id), &wire).expect("обратный разбор");
            assert_eq!(decoded_payload, payload.as_slice());
        }
    }
}

#[test]
fn datagram_rejects_foreign_quarter_id() {
    let wire = datagram(SessionId(8), b"payload");
    for session_id in [0u64, 4, 12, 16, VARINT_MAX - 3, u64::MAX] {
        let result = decode_datagram(SessionId(session_id), &wire);
        assert!(
            matches!(result, Err(SessionError::WrongSession)),
            "для session id {session_id} ожидался WrongSession, получено {result:?}"
        );
    }
    assert!(decode_datagram(SessionId(12), &datagram(SessionId(12), b"")).is_ok());
    assert_eq!(
        decode_datagram(SessionId(12), &datagram(SessionId(12), b"")).expect("пустая датаграмма"),
        &[][..]
    );
}

#[test]
fn datagram_reports_incomplete_header() {
    assert!(matches!(
        decode_datagram(SessionId(0), &[]),
        Err(SessionError::Incomplete)
    ));
    for prefix in [
        vec![0x40],
        vec![0x80],
        vec![0x80, 0x00],
        vec![0x80, 0x00, 0x00],
        vec![0xc0],
        vec![0xc0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00],
    ] {
        let result = decode_datagram(SessionId(0), &prefix);
        assert!(
            matches!(result, Err(SessionError::Incomplete)),
            "для {prefix:?} ожидался Incomplete, получено {result:?}"
        );
    }
    assert!(matches!(
        decode_datagram(SessionId(u64::MAX), &[0xff; 7]),
        Err(SessionError::Incomplete)
    ));
}

#[test]
fn datagram_header_is_at_most_eight_bytes_and_non_minimal_varint_passes() {
    let wire = vec![0xc0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, b'z'];
    assert_eq!(
        decode_datagram(SessionId(4), &wire).expect("неканонический quarter id"),
        b"z"
    );
    assert!(matches!(
        decode_datagram(SessionId(0), &[0xc0; 8]),
        Err(SessionError::WrongSession)
    ));
    assert!(matches!(
        decode_datagram(SessionId(0), &[0xff; 8]),
        Err(SessionError::WrongSession)
    ));
}

#[test]
fn datagram_quarter_ids_collide_for_all_four_stream_ids_of_a_session() {
    let wire = datagram(SessionId(4), b"shared");
    for session_id in [4u64, 5, 6, 7] {
        assert_eq!(
            decode_datagram(SessionId(session_id), &wire)
                .expect("квартальный id общий для четырёх stream id"),
            b"shared"
        );
    }
    assert!(matches!(
        decode_datagram(SessionId(8), &wire),
        Err(SessionError::WrongSession)
    ));
    assert!(matches!(
        decode_datagram(SessionId(0), &wire),
        Err(SessionError::WrongSession)
    ));
}

#[test]
fn datagram_payload_tail_is_not_validated() {
    let payload = vec![0x5a; 1_200];
    let wire = datagram(SessionId(0), &payload);
    assert_eq!(&wire[1..], payload.as_slice());
    let mut extended = wire.clone();
    extended.push(0x00);
    assert_eq!(
        decode_datagram(SessionId(0), &extended).expect("хвост считается частью полезной нагрузки"),
        [payload.as_slice(), &[0x00]].concat()
    );
}

#[test]
fn capsule_wire_layout_is_type_length_payload() {
    let mut wire = Vec::new();
    encode_capsule(&Capsule::new(1, Bytes::from_static(b"abc")), &mut wire).expect("кодирование");
    assert_eq!(wire, vec![0x01, 0x03, b'a', b'b', b'c']);
    let mut wire = Vec::new();
    encode_capsule(
        &Capsule::new(WT_CLOSE_SESSION, Bytes::from_static(b"hi")),
        &mut wire,
    )
    .expect("кодирование");
    assert_eq!(wire, vec![0x68, 0x43, 0x02, b'h', b'i']);
    let mut wire = vec![0xaa];
    encode_capsule(&Capsule::new(WT_DRAIN_SESSION, Bytes::new()), &mut wire).expect("кодирование");
    assert_eq!(wire, vec![0xaa, 0x80, 0x00, 0x78, 0xae, 0x00]);
}

#[test]
fn capsule_encode_decode_roundtrip_many() {
    let capsules = vec![
        Capsule::new(0, Bytes::new()),
        Capsule::new(1, Bytes::from_static(b"x")),
        Capsule::new(WT_CLOSE_SESSION, Bytes::from_static(b"close")),
        Capsule::new(WT_DRAIN_SESSION, Bytes::from_static(b"drain")),
        Capsule::new(0x3f, Bytes::from(vec![0u8; 63])),
        Capsule::new(0x40, Bytes::from(vec![7u8; 64])),
        Capsule::new(0x3fff, Bytes::from(vec![9u8; 16_383])),
        Capsule::new(0x4000, Bytes::from(vec![3u8; 16_384])),
        Capsule::new(VARINT_MAX, Bytes::from_static(b"max type")),
    ];
    let mut wire = Vec::new();
    for capsule in &capsules {
        encode_capsule(capsule, &mut wire).expect("кодирование");
    }
    let decoded = decode_all(&wire, 1_000_000);
    assert_eq!(decoded, capsules);
    assert_eq!(decoded[0].payload, Bytes::new());
    assert_eq!(decoded[4].payload.len(), 63);
    assert_eq!(decoded[7].capsule_type, 0x4000);
}

#[test]
fn capsule_feed_one_byte_at_a_time_matches_single_feed() {
    let capsules = vec![
        Capsule::new(WT_MAX_DATA, Bytes::from_static(b"one")),
        Capsule::new(WT_DATA_BLOCKED, Bytes::new()),
        Capsule::new(0x1234, Bytes::from(vec![0x42; 70])),
    ];
    let mut wire = Vec::new();
    for capsule in &capsules {
        encode_capsule(capsule, &mut wire).expect("кодирование");
    }
    let mut decoder = CapsuleDecoder::new(1_024);
    let mut collected = Vec::new();
    for (index, byte) in wire.iter().copied().enumerate() {
        let before = decoder.buffered();
        collected.extend(decoder.feed(&[byte]).expect("покормовое декодирование"));
        let after = decoder.buffered();
        assert!(
            after <= before + 1,
            "буфер не должен расти быстрее входных байтов: {before} -> {after} на шаге {index}"
        );
    }
    assert_eq!(collected, capsules);
    assert_eq!(decoder.buffered(), 0);
}

#[test]
fn capsule_zero_length_payload_and_empty_feed() {
    let mut decoder = CapsuleDecoder::new(0);
    assert!(decoder.feed(&[]).expect("пустой ввод").is_empty());
    assert_eq!(decoder.buffered(), 0);
    assert_eq!(
        decode_all(&[0x00, 0x00], 0),
        vec![Capsule::new(0, Bytes::new())]
    );
    let capsule = Capsule::new(WT_DRAIN_SESSION, Bytes::new());
    let mut wire = Vec::new();
    encode_capsule(&capsule, &mut wire).expect("кодирование");
    assert_eq!(decode_all(&wire, 8), vec![capsule.clone()]);
    assert_eq!(decode_all(&wire, 0).len(), 1);
    assert_eq!(decode_all(&wire, 0)[0].payload, Bytes::new());
}

#[test]
fn capsule_max_size_boundary_rejects_only_oversized_payload() {
    let at_limit = Capsule::new(1, Bytes::from(vec![0x11; 5]));
    let over_limit = Capsule::new(1, Bytes::from(vec![0x22; 6]));
    let mut at_limit_wire = Vec::new();
    encode_capsule(&at_limit, &mut at_limit_wire).expect("кодирование");
    let mut over_limit_wire = Vec::new();
    encode_capsule(&over_limit, &mut over_limit_wire).expect("кодирование");
    let mut decoder = CapsuleDecoder::new(5);
    assert_eq!(
        decoder.feed(&at_limit_wire).expect("ровно лимит допустим"),
        vec![at_limit]
    );
    let error = decoder
        .feed(&over_limit_wire)
        .expect_err("превышение лимита обязательно");
    assert!(matches!(error, CapsuleError::TooLarge));
    assert_eq!(decoder.buffered(), over_limit_wire.len());
    let again = decoder
        .feed(&[])
        .expect_err("повторный feed сохраняет ошибку на тех же данных");
    assert!(matches!(again, CapsuleError::TooLarge));
    assert_eq!(
        decode_all(&over_limit_wire, 6),
        vec![over_limit],
        "тот же кадр проходит под более щедрым лимитом"
    );
}

#[test]
fn capsule_drops_earlier_capsules_when_a_later_one_is_oversized() {
    let mut wire = Vec::new();
    encode_capsule(&Capsule::new(1, Bytes::from_static(b"ok")), &mut wire).expect("кодирование");
    encode_capsule(&Capsule::new(2, Bytes::from(vec![3u8; 9])), &mut wire).expect("кодирование");
    let mut decoder = CapsuleDecoder::new(4);
    let first_len = 4;
    let error = decoder
        .feed(&wire)
        .expect_err("вторая капсула больше лимита");
    assert!(matches!(error, CapsuleError::TooLarge));
    assert_eq!(
        decoder.buffered(),
        wire.len() - first_len,
        "уже разобранные капсулы теряются вместе с ошибкой"
    );
    assert!(matches!(decoder.feed(&[]), Err(CapsuleError::TooLarge)));
    assert_eq!(decoder.buffered(), wire.len() - first_len);
    assert_eq!(decode_all(&wire, 9).len(), 2);
    let mut fresh = CapsuleDecoder::new(4);
    assert_eq!(
        fresh
            .feed(&wire[..first_len])
            .expect("первая капсула целиком"),
        vec![Capsule::new(1, Bytes::from_static(b"ok"))]
    );
    assert!(matches!(
        fresh.feed(&wire[first_len..]),
        Err(CapsuleError::TooLarge)
    ));
}

#[test]
fn capsule_decoder_buffers_partial_frames_and_is_reusable() {
    let capsule = Capsule::new(0x2843, Bytes::from_static(b"abcdef"));
    let mut wire = Vec::new();
    encode_capsule(&capsule, &mut wire).expect("кодирование");
    assert_eq!(wire.len(), 9);
    let mut decoder = CapsuleDecoder::new(64);
    assert!(decoder
        .feed(&wire[..1])
        .expect("один байт заголовка")
        .is_empty());
    assert_eq!(decoder.buffered(), 1);
    assert!(decoder
        .feed(&wire[1..2])
        .expect("два байта заголовка")
        .is_empty());
    assert_eq!(decoder.buffered(), 2);
    assert!(decoder
        .feed(&wire[2..wire.len() - 1])
        .expect("неполная полезная нагрузка")
        .is_empty());
    assert_eq!(decoder.buffered(), wire.len() - 1);
    assert_eq!(
        decoder
            .feed(&wire[wire.len() - 1..])
            .expect("последний байт"),
        vec![capsule]
    );
    assert_eq!(decoder.buffered(), 0);
    assert!(decoder
        .feed(&[])
        .expect("пустой feed после полного кадра")
        .is_empty());
    let other = Capsule::new(0x78ae, Bytes::from_static(b"z"));
    let mut second_wire = Vec::new();
    encode_capsule(&other, &mut second_wire).expect("кодирование");
    assert_eq!(
        decoder
            .feed(&second_wire)
            .expect("переиспользование декодера"),
        vec![other]
    );
    assert_eq!(decoder.buffered(), 0);
}

#[test]
fn capsule_encoder_rejects_type_above_varint_limit() {
    for capsule_type in [VARINT_MAX + 1, VARINT_MAX + 3, u64::MAX] {
        let mut wire = Vec::new();
        let error = encode_capsule(
            &Capsule::new(capsule_type, Bytes::from_static(b"x")),
            &mut wire,
        )
        .expect_err("тип выше предела varint недопустим");
        assert!(matches!(error, CapsuleError::VarInt(_)));
        assert!(wire.is_empty(), "недопустимый тип не должен писать байты");
    }
}

#[test]
fn capsule_truncated_header_waits_for_more_data() {
    let mut decoder = CapsuleDecoder::new(16);
    assert!(decoder
        .feed(&[0x40])
        .expect("усечённый тип ждёт данных")
        .is_empty());
    assert!(decoder.feed(&[0x41]).expect("тип дополнен").is_empty());
    assert!(decoder
        .feed(&[0x01])
        .expect("длина без полезной нагрузки")
        .is_empty());
    assert_eq!(
        decoder.feed(&[0x55]).expect("полезная нагрузка дополнена"),
        vec![Capsule::new(0x41, Bytes::from_static(b"U"))]
    );
}

#[test]
fn capsule_unknown_types_are_preserved_and_not_control() {
    let unknown = [
        0u64,
        1,
        0x3f,
        0x64,
        0x1234,
        WT_BUFFERED_STREAM_REJECTED,
        VARINT_MAX,
    ];
    for capsule_type in unknown {
        let capsule = Capsule::new(capsule_type, Bytes::from_static(b"body"));
        let mut wire = Vec::new();
        encode_capsule(&capsule, &mut wire).expect("кодирование");
        let decoded = decode_all(&wire, 128);
        assert_eq!(decoded, vec![capsule]);
        assert_eq!(
            ControlCapsule::parse(&decoded[0]).expect("неизвестный тип"),
            None,
            "тип {capsule_type:#x} не должен разбираться как управляющий"
        );
    }
}

#[test]
fn control_capsule_roundtrip_all_variants() {
    let cases = vec![
        ControlCapsule::DrainSession,
        ControlCapsule::CloseSession {
            error_code: 0,
            message: String::new(),
        },
        ControlCapsule::CloseSession {
            error_code: 42,
            message: "bye".to_string(),
        },
        ControlCapsule::CloseSession {
            error_code: u32::MAX,
            message: "привет".to_string(),
        },
        ControlCapsule::MaxData(0),
        ControlCapsule::MaxData(1),
        ControlCapsule::MaxData(VARINT_MAX),
        ControlCapsule::DataBlocked(0),
        ControlCapsule::DataBlocked(4_294_967_296),
        ControlCapsule::MaxStreams {
            bidirectional: true,
            maximum: 0,
        },
        ControlCapsule::MaxStreams {
            bidirectional: false,
            maximum: 1_073_741_824,
        },
        ControlCapsule::StreamsBlocked {
            bidirectional: true,
            maximum: 1,
        },
        ControlCapsule::StreamsBlocked {
            bidirectional: false,
            maximum: VARINT_MAX,
        },
    ];
    for case in &cases {
        let wire = control_wire(case);
        let capsules = decode_all(&wire, 4_096);
        assert_eq!(capsules.len(), 1);
        assert_eq!(control_of(capsules[0].clone()), Some(case.clone()));
        let mut decoder = CapsuleDecoder::new(4_096);
        let mut streamed = Vec::new();
        for byte in &wire {
            streamed.extend(decoder.feed(&[*byte]).expect("покормовое декодирование"));
        }
        assert_eq!(streamed.len(), 1);
        assert_eq!(control_of(streamed[0].clone()), Some(case.clone()));
    }
}

#[test]
fn control_capsule_to_capsule_type_codes_match_constants() {
    assert_eq!(
        ControlCapsule::DrainSession.to_capsule(),
        Capsule::new(WT_DRAIN_SESSION, Bytes::new())
    );
    assert_eq!(
        ControlCapsule::CloseSession {
            error_code: 0x0102_0304,
            message: "ok".to_string(),
        }
        .to_capsule(),
        Capsule::new(
            WT_CLOSE_SESSION,
            Bytes::from_static(&[0x01, 0x02, 0x03, 0x04, b'o', b'k'])
        )
    );
    assert_eq!(
        ControlCapsule::MaxData(300).to_capsule(),
        Capsule::new(WT_MAX_DATA, Bytes::from_static(&[0x41, 0x2c]))
    );
    assert_eq!(
        ControlCapsule::DataBlocked(0).to_capsule(),
        Capsule::new(WT_DATA_BLOCKED, Bytes::from_static(&[0x00]))
    );
    assert_eq!(
        ControlCapsule::MaxStreams {
            bidirectional: true,
            maximum: 4,
        }
        .to_capsule()
        .capsule_type,
        WT_MAX_STREAMS_BIDI
    );
    assert_eq!(
        ControlCapsule::MaxStreams {
            bidirectional: false,
            maximum: 4,
        }
        .to_capsule()
        .capsule_type,
        WT_MAX_STREAMS_UNI
    );
    assert_eq!(
        ControlCapsule::StreamsBlocked {
            bidirectional: true,
            maximum: 4,
        }
        .to_capsule()
        .capsule_type,
        WT_STREAMS_BLOCKED_BIDI
    );
    assert_eq!(
        ControlCapsule::StreamsBlocked {
            bidirectional: false,
            maximum: 4,
        }
        .to_capsule()
        .capsule_type,
        WT_STREAMS_BLOCKED_UNI
    );
    assert_ne!(WT_MAX_STREAMS_BIDI, WT_MAX_STREAMS_UNI);
    assert_ne!(WT_STREAMS_BLOCKED_BIDI, WT_STREAMS_BLOCKED_UNI);
}

#[test]
fn control_capsule_close_session_message_length_boundary() {
    let at_limit = ControlCapsule::CloseSession {
        error_code: 7,
        message: "a".repeat(MAX_CLOSE_MESSAGE),
    };
    let wire = control_wire(&at_limit);
    let capsule = decode_all(&wire, MAX_CLOSE_MESSAGE + 64).remove(0);
    assert_eq!(capsule.payload.len(), MAX_CLOSE_MESSAGE + 4);
    assert_eq!(
        ControlCapsule::parse(&capsule).expect("сообщение ровно на лимите"),
        Some(at_limit)
    );
    let over_limit = ControlCapsule::CloseSession {
        error_code: 7,
        message: "a".repeat(MAX_CLOSE_MESSAGE + 1),
    };
    let wire = control_wire(&over_limit);
    let capsule = decode_all(&wire, MAX_CLOSE_MESSAGE + 64).remove(0);
    assert!(matches!(
        ControlCapsule::parse(&capsule),
        Err(ControlError::MessageTooLong)
    ));
    let multibyte = format!("{}ф", "a".repeat(MAX_CLOSE_MESSAGE - 1));
    assert_eq!(multibyte.len(), MAX_CLOSE_MESSAGE + 1);
    let capsule = ControlCapsule::CloseSession {
        error_code: 1,
        message: multibyte,
    };
    let wire = control_wire(&capsule);
    let capsule = decode_all(&wire, MAX_CLOSE_MESSAGE + 64).remove(0);
    assert!(
        matches!(
            ControlCapsule::parse(&capsule),
            Err(ControlError::MessageTooLong)
        ),
        "длина сообщения считается в байтах, а не в символах"
    );
}

#[test]
fn control_capsule_close_session_error_code_is_big_endian() {
    let capsule = Capsule::new(
        WT_CLOSE_SESSION,
        Bytes::from_static(&[0x00, 0x00, 0x01, 0x02, b'a']),
    );
    assert_eq!(
        ControlCapsule::parse(&capsule).expect("четырёхбайтный код ошибки"),
        Some(ControlCapsule::CloseSession {
            error_code: 0x0102,
            message: "a".to_string(),
        })
    );
    let capsule = Capsule::new(
        WT_CLOSE_SESSION,
        Bytes::from_static(&[0xff, 0xff, 0xff, 0xff]),
    );
    assert_eq!(
        ControlCapsule::parse(&capsule).expect("пустое сообщение допустимо"),
        Some(ControlCapsule::CloseSession {
            error_code: u32::MAX,
            message: String::new(),
        })
    );
}

#[test]
fn control_capsule_rejects_short_close_session_payload() {
    for length in 0..4 {
        let capsule = Capsule::new(WT_CLOSE_SESSION, Bytes::from(vec![0x7f; length]));
        let result = ControlCapsule::parse(&capsule);
        assert!(
            matches!(result, Err(ControlError::InvalidPayload(_))),
            "для длины {length} ожидался InvalidPayload, получено {result:?}"
        );
    }
}

#[test]
fn control_capsule_rejects_non_utf8_close_message() {
    for payload in [
        &[0x00, 0x00, 0x00, 0x01, 0xff][..],
        &[0x00, 0x00, 0x00, 0x01, 0xc3, 0x28][..],
        &[0x00, 0x00, 0x00, 0x01, 0xed, 0xa0, 0x80][..],
        &[0x00, 0x00, 0x00, 0x01, 0xf4, 0x90, 0x80, 0x80][..],
    ] {
        let capsule = Capsule::new(WT_CLOSE_SESSION, Bytes::from(payload.to_vec()));
        let result = ControlCapsule::parse(&capsule);
        assert!(
            matches!(result, Err(ControlError::InvalidUtf8)),
            "для {payload:?} ожидался InvalidUtf8, получено {result:?}"
        );
    }
}

#[test]
fn control_capsule_rejects_non_empty_drain_session() {
    for payload in [
        vec![0x00],
        vec![0x00, 0x00],
        vec![b'x'],
        vec![0xff, 0xff, 0xff, 0xff],
    ] {
        let capsule = Capsule::new(WT_DRAIN_SESSION, Bytes::from(payload.clone()));
        let result = ControlCapsule::parse(&capsule);
        assert!(
            matches!(result, Err(ControlError::InvalidPayload(_))),
            "для payload {payload:?} ожидался InvalidPayload, получено {result:?}"
        );
    }
    assert_eq!(
        ControlCapsule::parse(&Capsule::new(WT_DRAIN_SESSION, Bytes::new())).expect("пустой drain"),
        Some(ControlCapsule::DrainSession)
    );
}

#[test]
fn control_capsule_varint_payload_errors() {
    for capsule_type in [
        WT_MAX_DATA,
        WT_DATA_BLOCKED,
        WT_MAX_STREAMS_BIDI,
        WT_MAX_STREAMS_UNI,
        WT_STREAMS_BLOCKED_BIDI,
        WT_STREAMS_BLOCKED_UNI,
    ] {
        let empty = Capsule::new(capsule_type, Bytes::new());
        assert!(
            matches!(
                ControlCapsule::parse(&empty),
                Err(ControlError::VarInt(silent_quic::Error::UnexpectedEnd))
            ),
            "пустой payload типа {capsule_type:#x} обязан давать VarInt(UnexpectedEnd)"
        );
        for truncated in [vec![0x40], vec![0x80, 0x00], vec![0xc0, 0x00, 0x00, 0x00]] {
            let capsule = Capsule::new(capsule_type, Bytes::from(truncated.clone()));
            assert!(
                matches!(
                    ControlCapsule::parse(&capsule),
                    Err(ControlError::VarInt(silent_quic::Error::UnexpectedEnd))
                ),
                "усечённый varint {truncated:?} обязан давать VarInt(UnexpectedEnd)"
            );
        }
        for trailing in [
            vec![0x01, 0x02],
            vec![0x00, 0x00],
            vec![0x40, 0x01, 0x00],
            vec![0x80, 0x00, 0x00, 0x01, 0x00],
        ] {
            let capsule = Capsule::new(capsule_type, Bytes::from(trailing.clone()));
            let result = ControlCapsule::parse(&capsule);
            assert!(
                matches!(result, Err(ControlError::InvalidPayload(_))),
                "лишние байты {trailing:?} обязаны давать InvalidPayload, получено {result:?}"
            );
        }
    }
}

#[test]
fn control_capsule_varint_accepts_non_minimal_encoding() {
    assert_eq!(
        ControlCapsule::parse(&Capsule::new(
            WT_MAX_DATA,
            Bytes::from_static(&[0x40, 0x01])
        ))
        .expect("двухбайтный неканонический varint"),
        Some(ControlCapsule::MaxData(1))
    );
    assert_eq!(
        ControlCapsule::parse(&Capsule::new(
            WT_MAX_DATA,
            Bytes::from_static(&[0x80, 0x00, 0x00, 0x01]),
        ))
        .expect("четырёхбайтный неканонический varint"),
        Some(ControlCapsule::MaxData(1))
    );
    assert_eq!(
        ControlCapsule::parse(&Capsule::new(
            WT_DATA_BLOCKED,
            Bytes::from_static(&[0xc0, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01]),
        ))
        .expect("восьмибайтный неканонический varint"),
        Some(ControlCapsule::DataBlocked(1))
    );
    assert_eq!(
        ControlCapsule::parse(&Capsule::new(
            WT_MAX_DATA,
            Bytes::from_static(&[0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff]),
        ))
        .expect("максимальный varint"),
        Some(ControlCapsule::MaxData(VARINT_MAX))
    );
}

#[test]
fn control_capsule_values_above_varint_limit_encode_as_empty_payload_and_cannot_roundtrip() {
    for value in [VARINT_MAX + 1, u64::MAX] {
        let capsule = ControlCapsule::MaxData(value).to_capsule();
        assert_eq!(capsule.capsule_type, WT_MAX_DATA);
        assert!(
            capsule.payload.is_empty(),
            "переполнение varint молча теряет значение {value}"
        );
        let wire = control_wire(&ControlCapsule::MaxData(value));
        let decoded = decode_all(&wire, 64).remove(0);
        assert!(matches!(
            ControlCapsule::parse(&decoded),
            Err(ControlError::VarInt(silent_quic::Error::UnexpectedEnd))
        ));
        let blocked = control_wire(&ControlCapsule::StreamsBlocked {
            bidirectional: false,
            maximum: value,
        });
        let decoded = decode_all(&blocked, 64).remove(0);
        assert!(decoded.payload.is_empty());
    }
}

#[test]
fn control_capsule_encode_appends_to_output() {
    let mut wire = vec![0xaa, 0xbb];
    ControlCapsule::DrainSession
        .encode(&mut wire)
        .expect("кодирование в непустой буфер");
    ControlCapsule::MaxData(1)
        .encode(&mut wire)
        .expect("второе кодирование");
    assert_eq!(
        wire,
        vec![0xaa, 0xbb, 0x80, 0x00, 0x78, 0xae, 0x00, 0x99, 0x0b, 0x4d, 0x3d, 0x01, 0x01]
    );
    let capsules = decode_all(&wire[2..], 64);
    assert_eq!(capsules.len(), 2);
    assert_eq!(
        control_of(capsules[0].clone()),
        Some(ControlCapsule::DrainSession)
    );
    assert_eq!(
        control_of(capsules[1].clone()),
        Some(ControlCapsule::MaxData(1))
    );
}

#[test]
fn control_capsule_error_converts_from_capsule_error() {
    let mut wire = Vec::new();
    ControlCapsule::CloseSession {
        error_code: 1,
        message: "long message".to_string(),
    }
    .encode(&mut wire)
    .expect("кодирование");
    let mut decoder = CapsuleDecoder::new(8);
    let error = decoder
        .feed(&wire)
        .expect_err("полезная нагрузка выше лимита");
    assert!(matches!(error, CapsuleError::TooLarge));
    assert!(matches!(
        ControlError::from(error),
        ControlError::Capsule(_)
    ));
}

#[test]
fn application_error_mapping_roundtrips_sampled_codes() {
    let mut codes: Vec<u32> = (0u32..3_000).collect();
    codes.extend((u32::MAX - 3_000)..=u32::MAX);
    codes.extend([0x1d, 0x1e, 0x1f, 0x20, 0x3c, 0x3d, 0x7fff_ffff, 0x8000_0000]);
    for code in codes {
        let http3 = application_error_to_http3(code);
        assert!(
            (WT_APPLICATION_ERROR_FIRST..=WT_APPLICATION_ERROR_LAST).contains(&http3),
            "код {code} выпал за пределы диапазона: {http3:#x}"
        );
        assert!(is_webtransport_error(http3));
        assert_eq!(http3_error_to_application(http3), Some(code));
    }
    let mut rng = Lcg(0x2545_F491_4F6C_DD1D);
    for _ in 0..2_000 {
        let code = rng.code();
        let http3 = application_error_to_http3(code);
        assert!(is_webtransport_error(http3));
        assert_eq!(http3_error_to_application(http3), Some(code));
    }
}

#[test]
fn application_error_mapping_matches_spec_formula() {
    for code in [0u32, 1, 29, 30, 31, 61, 1_000, 4_294_967_295] {
        let expected =
            WT_APPLICATION_ERROR_FIRST + 0x1f * u64::from(code / 0x1e) + u64::from(code % 0x1e);
        assert_eq!(
            application_error_to_http3(code),
            expected,
            "для кода {code}"
        );
    }
}

#[test]
fn application_error_mapping_is_strictly_monotonic() {
    let mut previous = application_error_to_http3(0);
    for code in 1..5_000u32 {
        let current = application_error_to_http3(code);
        assert!(
            current > previous,
            "отображение должно возрастать на коде {code}"
        );
        previous = current;
    }
    assert!(application_error_to_http3(u32::MAX - 1) < application_error_to_http3(u32::MAX));
}

#[test]
fn application_error_range_boundaries() {
    assert_eq!(application_error_to_http3(0), WT_APPLICATION_ERROR_FIRST);
    assert_eq!(
        application_error_to_http3(u32::MAX),
        WT_APPLICATION_ERROR_LAST
    );
    assert_eq!(
        http3_error_to_application(WT_APPLICATION_ERROR_FIRST),
        Some(0)
    );
    assert_eq!(
        http3_error_to_application(WT_APPLICATION_ERROR_LAST),
        Some(u32::MAX)
    );
    assert!(is_webtransport_error(WT_APPLICATION_ERROR_FIRST));
    assert!(is_webtransport_error(WT_APPLICATION_ERROR_LAST));
    assert!(!is_webtransport_error(WT_APPLICATION_ERROR_FIRST - 1));
    assert!(!is_webtransport_error(WT_APPLICATION_ERROR_LAST + 1));
    assert_eq!(
        http3_error_to_application(WT_APPLICATION_ERROR_FIRST - 1),
        None
    );
    assert_eq!(
        http3_error_to_application(WT_APPLICATION_ERROR_LAST + 1),
        None
    );
    assert_eq!(
        http3_error_to_application(WT_APPLICATION_ERROR_LAST - 1),
        Some(u32::MAX - 1)
    );
}

#[test]
fn reserved_and_gap_codes_are_not_webtransport_errors() {
    assert_eq!(WT_APPLICATION_ERROR_FIRST % 0x1f, 3);
    let gap = WT_APPLICATION_ERROR_FIRST + 30;
    assert!(!is_webtransport_error(gap));
    assert_eq!(http3_error_to_application(gap), None);
    for offset in 0..=300u64 {
        let value = WT_APPLICATION_ERROR_FIRST + offset;
        let reserved = (value - 0x21).is_multiple_of(0x1f);
        assert_eq!(
            is_webtransport_error(value),
            !reserved,
            "смещение {offset} зарезервировано: {reserved}"
        );
        assert_eq!(
            http3_error_to_application(value).is_some(),
            !reserved,
            "смещение {offset} зарезервировано: {reserved}"
        );
    }
    for offset in [0u64, 1, 30, 31, 300, 4_438_132_870] {
        let value = WT_APPLICATION_ERROR_LAST - offset;
        assert_eq!(
            is_webtransport_error(value),
            !(value - 0x21).is_multiple_of(0x1f)
        );
    }
    for reserved in [0x21u64, 0x21 + 0x1f, 0x21 + 0x3e] {
        assert!(!is_webtransport_error(reserved));
        assert_eq!(http3_error_to_application(reserved), None);
    }
}

#[test]
fn codes_below_range_never_panic_and_are_not_webtransport_errors() {
    for code in [
        0u64,
        1,
        0x20,
        0x21,
        0x3f,
        WT_CLOSE_SESSION,
        WT_DRAIN_SESSION,
        WT_BUFFERED_STREAM_REJECTED,
        WT_MAX_DATA,
        WT_MAX_STREAMS_BIDI,
        WT_MAX_STREAMS_UNI,
        WT_DATA_BLOCKED,
        WT_STREAMS_BLOCKED_BIDI,
        WT_STREAMS_BLOCKED_UNI,
        STREAM_SIGNAL_BIDI,
        STREAM_TYPE_UNI,
        WT_APPLICATION_ERROR_FIRST - 1,
    ] {
        assert!(!is_webtransport_error(code), "код {code:#x} не WT-ошибка");
        assert_eq!(http3_error_to_application(code), None);
    }
}

#[test]
fn session_id_helpers_respect_client_bidi_and_quarter_mapping() {
    assert_eq!(SessionId::from_stream_id(0), Some(SessionId(0)));
    assert_eq!(SessionId::from_stream_id(4), Some(SessionId(4)));
    assert_eq!(
        SessionId::from_stream_id(VARINT_MAX - 3),
        Some(SessionId(VARINT_MAX - 3))
    );
    for stream_id in [1u64, 2, 3, 5, 6, 7, 1_000_000_003, VARINT_MAX, u64::MAX] {
        assert_eq!(
            SessionId::from_stream_id(stream_id),
            None,
            "stream {stream_id} не client bidi"
        );
    }
    for session_id in [0u64, 4, 8, 12] {
        assert_eq!(SessionId(session_id).stream_id(), session_id);
        assert_eq!(SessionId(session_id).datagram_quarter_id(), session_id / 4);
    }
    assert_eq!(SessionId(u64::MAX).stream_id(), u64::MAX);
}

#[test]
fn random_bytes_never_panic() {
    let mut rng = Lcg(0x853c_49e6_743f_3b1d);
    let control_types = [
        WT_DRAIN_SESSION,
        WT_CLOSE_SESSION,
        WT_MAX_DATA,
        WT_DATA_BLOCKED,
        WT_MAX_STREAMS_BIDI,
        WT_MAX_STREAMS_UNI,
        WT_STREAMS_BLOCKED_BIDI,
        WT_STREAMS_BLOCKED_UNI,
    ];
    for _ in 0..1_000 {
        let length = rng.below(40) as usize;
        let mut buffer = vec![0u8; length];
        rng.fill(&mut buffer);

        let _ = decode_stream_preamble(&buffer);
        let session_id = SessionId(rng.next_u64() & 0xffff_ffff_ffff_fffc);
        let _ = decode_datagram(session_id, &buffer);
        let _ = WebTransportRequest::parse(&[field(":method", &buffer), field(":path", &buffer)]);
        let capsule = Capsule::new(
            if rng.below(2) == 0 {
                control_types[rng.below(control_types.len() as u64) as usize]
            } else {
                rng.next_u64() >> 11
            },
            Bytes::from(buffer.clone()),
        );
        let _ = ControlCapsule::parse(&capsule);

        let mut decoder = CapsuleDecoder::new(64);
        for byte in &buffer {
            if decoder.feed(&[*byte]).is_err() {
                break;
            }
            assert!(decoder.buffered() <= 128);
        }

        let kind = if rng.below(2) == 0 {
            StreamKind::Bidirectional
        } else {
            StreamKind::Unidirectional
        };
        let mut preamble_wire = Vec::new();
        if encode_stream_preamble(kind, session_id, &mut preamble_wire).is_ok() {
            let _ = decode_stream_preamble(&preamble_wire);
            assert_eq!(type_bytes(kind), [preamble_wire[0], preamble_wire[1]]);
        }
        let mut datagram_wire = Vec::new();
        if encode_datagram(session_id, &buffer, &mut datagram_wire).is_ok() {
            let _ = decode_datagram(session_id, &datagram_wire);
        }
        let mut capsule_wire = Vec::new();
        if encode_capsule(&capsule, &mut capsule_wire).is_ok() {
            let _ = decode_all(&capsule_wire, usize::MAX);
            if !capsule_wire.is_empty() {
                let mut mutated = capsule_wire.clone();
                let index = rng.below(mutated.len() as u64) as usize;
                mutated[index] = rng.byte();
                let mutated = Bytes::from(mutated);
                let _ = ControlCapsule::parse(&Capsule::new(capsule.capsule_type, mutated.clone()));
                let _ = decode_stream_preamble(&mutated);
            }
        }
        let _ = application_error_to_http3(rng.code());
        let _ = http3_error_to_application(rng.next_u64());
        let _ = is_webtransport_error(rng.next_u64());
    }
}

#[test]
fn every_truncation_of_valid_wire_data_never_panics() {
    let mut rng = Lcg(0x9e37_79b9_7f4a_7c15);
    let mut corpus: Vec<Vec<u8>> = Vec::new();
    for kind in [StreamKind::Bidirectional, StreamKind::Unidirectional] {
        for session_id in [0u64, 4, 12, 1_073_741_820, VARINT_MAX - 3] {
            corpus.push(preamble(kind, SessionId(session_id)));
            corpus.push(datagram(SessionId(session_id), b"payload"));
        }
    }
    for case in [
        ControlCapsule::DrainSession,
        ControlCapsule::CloseSession {
            error_code: 1,
            message: "msg".to_string(),
        },
        ControlCapsule::MaxData(1_073_741_824),
        ControlCapsule::DataBlocked(0),
        ControlCapsule::MaxStreams {
            bidirectional: true,
            maximum: VARINT_MAX,
        },
        ControlCapsule::StreamsBlocked {
            bidirectional: false,
            maximum: 63,
        },
    ] {
        corpus.push(control_wire(&case));
    }
    for _ in 0..16 {
        let payload = vec![rng.byte(); rng.below(24) as usize];
        let mut wire = Vec::new();
        encode_capsule(
            &Capsule::new(rng.next_u64() >> 11, Bytes::from(payload)),
            &mut wire,
        )
        .expect("кодирование случайной капсулы");
        corpus.push(wire);
    }
    for wire in &corpus {
        for length in 0..=wire.len() {
            let slice = &wire[..length];
            let _ = decode_stream_preamble(slice);
            let _ = decode_datagram(SessionId(0), slice);
            let _ = decode_datagram(SessionId(4), slice);
            for capsule_type in [WT_MAX_DATA, WT_CLOSE_SESSION, WT_DRAIN_SESSION] {
                let _ =
                    ControlCapsule::parse(&Capsule::new(capsule_type, Bytes::from(slice.to_vec())));
            }
            let mut decoder = CapsuleDecoder::new(4_096);
            let _ = decoder.feed(slice);
            assert!(decoder.buffered() <= wire.len());
        }
    }
}
