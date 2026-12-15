use bytes::Bytes;
use silent_quic::cid::ConnectionId;
#[cfg(feature = "datagram")]
use silent_quic::frame::DatagramFrame;
use silent_quic::frame::{
    frame_type, AckFrame, AckRange, CryptoFrame, Direction, EcnCounts, Frame, Limits,
    NewConnectionIdFrame, StreamFrame,
};
use silent_quic::header::{
    Header, LongHeader, LongHeaderKind, PacketType, RetryHeader, ShortHeader,
    VersionNegotiationHeader, QUIC_VERSION_1,
};
use silent_quic::packet_number;
use silent_quic::transport_params::{
    self, PreferredAddress, TransportParameters, UnknownTransportParameter,
};
use silent_quic::varint;

fn cid(bytes: &[u8]) -> ConnectionId {
    ConnectionId::from_slice(bytes).expect("cid")
}

fn long(kind: LongHeaderKind, packet_number_len: u8, payload_len: usize) -> LongHeader {
    let mask = (1u64 << (u32::from(packet_number_len) * 8)) - 1;
    LongHeader {
        kind,
        version: QUIC_VERSION_1,
        dcid: cid(&[0x01, 0x02, 0x03, 0x04]),
        scid: cid(&[0x05, 0x06]),
        token: if kind == LongHeaderKind::Initial {
            Bytes::from_static(b"init-token")
        } else {
            Bytes::new()
        },
        reserved_bits: 0,
        packet_number_len,
        truncated_packet_number: 0x00ab_cdef & mask,
        payload_len,
    }
}

#[test]
fn varint_rfc_vectors() {
    let vectors: [(u64, &[u8]); 4] = [
        (37, &[0x25]),
        (15_293, &[0x7b, 0xbd]),
        (494_878_333, &[0x9d, 0x7f, 0x3e, 0x7d]),
        (
            151_288_809_941_952_652,
            &[0xc2, 0x19, 0x7c, 0x5e, 0xff, 0x14, 0xe8, 0x8c],
        ),
    ];
    for (value, encoded) in vectors {
        let mut buf = Vec::new();
        varint::encode(value, &mut buf).expect("encode");
        assert_eq!(buf, encoded);
        assert_eq!(
            varint::decode(&buf).expect("decode"),
            (value, encoded.len())
        );
    }
}

#[test]
fn packet_number_rfc_vectors() {
    assert_eq!(
        packet_number::decode(0xa82f_30ea, 0x9b32, 2).expect("decode"),
        0xa82f_9b32
    );
    assert_eq!(
        packet_number::encode(0xac_5c02, Some(0xab_e8b3)).expect("encode"),
        (0x5c02, 2)
    );
}

#[test]
fn long_header_wire_layout() {
    let header = Header::Long(LongHeader {
        kind: LongHeaderKind::Initial,
        version: QUIC_VERSION_1,
        dcid: cid(&[1, 2]),
        scid: cid(&[3]),
        token: Bytes::new(),
        reserved_bits: 0,
        packet_number_len: 4,
        truncated_packet_number: 0x0102_0304,
        payload_len: 5,
    });
    let mut packet = Vec::new();
    let layout = header
        .encode(&mut packet)
        .expect("encode")
        .expect("protected");
    assert_eq!(packet[0], 0xc3);
    assert_eq!(&packet[1..5], &QUIC_VERSION_1.to_be_bytes());
    assert_eq!(packet[5], 2);
    assert_eq!(&packet[6..8], &[1, 2]);
    assert_eq!(packet[8], 1);
    assert_eq!(&packet[9..10], &[3]);
    assert_eq!(packet[10], 0);
    assert_eq!(packet[11], 9);
    assert_eq!(layout.packet_number_offset, 12);
    assert_eq!(layout.payload_offset, 16);
    assert_eq!(&packet[12..16], &[1, 2, 3, 4]);
}

