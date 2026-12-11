use bytes::Bytes;
use silent_quic::cid::ConnectionId;
use silent_quic::frame::{
    AckFrame, AckRange, CryptoFrame, Direction, EcnCounts, Frame, Limits, MaxStreamDataFrame,
    MaxStreamsFrame, NewConnectionIdFrame, ResetStreamFrame, StreamDataBlockedFrame, StreamFrame,
    StreamsBlockedFrame,
};
use silent_quic::header::{Header, LongHeader, LongHeaderKind, ShortHeader, QUIC_VERSION_1};
use silent_quic::transport_params::TransportParameters;
use silent_quic::{packet_number, varint};

struct Rng(u64);

impl Rng {
    fn next_u64(&mut self) -> u64 {
        let mut value = self.0;
        value ^= value << 13;
        value ^= value >> 7;
        value ^= value << 17;
        self.0 = value;
        value
    }

    fn fill(&mut self, buf: &mut [u8]) {
        for chunk in buf.chunks_mut(8) {
            let value = self.next_u64().to_le_bytes();
            let length = chunk.len();
            chunk.copy_from_slice(&value[..length]);
        }
    }

    fn below(&mut self, limit: u64) -> u64 {
        if limit == 0 {
            0
        } else {
            self.next_u64() % limit
        }
    }
}

fn cid(bytes: &[u8]) -> ConnectionId {
    ConnectionId::from_slice(bytes).expect("cid")
}

#[test]
fn random_bytes_never_panic() {
    let mut rng = Rng(0x0123_4567_89ab_cdef);
    for _ in 0..4000 {
        let length = rng.below(160) as usize;
        let mut buf = vec![0u8; length];
        rng.fill(&mut buf);

        let _ = varint::decode(&buf);
        let _ = packet_number::decode(rng.next_u64() % (1 << 62), rng.next_u64() % (1 << 32), 4);
        let _ = Header::decode(&buf, rng.below(21) as usize);
        let _ = Frame::decode_all(&buf, &Limits::default());
        let _ = TransportParameters::decode(&buf);
    }
}

#[test]
fn mutated_packets_never_panic() {
    let mut rng = Rng(0xdead_beef_cafe_babe);
    let headers = [
        Header::Long(LongHeader {
            kind: LongHeaderKind::Initial,
            version: QUIC_VERSION_1,
            dcid: cid(&[1, 2, 3, 4]),
            scid: cid(&[5, 6]),
            token: Bytes::from_static(b"token"),
            reserved_bits: 0,
            packet_number_len: 4,
            truncated_packet_number: 0x1234_5678,
            payload_len: 16,
        }),
        Header::Short(ShortHeader {
            dcid: cid(&[1, 2, 3, 4]),
            spin: true,
            reserved_bits: 0,
            key_phase: true,
            packet_number_len: 2,
            truncated_packet_number: 0xabcd,
            payload_len: 16,
        }),
    ];
    for header in headers {
        let mut packet = Vec::new();
        header.encode(&mut packet).expect("encode");
        packet.extend_from_slice(&[0x01; 16]);
        for _ in 0..500 {
            let mut mutated = packet.clone();
            let index = rng.below(mutated.len() as u64) as usize;
            mutated[index] = rng.next_u64() as u8;
            let _ = Header::decode(&mutated, 4);
        }
    }
}

#[test]
fn truncated_valid_packets_never_panic() {
    let mut encoded_frames = Vec::new();
    for frame in sample_frames() {
        frame.encode(&mut encoded_frames).expect("encode");
    }
    for length in 0..=encoded_frames.len() {
        let _ = Frame::decode_all(&encoded_frames[..length], &Limits::default());
    }

    let parameters = TransportParameters {
        max_idle_timeout: Some(5),
        initial_max_data: Some(100),
        unknown: vec![silent_quic::transport_params::UnknownTransportParameter {
            id: 0x1f_0001,
            value: Bytes::from_static(b"x"),
        }],
        ..TransportParameters::default()
    };
    let encoded_parameters = parameters.encode_to_vec().expect("encode");
    for length in 0..=encoded_parameters.len() {
        let _ = TransportParameters::decode(&encoded_parameters[..length]);
    }

    let header = Header::Long(LongHeader {
        kind: LongHeaderKind::Handshake,
        version: QUIC_VERSION_1,
        dcid: cid(&[1]),
        scid: cid(&[2]),
        token: Bytes::new(),
        reserved_bits: 0,
        packet_number_len: 3,
        truncated_packet_number: 0x0001_0203,
        payload_len: 8,
    });
    let mut packet = Vec::new();
    header.encode(&mut packet).expect("encode");
    for length in 0..=packet.len() {
        let _ = Header::decode(&packet[..length], 1);
        let _ = Header::decode(&packet[..length], 0);
    }
}