#[test]
fn rfc9001_initial_header_vector() {
    let header_bytes: &[u8] = &[
        0xc3, 0x00, 0x00, 0x00, 0x01, 0x08, 0x83, 0x94, 0xc8, 0xf0, 0x3e, 0x51, 0x57, 0x08, 0x00,
        0x00, 0x44, 0x9e, 0x00, 0x00, 0x00, 0x02,
    ];
    let mut packet = header_bytes.to_vec();
    packet.extend(std::iter::repeat_n(0u8, 1_178));

    let decoded = Header::decode(&packet, 0).expect("decode");
    let Header::Long(header) = &decoded.header else {
        panic!("ожидался long header");
    };
    assert_eq!(header.kind, LongHeaderKind::Initial);
    assert_eq!(header.version, QUIC_VERSION_1);
    assert_eq!(
        header.dcid.as_slice(),
        &[0x83, 0x94, 0xc8, 0xf0, 0x3e, 0x51, 0x57, 0x08]
    );
    assert!(header.scid.is_empty());
    assert!(header.token.is_empty());
    assert_eq!(header.reserved_bits, 0);
    assert_eq!(header.packet_number_len, 4);
    assert_eq!(header.truncated_packet_number, 2);
    assert_eq!(header.payload_len, 1_178);

    let layout = decoded.layout.expect("layout");
    assert_eq!(layout.packet_number_offset, 18);
    assert_eq!(layout.payload_offset, header_bytes.len());

    let mut encoded = Vec::new();
    decoded.header.encode(&mut encoded).expect("encode");
    assert_eq!(encoded, header_bytes);
}

#[test]
fn packet_header_roundtrip_all_types() {
    let cases = [
        (Header::Long(long(LongHeaderKind::Initial, 1, 0)), 0),
        (Header::Long(long(LongHeaderKind::Initial, 4, 17)), 0),
        (Header::Long(long(LongHeaderKind::ZeroRtt, 2, 3)), 0),
        (Header::Long(long(LongHeaderKind::Handshake, 3, 64)), 0),
        (
            Header::Retry(RetryHeader {
                version: QUIC_VERSION_1,
                dcid: cid(&[1, 2, 3]),
                scid: cid(&[4, 5]),
                token: Bytes::from_static(b"retry-token"),
                integrity_tag: [0x5a; 16],
            }),
            0,
        ),
        (
            Header::VersionNegotiation(VersionNegotiationHeader {
                dcid: cid(&[1]),
                scid: cid(&[2]),
                versions: vec![QUIC_VERSION_1, 0xface_b00c],
            }),
            0,
        ),
        (
            Header::Short(ShortHeader {
                dcid: cid(&[9, 9, 9, 9]),
                spin: true,
                reserved_bits: 0,
                key_phase: false,
                packet_number_len: 4,
                truncated_packet_number: 0xdead_beef,
                payload_len: 12,
            }),
            4,
        ),
    ];
    for (header, short_dcid_len) in cases {
        let payload_len = match &header {
            Header::Long(header) => header.payload_len,
            Header::Short(header) => header.payload_len,
            Header::Retry(_) | Header::VersionNegotiation(_) => 0,
        };
        let mut packet = Vec::new();
        let encoded_layout = header.encode(&mut packet).expect("encode");
        packet.extend(std::iter::repeat_n(0u8, payload_len));
        let decoded = Header::decode(&packet, short_dcid_len).expect("decode");
        assert_eq!(decoded.header, header);
        assert_eq!(decoded.layout, encoded_layout);
        assert_eq!(decoded.header.packet_type(), header.packet_type());
    }
}

#[test]
fn protected_boundaries_match_payload() {
    for kind in [
        LongHeaderKind::Initial,
        LongHeaderKind::ZeroRtt,
        LongHeaderKind::Handshake,
    ] {
        for packet_number_len in 1..=4u8 {
            let payload: Vec<u8> = (0..37u8).collect();
            let header = Header::Long(long(kind, packet_number_len, payload.len()));
            let mut packet = Vec::new();
            let layout = header
                .encode(&mut packet)
                .expect("encode")
                .expect("protected");
            packet.extend_from_slice(&payload);
            assert_eq!(layout.total_len(), Some(packet.len()));
            assert_eq!(&packet[layout.payload_offset..], payload.as_slice());
            let decoded = Header::decode(&packet, 0).expect("decode");
            assert_eq!(decoded.layout.expect("layout"), layout);
            assert_eq!(decoded.header, header);
        }
    }
}

#[test]
fn short_header_payload_is_rest_of_datagram() {
    let payload = b"short-payload";
    let header = Header::Short(ShortHeader {
        dcid: cid(&[7; 8]),
        spin: false,
        reserved_bits: 0,
        key_phase: true,
        packet_number_len: 2,
        truncated_packet_number: 0x1234,
        payload_len: payload.len(),
    });
    let mut packet = Vec::new();
    let layout = header
        .encode(&mut packet)
        .expect("encode")
        .expect("protected");
    packet.extend_from_slice(payload);
    let decoded = Header::decode(&packet, 8).expect("decode");
    assert_eq!(decoded.header, header);
    assert_eq!(
        decoded.layout.expect("layout").payload_len,
        Some(payload.len())
    );
    assert_eq!(&packet[layout.payload_offset..], payload);
}

#[test]
fn transport_parameter_wire_format() {
    let mut buf = Vec::new();
    varint::encode(transport_params::id::INITIAL_MAX_DATA, &mut buf).expect("encode");
    varint::encode(1, &mut buf).expect("encode");
    varint::encode(10, &mut buf).expect("encode");

    let decoded = TransportParameters::decode(&buf).expect("decode");
    assert_eq!(decoded.initial_max_data, Some(10));

    let encoded = decoded.encode_to_vec().expect("encode");
    assert_eq!(encoded, buf);
}

#[test]
fn transport_parameters_all_standard_fields_roundtrip() {
    let parameters = TransportParameters {
        original_destination_connection_id: Some(cid(&[1, 2])),
        max_idle_timeout: Some(1),
        stateless_reset_token: Some([3; 16]),
        max_udp_payload_size: Some(1500),
        initial_max_data: Some(4),
        initial_max_stream_data_bidi_local: Some(5),
        initial_max_stream_data_bidi_remote: Some(6),
        initial_max_stream_data_uni: Some(7),
        initial_max_streams_bidi: Some(8),
        initial_max_streams_uni: Some(9),
        ack_delay_exponent: Some(0),
        max_ack_delay: Some(1),
        disable_active_migration: true,
        preferred_address: Some(PreferredAddress {
            ipv4: std::net::Ipv4Addr::new(10, 0, 0, 1),
            ipv4_port: 443,
            ipv6: std::net::Ipv6Addr::LOCALHOST,
            ipv6_port: 443,
            connection_id: cid(&[0xaa; 20]),
            stateless_reset_token: [0xbb; 16],
        }),
        active_connection_id_limit: Some(2),
        initial_source_connection_id: Some(cid(&[])),
        retry_source_connection_id: Some(cid(&[0xcc])),
        max_datagram_frame_size: Some(1200),
        reset_stream_at: true,
        unknown: vec![UnknownTransportParameter {
            id: 0x1f_0027,
            value: Bytes::from_static(b"grease"),
        }],
    };
    let encoded = parameters.encode_to_vec().expect("encode");
    let decoded = TransportParameters::decode(&encoded).expect("decode");
    assert_eq!(decoded, parameters);
}

#[test]
fn frame_wire_formats() {
    let ping = Frame::Ping.encode_to_vec().expect("encode");
    assert_eq!(ping, [0x01]);

    let max_data = Frame::MaxData(10).encode_to_vec().expect("encode");
    assert_eq!(max_data, [0x10, 0x0a]);

    let stream = Frame::Stream(StreamFrame {
        stream_id: 4,
        offset: 2,
        data: Bytes::from_static(b"abc"),
        fin: true,
        has_length: true,
    });
    assert_eq!(
        stream.encode_to_vec().expect("encode"),
        [0x0f, 0x04, 0x02, 0x03, b'a', b'b', b'c']
    );

    let ack = Frame::Ack(AckFrame {
        largest_acknowledged: 10,
        ack_delay: 0,
        ranges: vec![
            AckRange {
                smallest: 10,
                largest: 10,
            },
            AckRange {
                smallest: 8,
                largest: 8,
            },
        ],
        ecn: None,
    });
    assert_eq!(
        ack.encode_to_vec().expect("encode"),
        [0x02, 0x0a, 0x00, 0x01, 0x00, 0x00, 0x00]
    );

    let close = Frame::ConnectionClose(silent_quic::frame::ConnectionCloseFrame {
        error_code: 0x100,
        frame_type: None,
        reason: Bytes::from_static(b"x"),
    });
    assert_eq!(
        close.encode_to_vec().expect("encode"),
        [0x1d, 0x41, 0x00, 0x01, b'x']
    );
}