fn sample_frames() -> Vec<Frame> {
    vec![
        Frame::Padding,
        Frame::Ping,
        Frame::Ack(AckFrame {
            largest_acknowledged: 1000,
            ack_delay: 5,
            ranges: vec![
                AckRange {
                    smallest: 990,
                    largest: 1000,
                },
                AckRange {
                    smallest: 900,
                    largest: 950,
                },
            ],
            ecn: Some(EcnCounts {
                ect0: 1,
                ect1: 2,
                ce: 3,
            }),
        }),
        Frame::ResetStream(ResetStreamFrame {
            stream_id: 1,
            application_error_code: 2,
            final_size: 3,
        }),
        Frame::Crypto(CryptoFrame {
            offset: 4,
            data: Bytes::from_static(b"crypto"),
        }),
        Frame::Stream(StreamFrame {
            stream_id: 5,
            offset: 6,
            data: Bytes::from_static(b"stream"),
            fin: true,
            has_length: true,
        }),
        Frame::MaxData(7),
        Frame::MaxStreamData(MaxStreamDataFrame {
            stream_id: 8,
            maximum_data: 9,
        }),
        Frame::MaxStreams(MaxStreamsFrame {
            direction: Direction::Uni,
            maximum_streams: 10,
        }),
        Frame::StreamDataBlocked(StreamDataBlockedFrame {
            stream_id: 11,
            stream_data_limit: 12,
        }),
        Frame::StreamsBlocked(StreamsBlockedFrame {
            direction: Direction::Bidi,
            stream_limit: 13,
        }),
        Frame::NewConnectionId(NewConnectionIdFrame {
            sequence_number: 14,
            retire_prior_to: 13,
            connection_id: cid(&[1, 2, 3, 4]),
            stateless_reset_token: [0x55; 16],
        }),
        Frame::RetireConnectionId(15),
        Frame::PathChallenge([16; 8]),
        Frame::PathResponse([17; 8]),
        Frame::ConnectionClose(silent_quic::frame::ConnectionCloseFrame {
            error_code: 18,
            frame_type: Some(0x08),
            reason: Bytes::from_static(b"reason"),
        }),
        Frame::HandshakeDone,
    ]
}

#[test]
fn random_frame_values_roundtrip() {
    let mut rng = Rng(0x5555_6666_7777_8888);
    for _ in 0..500 {
        let offset = rng.next_u64() % (1 << 40);
        let length = rng.below(64) as usize;
        let mut data = vec![0u8; length];
        rng.fill(&mut data);
        let frame = Frame::Stream(StreamFrame {
            stream_id: rng.next_u64() % (1 << 40),
            offset,
            data: Bytes::from(data),
            fin: rng.next_u64() & 1 == 1,
            has_length: true,
        });
        let encoded = frame.encode_to_vec().expect("encode");
        let (decoded, consumed) = Frame::decode(&encoded, &Limits::default()).expect("decode");
        assert_eq!(consumed, encoded.len());
        assert_eq!(decoded, frame);
    }
}

#[test]
fn random_packet_payloads_roundtrip() {
    let mut rng = Rng(0x9999_aaaa_bbbb_cccc);
    for kind in [
        LongHeaderKind::Initial,
        LongHeaderKind::ZeroRtt,
        LongHeaderKind::Handshake,
    ] {
        for packet_number_len in 1..=4u8 {
            for payload_len in [0usize, 1, 7, 32] {
                let mut payload = vec![0u8; payload_len];
                rng.fill(&mut payload);
                let header = Header::Long(LongHeader {
                    kind,
                    version: QUIC_VERSION_1,
                    dcid: cid(&[1, 2, 3]),
                    scid: cid(&[4, 5]),
                    token: if kind == LongHeaderKind::Initial {
                        Bytes::from_static(b"t")
                    } else {
                        Bytes::new()
                    },
                    reserved_bits: 0,
                    packet_number_len,
                    truncated_packet_number: rng.next_u64()
                        % (1 << (u32::from(packet_number_len) * 8)),
                    payload_len,
                });
                let mut packet = Vec::new();
                let layout = header
                    .encode(&mut packet)
                    .expect("encode")
                    .expect("protected");
                packet.extend_from_slice(&payload);
                let decoded = Header::decode(&packet, 0).expect("decode");
                assert_eq!(decoded.header, header);
                assert_eq!(&packet[layout.payload_offset..], payload.as_slice());
            }
        }
    }
}

#[test]
fn random_ack_ranges_roundtrip() {
    let mut rng = Rng(0xabcd_ef01_2345_6789);
    for _ in 0..200 {
        let largest = rng.next_u64() % (1 << 40);
        let first_length = rng.below(1000);
        let mut ranges = vec![AckRange {
            smallest: largest - first_length,
            largest,
        }];
        for _ in 0..rng.below(5) {
            let gap = rng.below(1000) + 2;
            let length = rng.below(1000);
            let range_largest = match ranges.last() {
                Some(previous) if previous.smallest >= gap => previous.smallest - gap,
                _ => 0,
            };
            if range_largest < length {
                break;
            }
            ranges.push(AckRange {
                smallest: range_largest - length,
                largest: range_largest,
            });
        }
        let frame = Frame::Ack(AckFrame {
            largest_acknowledged: ranges[0].largest,
            ack_delay: rng.next_u64() % 1000,
            ranges,
            ecn: if rng.next_u64() & 1 == 0 {
                None
            } else {
                Some(EcnCounts {
                    ect0: rng.next_u64() % (1 << 62),
                    ect1: rng.next_u64() % (1 << 62),
                    ce: rng.next_u64() % (1 << 62),
                })
            },
        });
        let encoded = frame.encode_to_vec().expect("encode");
        let (decoded, consumed) = Frame::decode(&encoded, &Limits::default()).expect("decode");
        assert_eq!(consumed, encoded.len());
        assert_eq!(decoded, frame);
    }
}