#[test]
fn every_frame_type_roundtrip() {
    #[allow(unused_mut)]
    let mut frames = vec![
        Frame::Padding,
        Frame::Ping,
        Frame::Ack(AckFrame {
            largest_acknowledged: 0x1234,
            ack_delay: 0x5678,
            ranges: vec![AckRange {
                smallest: 0x1200,
                largest: 0x1234,
            }],
            ecn: Some(EcnCounts {
                ect0: 1,
                ect1: 2,
                ce: 3,
            }),
        }),
        Frame::ResetStream(silent_quic::frame::ResetStreamFrame {
            stream_id: 1,
            application_error_code: 2,
            final_size: 3,
        }),
        Frame::StopSending(silent_quic::frame::StopSendingFrame {
            stream_id: 4,
            application_error_code: 5,
        }),
        Frame::Crypto(CryptoFrame {
            offset: 6,
            data: Bytes::from_static(b"crypto"),
        }),
        Frame::NewToken(silent_quic::frame::NewTokenFrame {
            token: Bytes::from_static(b"token"),
        }),
        Frame::Stream(StreamFrame {
            stream_id: 7,
            offset: 8,
            data: Bytes::from_static(b"stream"),
            fin: true,
            has_length: true,
        }),
        Frame::MaxData(9),
        Frame::MaxStreamData(silent_quic::frame::MaxStreamDataFrame {
            stream_id: 10,
            maximum_data: 11,
        }),
        Frame::MaxStreams(silent_quic::frame::MaxStreamsFrame {
            direction: Direction::Bidi,
            maximum_streams: 12,
        }),
        Frame::DataBlocked(13),
        Frame::StreamDataBlocked(silent_quic::frame::StreamDataBlockedFrame {
            stream_id: 14,
            stream_data_limit: 15,
        }),
        Frame::StreamsBlocked(silent_quic::frame::StreamsBlockedFrame {
            direction: Direction::Uni,
            stream_limit: 16,
        }),
        Frame::NewConnectionId(NewConnectionIdFrame {
            sequence_number: 17,
            retire_prior_to: 2,
            connection_id: cid(&[1, 2, 3]),
            stateless_reset_token: [0x44; 16],
        }),
        Frame::RetireConnectionId(18),
        Frame::PathChallenge([19; 8]),
        Frame::PathResponse([20; 8]),
        Frame::ConnectionClose(silent_quic::frame::ConnectionCloseFrame {
            error_code: 21,
            frame_type: Some(frame_type::PING),
            reason: Bytes::from_static(b"bye"),
        }),
        Frame::HandshakeDone,
    ];
    #[cfg(feature = "datagram")]
    frames.push(Frame::Datagram(DatagramFrame {
        data: Bytes::from_static(b"dgram"),
        has_length: true,
    }));
    let mut encoded = Vec::new();
    for frame in &frames {
        frame.encode(&mut encoded).expect("encode");
    }
    assert_eq!(
        Frame::decode_all(&encoded, &Limits::default()).expect("decode"),
        frames
    );
}

#[cfg(feature = "datagram")]
#[test]
fn datagram_without_length_uses_packet_boundary() {
    let frame = Frame::Datagram(DatagramFrame {
        data: Bytes::from_static(b"opaque"),
        has_length: false,
    });
    let encoded = frame.encode_to_vec().expect("encode");
    assert_eq!(encoded, [0x30, b'o', b'p', b'a', b'q', b'u', b'e']);
    let (decoded, consumed) = Frame::decode(&encoded, &Limits::default()).expect("decode");
    assert_eq!(consumed, encoded.len());
    assert_eq!(decoded, frame);
}

#[test]
fn header_type_detection_matches_packet_type() {
    let headers = [
        (
            Header::Long(long(LongHeaderKind::Initial, 1, 0)),
            PacketType::Initial,
        ),
        (
            Header::Long(long(LongHeaderKind::ZeroRtt, 1, 0)),
            PacketType::ZeroRtt,
        ),
        (
            Header::Long(long(LongHeaderKind::Handshake, 1, 0)),
            PacketType::Handshake,
        ),
        (
            Header::Retry(RetryHeader {
                version: QUIC_VERSION_1,
                dcid: cid(&[]),
                scid: cid(&[]),
                token: Bytes::from_static(b"t"),
                integrity_tag: [0; 16],
            }),
            PacketType::Retry,
        ),
        (
            Header::VersionNegotiation(VersionNegotiationHeader {
                dcid: cid(&[]),
                scid: cid(&[]),
                versions: vec![QUIC_VERSION_1],
            }),
            PacketType::VersionNegotiation,
        ),
        (
            Header::Short(ShortHeader {
                dcid: cid(&[]),
                spin: false,
                reserved_bits: 0,
                key_phase: false,
                packet_number_len: 1,
                truncated_packet_number: 0,
                payload_len: 0,
            }),
            PacketType::Short,
        ),
    ];
    for (header, expected) in headers {
        assert_eq!(header.packet_type(), expected);
        let mut buf = Vec::new();
        header.encode(&mut buf).expect("encode");
        let decoded = Header::decode(&buf, header.dcid().len()).expect("decode");
        assert_eq!(decoded.header.packet_type(), expected);
    }
}
