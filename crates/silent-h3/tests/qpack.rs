use silent_h3::{
    decode_integer, decode_required_insert_count, decode_string, encode_integer,
    encode_required_insert_count, encode_string, encode_string_best, encoded_integer_len,
    huffman_decode, huffman_encode, max_entries, static_find_exact, static_find_name, static_get,
    Decoder, DecoderInstruction, DynamicTable, Encoder, EncoderInstruction, Error, Field,
    FieldLine, FieldSectionPrefix, NameRef, Reader, STATIC_TABLE,
};
fn hex(input: &str) -> Vec<u8> {
    let cleaned: String = input.chars().filter(|c| !c.is_whitespace()).collect();
    cleaned
        .as_bytes()
        .chunks(2)
        .map(|chunk| u8::from_str_radix(core::str::from_utf8(chunk).unwrap(), 16).unwrap())
        .collect()
}

fn add_encoder_stream(encoder: &mut Encoder, decoder: &mut Decoder) {
    let bytes = encoder.take_encoder_stream();
    decoder.feed_encoder_stream(&bytes).unwrap();
}

struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        let mut value = self.0;
        value ^= value << 13;
        value ^= value >> 7;
        value ^= value << 17;
        self.0 = value;
        value
    }

    fn byte(&mut self) -> u8 {
        (self.next() >> 32) as u8
    }

    fn below(&mut self, bound: usize) -> usize {
        if bound == 0 {
            0
        } else {
            (self.next() as usize) % bound
        }
    }
}

#[test]
fn integer_roundtrip_and_boundaries() {
    for prefix in 1..=8u8 {
        let mask = (1u64 << prefix) - 1;
        for value in [
            0,
            1,
            mask.saturating_sub(1),
            mask,
            mask + 1,
            mask + 1000,
            1337,
            u32::MAX as u64,
            1u64 << 62,
            u64::MAX,
        ] {
            let mut encoded = Vec::new();
            encode_integer(value, prefix, &mut encoded).unwrap();
            assert_eq!(
                decode_integer(&encoded, prefix).unwrap(),
                (value, encoded.len())
            );
            assert_eq!(encoded_integer_len(value, prefix).unwrap(), encoded.len());
        }
    }
}

#[test]
fn integer_rfc_examples_and_errors() {
    let mut encoded = Vec::new();
    encode_integer(1337, 5, &mut encoded).unwrap();
    assert_eq!(encoded, vec![0x1f, 0x9a, 0x0a]);
    assert_eq!(decode_integer(&encoded, 5).unwrap(), (1337, 3));

    let mut patterned = Vec::new();
    silent_h3::encode_integer_prefixed(1, 6, 0xc0, &mut patterned).unwrap();
    assert_eq!(decode_integer(&patterned, 6).unwrap().0, 1);

    assert_eq!(decode_integer(&[], 5), Err(Error::Incomplete));
    assert_eq!(decode_integer(&[0x1f], 5), Err(Error::Incomplete));
    assert_eq!(
        decode_integer(&[0x00], 0),
        Err(Error::InvalidIntegerPrefix(0))
    );
    assert_eq!(
        decode_integer(&[0x00], 9),
        Err(Error::InvalidIntegerPrefix(9))
    );
    assert_eq!(
        decode_integer(
            &[0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 0x7f],
            8
        ),
        Err(Error::IntegerOverflow)
    );
}

#[test]
fn huffman_rfc_vectors() {
    let vectors: [(&str, &str); 9] = [
        ("www.example.com", "f1e3c2e5f23a6ba0ab90f4ff"),
        ("no-cache", "a8eb10649cbf"),
        ("custom-key", "25a849e95ba97d7f"),
        ("custom-value", "25a849e95bb8e8b4bf"),
        ("302", "6402"),
        ("private", "aec3771a4b"),
        (
            "Mon, 21 Oct 2013 20:13:21 GMT",
            "d07abe941054d444a8200595040b8166e082a62d1bff",
        ),
        (
            "https://www.example.com",
            "9d29ad171863c78f0b97c8e9ae82ae43d3",
        ),
        ("gzip", "9bd9ab"),
    ];
    for (text, expected) in vectors {
        let encoded = huffman_encode(text.as_bytes());
        assert_eq!(encoded, hex(expected), "{text}");
        assert_eq!(huffman_decode(&encoded).unwrap(), text.as_bytes());
    }
}

#[test]
fn huffman_roundtrip_ascii_cyrillic_and_random() {
    assert_eq!(huffman_encode(b""), Vec::<u8>::new());
    assert_eq!(huffman_decode(&[]).unwrap(), Vec::<u8>::new());

    let cyrillic = "Привет, мир! Это QPACK.".as_bytes();
    let encoded = huffman_encode(cyrillic);
    assert_eq!(huffman_decode(&encoded).unwrap(), cyrillic);

    let all: Vec<u8> = (0..=255u8).collect();
    assert_eq!(huffman_decode(&huffman_encode(&all)).unwrap(), all);

    let mut rng = Rng(0x1234_5678_9abc_def0);
    for _ in 0..64 {
        let length = rng.below(1024);
        let data: Vec<u8> = (0..length).map(|_| rng.byte()).collect();
        assert_eq!(huffman_decode(&huffman_encode(&data)).unwrap(), data);
        assert_eq!(
            silent_h3::huffman_encoded_len(&data),
            huffman_encode(&data).len()
        );
    }
}

#[test]
fn huffman_padding_and_invalid_inputs() {
    assert_eq!(huffman_decode(&[0x1f]).unwrap(), b"a");
    assert_eq!(huffman_decode(&[0x1e]), Err(Error::HuffmanPadding));
    assert_eq!(huffman_decode(&[0x00]), Err(Error::HuffmanPadding));
    assert_eq!(
        huffman_decode(&[0xff, 0xff, 0xff, 0xff]),
        Err(Error::HuffmanEos)
    );
    assert_eq!(huffman_decode(&[0xff; 8]), Err(Error::HuffmanEos));

    let encoded = huffman_encode(b"www.example.com");
    let mut broken = encoded.clone();
    let last = broken.len() - 1;
    broken[last] ^= 0x01;
    assert!(huffman_decode(&broken).is_err());
}

#[test]
fn string_roundtrip_and_errors() {
    let mut raw = Vec::new();
    encode_string(b"value", false, &mut raw).unwrap();
    assert_eq!(decode_string(&raw).unwrap(), (b"value".to_vec(), raw.len()));

    let mut best = Vec::new();
    encode_string_best(b"www.example.com", &mut best).unwrap();
    assert_eq!(best[0] & 0x80, 0x80);
    assert_eq!(decode_string(&best).unwrap().0, b"www.example.com");

    let mut forced = Vec::new();
    encode_string(b"a", true, &mut forced).unwrap();
    assert_eq!(decode_string(&forced).unwrap().0, b"a");

    assert_eq!(decode_string(&[]), Err(Error::Incomplete));
    assert_eq!(decode_string(&[0x05, b'a']), Err(Error::Incomplete));
    assert_eq!(decode_string(&[0x81, 0x00]), Err(Error::HuffmanPadding));
}

#[test]
fn static_table_entries() {
    assert_eq!(STATIC_TABLE.len(), 99);
    assert_eq!(static_get(0).unwrap().name, ":authority");
    assert_eq!(static_get(0).unwrap().value, "");
    assert_eq!(static_get(1).unwrap().name, ":path");
    assert_eq!(static_get(1).unwrap().value, "/");
    assert_eq!(static_get(17).unwrap().value, "GET");
    assert_eq!(static_get(24).unwrap().value, "103");
    assert_eq!(static_get(25).unwrap().value, "200");
    assert_eq!(static_get(52).unwrap().value, "text/html;charset=utf-8");
    assert_eq!(
        static_get(85).unwrap().value,
        "script-src 'none';object-src 'none';base-uri 'none'"
    );
    assert_eq!(static_get(98).unwrap().value, "sameorigin");
    assert_eq!(static_get(99), Err(Error::StaticIndexOutOfRange(99)));
    assert_eq!(static_find_exact(b":method", b"GET"), Some(17));
    assert_eq!(static_find_exact(b":method", b"get"), None);
    assert_eq!(static_find_name(b"content-type"), Some(44));
    assert_eq!(static_find_name(b"missing"), None);
}

#[test]
fn dynamic_table_insert_evict_and_duplicate() {
    let mut table = DynamicTable::new(100);
    assert_eq!(table.capacity(), 0);
    assert_eq!(
        table.insert(b"a".to_vec(), b"b".to_vec()),
        Err(Error::EntryTooLarge {
            size: 34,
            capacity: 0
        })
    );
    table.set_capacity(100).unwrap();
    assert_eq!(table.insert(b"a".to_vec(), b"b".to_vec()).unwrap(), 0);
    assert_eq!(table.insert(b"c".to_vec(), b"d".to_vec()).unwrap(), 1);
    assert_eq!(table.size(), 68);
    assert_eq!(table.insert(b"e".to_vec(), b"f".to_vec()).unwrap(), 2);
    assert_eq!(table.insert_count(), 3);
    assert_eq!(table.first_absolute_index(), 1);
    assert_eq!(table.size(), 68);
    assert!(table.get_absolute(0).is_none());
    assert_eq!(table.get_relative(0).unwrap().name, b"e");
    assert_eq!(table.get_relative(1).unwrap().name, b"c");
    assert!(table.get_relative(2).is_none());
    assert_eq!(table.relative_index_of(2), Some(0));
    assert_eq!(table.relative_index_of(1), Some(1));
    assert_eq!(table.relative_index_of(0), None);

    let duplicated = table.duplicate(0).unwrap();
    assert_eq!(duplicated, 3);
    assert_eq!(table.get_relative(0).unwrap().name, b"e");
    assert_eq!(table.get_relative(1).unwrap().name, b"e");

    table.set_capacity(34).unwrap();
    assert_eq!(table.first_absolute_index(), 3);
    assert_eq!(table.size(), 34);
    table.set_capacity(0).unwrap();
    assert!(table.is_empty());
    assert_eq!(table.first_absolute_index(), 4);
    assert_eq!(
        table.set_capacity(101),
        Err(Error::CapacityLimitExceeded {
            limit: 100,
            requested: 101
        })
    );
}

#[test]
fn dynamic_table_protected_eviction() {
    let mut table = DynamicTable::new(100);
    table.set_capacity(100).unwrap();
    table.insert(b"a".to_vec(), b"b".to_vec()).unwrap();
    table.insert(b"c".to_vec(), b"d".to_vec()).unwrap();
    assert_eq!(
        table.insert_protected(b"e".to_vec(), b"f".to_vec(), |index| index == 0),
        Err(Error::EvictionBlocked)
    );
    assert_eq!(table.insert_count(), 2);
    assert_eq!(
        table.set_capacity_with(34, |index| index == 0),
        Err(Error::EvictionBlocked)
    );
    assert_eq!(table.capacity(), 100);
}

#[test]
fn encoder_instruction_roundtrip_and_rfc_bytes() {
    let instructions = [
        EncoderInstruction::SetDynamicTableCapacity(220),
        EncoderInstruction::InsertWithNameReference {
            static_table: true,
            name_index: 1,
            value: b"sample/path".to_vec(),
        },
        EncoderInstruction::InsertWithNameReference {
            static_table: false,
            name_index: 0,
            value: "значение".as_bytes().to_vec(),
        },
        EncoderInstruction::InsertWithLiteralName {
            name: b"custom-key".to_vec(),
            value: b"custom-value".to_vec(),
        },
        EncoderInstruction::Duplicate { index: 2 },
    ];
    for instruction in instructions {
        let mut encoded = Vec::new();
        instruction.encode(&mut encoded).unwrap();
        let (decoded, consumed) = EncoderInstruction::decode(&encoded).unwrap();
        assert_eq!(decoded, instruction);
        assert_eq!(consumed, encoded.len());
    }

    let mut capacity = Vec::new();
    EncoderInstruction::SetDynamicTableCapacity(220)
        .encode(&mut capacity)
        .unwrap();
    assert_eq!(capacity, hex("3fbd01"));

    let rfc_insert = hex("c00f7777772e6578616d706c652e636f6d");
    let (decoded, consumed) = EncoderInstruction::decode(&rfc_insert).unwrap();
    assert_eq!(
        decoded,
        EncoderInstruction::InsertWithNameReference {
            static_table: true,
            name_index: 0,
            value: b"www.example.com".to_vec(),
        }
    );
    assert_eq!(consumed, rfc_insert.len());

    let rfc_literal = hex("4a637573746f6d2d6b65790c637573746f6d2d76616c7565");
    let (decoded, _) = EncoderInstruction::decode(&rfc_literal).unwrap();
    assert_eq!(
        decoded,
        EncoderInstruction::InsertWithLiteralName {
            name: b"custom-key".to_vec(),
            value: b"custom-value".to_vec(),
        }
    );
    assert_eq!(
        EncoderInstruction::decode(&[0x02]).unwrap().0,
        EncoderInstruction::Duplicate { index: 2 }
    );

    let multi = hex("c10c2f73616d706c652f70617468");
    for cut in 0..multi.len() {
        assert!(EncoderInstruction::decode(&multi[..cut]).is_err());
    }
}

#[test]
fn decoder_instruction_roundtrip_and_rfc_bytes() {
    let instructions = [
        DecoderInstruction::SectionAcknowledgment(4),
        DecoderInstruction::StreamCancellation(0),
        DecoderInstruction::StreamCancellation(1337),
        DecoderInstruction::InsertCountIncrement(1),
        DecoderInstruction::InsertCountIncrement(120),
    ];
    for instruction in instructions {
        let mut encoded = Vec::new();
        instruction.encode(&mut encoded).unwrap();
        let (decoded, consumed) = DecoderInstruction::decode(&encoded).unwrap();
        assert_eq!(decoded, instruction);
        assert_eq!(consumed, encoded.len());
        assert_eq!(instruction.encoded_len().unwrap(), encoded.len());
    }
    assert_eq!(hex("84"), [0x84]);
    let (ack, _) = DecoderInstruction::decode(&[0x84]).unwrap();
    assert_eq!(ack, DecoderInstruction::SectionAcknowledgment(4));
    let (increment, _) = DecoderInstruction::decode(&[0x01]).unwrap();
    assert_eq!(increment, DecoderInstruction::InsertCountIncrement(1));
    let (cancel, _) = DecoderInstruction::decode(&[0x44]).unwrap();
    assert_eq!(cancel, DecoderInstruction::StreamCancellation(4));

    let multi = {
        let mut bytes = Vec::new();
        DecoderInstruction::StreamCancellation(1337)
            .encode(&mut bytes)
            .unwrap();
        bytes
    };
    for cut in 0..multi.len() {
        assert!(DecoderInstruction::decode(&multi[..cut]).is_err());
    }
}

#[test]
fn field_line_roundtrip_and_wire_formats() {
    let lines = [
        FieldLine::Indexed {
            static_table: true,
            index: 1,
        },
        FieldLine::Indexed {
            static_table: false,
            index: 5,
        },
        FieldLine::IndexedPostBase { index: 7 },
        FieldLine::LiteralWithNameReference {
            static_table: true,
            index: 44,
            value: b"text/plain".to_vec(),
            never_indexed: false,
        },
        FieldLine::LiteralWithNameReference {
            static_table: false,
            index: 3,
            value: "значение".as_bytes().to_vec(),
            never_indexed: true,
        },
        FieldLine::LiteralWithPostBaseNameReference {
            index: 9,
            value: b"post".to_vec(),
            never_indexed: false,
        },
        FieldLine::LiteralWithPostBaseNameReference {
            index: 0,
            value: b"secret".to_vec(),
            never_indexed: true,
        },
        FieldLine::LiteralWithLiteralName {
            name: b"x-custom".to_vec(),
            value: b"value".to_vec(),
            never_indexed: false,
        },
        FieldLine::LiteralWithLiteralName {
            name: b"authorization".to_vec(),
            value: b"token".to_vec(),
            never_indexed: true,
        },
    ];
    for line in lines {
        let mut encoded = Vec::new();
        line.encode(&mut encoded).unwrap();
        let (decoded, consumed) = FieldLine::decode(&encoded).unwrap();
        assert_eq!(decoded, line);
        assert_eq!(consumed, encoded.len());
    }

    let rfc = hex("510b2f696e6465782e68746d6c");
    let (line, consumed) = FieldLine::decode(&rfc).unwrap();
    assert_eq!(
        line,
        FieldLine::LiteralWithNameReference {
            static_table: true,
            index: 1,
            value: b"/index.html".to_vec(),
            never_indexed: false,
        }
    );
    assert_eq!(consumed, rfc.len());

    let mut encoded = Vec::new();
    FieldLine::LiteralWithLiteralName {
        name: b"a".to_vec(),
        value: b"b".to_vec(),
        never_indexed: true,
    }
    .encode(&mut encoded)
    .unwrap();
    assert_eq!(encoded[0] & 0xf0, 0x30);

    let (post, _) = FieldLine::decode(&[0x10]).unwrap();
    assert_eq!(post, FieldLine::IndexedPostBase { index: 0 });
    let (post_literal, _) = FieldLine::decode(&[0x08, 0x00]).unwrap();
    assert_eq!(
        post_literal,
        FieldLine::LiteralWithPostBaseNameReference {
            index: 0,
            value: Vec::new(),
            never_indexed: true,
        }
    );

    for cut in 0..rfc.len() {
        assert!(FieldLine::decode(&rfc[..cut]).is_err());
    }
}

#[test]
fn field_section_prefix_roundtrip() {
    let mut encoded = Vec::new();
    FieldSectionPrefix {
        required_insert_count: 0,
        base: 0,
    }
    .encode(220, &mut encoded)
    .unwrap();
    assert_eq!(encoded, vec![0x00, 0x00]);
    assert_eq!(
        FieldSectionPrefix::decode(&encoded, 0, 220).unwrap(),
        (
            FieldSectionPrefix {
                required_insert_count: 0,
                base: 0
            },
            2
        )
    );

    let prefix = FieldSectionPrefix {
        required_insert_count: 2,
        base: 0,
    };
    let mut encoded = Vec::new();
    prefix.encode(220, &mut encoded).unwrap();
    assert_eq!(encoded, vec![0x03, 0x81]);
    assert_eq!(
        FieldSectionPrefix::decode(&encoded, 2, 220).unwrap().0,
        prefix
    );

    for required in 1..=40u64 {
        for base in 0..=required + 2 {
            let prefix = FieldSectionPrefix {
                required_insert_count: required,
                base,
            };
            let mut encoded = Vec::new();
            prefix.encode(220, &mut encoded).unwrap();
            assert_eq!(
                FieldSectionPrefix::decode(&encoded, required, 220)
                    .unwrap()
                    .0,
                prefix
            );
        }
    }

    assert_eq!(max_entries(220), 6);
    assert_eq!(encode_required_insert_count(0, 6).unwrap(), 0);
    assert_eq!(encode_required_insert_count(9, 6).unwrap(), 10);
    assert_eq!(decode_required_insert_count(10, 10, 6).unwrap(), 9);
    assert_eq!(
        encode_required_insert_count(1, 0),
        Err(Error::InvalidRequiredInsertCount)
    );
    assert_eq!(
        decode_required_insert_count(1, 0, 0),
        Err(Error::InvalidRequiredInsertCount)
    );
    assert_eq!(
        decode_required_insert_count(13, 0, 6),
        Err(Error::InvalidRequiredInsertCount)
    );
    assert_eq!(
        FieldSectionPrefix::decode(&[0x00, 0x80], 0, 220),
        Err(Error::InvalidBase)
    );
}

#[test]
fn encoder_decoder_field_section_roundtrip() {
    let mut encoder = Encoder::new(4096);
    let mut decoder = Decoder::new(4096, 100);
    encoder.set_capacity(1024).unwrap();
    assert_eq!(
        decoder
            .feed_encoder_stream(&encoder.take_encoder_stream())
            .unwrap(),
        1
    );

    let first = encoder
        .insert_literal(b"x-custom".to_vec(), b"one".to_vec())
        .unwrap();
    let second = encoder
        .insert_with_name_reference(NameRef::Static(17), b"PATCH".to_vec())
        .unwrap();
    let third = encoder.duplicate(0).unwrap();
    assert_eq!((first, second, third), (0, 1, 2));
    let inserted = decoder
        .feed_encoder_stream(&encoder.take_encoder_stream())
        .unwrap();
    assert_eq!(inserted, 3);
    assert_eq!(decoder.dynamic_table().insert_count(), 3);

    let fields = vec![
        Field::new(":method", "GET"),
        Field::new("x-custom", "one"),
        Field::new("x-custom", "other"),
        Field::new("x-new", "value"),
        Field::sensitive("authorization", "secret"),
        Field::sensitive("x-secret", "hidden"),
    ];
    let section = encoder.encode_field_section(4, &fields).unwrap();
    assert!(encoder.outstanding_sections() > 0);
    let decoded = decoder.decode_field_section(4, &section).unwrap();
    assert_eq!(decoded.fields, fields);
    assert!(decoded.required_insert_count > 0);
    assert_eq!(decoder.blocked_streams(), 0);

    let acknowledgments = decoder.take_decoder_stream();
    assert_eq!(encoder.feed_decoder_stream(&acknowledgments).unwrap(), 1);
    assert_eq!(encoder.outstanding_sections(), 0);
    assert!(encoder.known_received_count() >= decoded.required_insert_count);

    let post_base_fields = vec![Field::new("x-custom", "one"), Field::new(":method", "GET")];
    let post_base = encoder
        .encode_field_section_with_base(5, &post_base_fields, 0)
        .unwrap();
    let post_base_decoded = decoder.decode_field_section(5, &post_base).unwrap();
    assert_eq!(post_base_decoded.fields, post_base_fields);
    assert_eq!(post_base_decoded.base, 0);
    assert_eq!(post_base_decoded.required_insert_count, 1);
    encoder
        .feed_decoder_stream(&decoder.take_decoder_stream())
        .unwrap();
    assert_eq!(encoder.outstanding_sections(), 0);

    let large = encoder
        .insert_literal(b"large".to_vec(), vec![b'x'; 900])
        .unwrap();
    assert_eq!(large, 3);
    assert_eq!(
        decoder
            .feed_encoder_stream(&encoder.take_encoder_stream())
            .unwrap(),
        1
    );
    assert_eq!(decoder.dynamic_table().insert_count(), 4);
}

#[test]
fn incremental_stream_feeding() {
    let mut encoder = Encoder::new(4096);
    encoder.set_capacity(512).unwrap();
    encoder
        .insert_literal(b"a".to_vec(), b"1".to_vec())
        .unwrap();
    encoder
        .insert_literal(b"b".to_vec(), b"2".to_vec())
        .unwrap();
    let bytes = encoder.take_encoder_stream();

    let mut decoder = Decoder::new(4096, 10);
    for byte in &bytes {
        decoder.feed_encoder_stream(&[*byte]).unwrap();
    }
    assert_eq!(decoder.dynamic_table().insert_count(), 2);
    assert_eq!(decoder.pending_encoder_stream_bytes(), 0);

    let section = encoder
        .encode_field_section(8, &[Field::new("a", "1"), Field::new("b", "2")])
        .unwrap();
    let decoded = decoder.decode_field_section(8, &section).unwrap();
    assert_eq!(decoded.fields.len(), 2);
    let acknowledgment = decoder.take_decoder_stream();
    for byte in &acknowledgment {
        encoder.feed_decoder_stream(&[*byte]).unwrap();
    }
    assert_eq!(encoder.outstanding_sections(), 0);
}

#[test]
fn blocked_streams_and_cancellation() {
    let mut encoder = Encoder::new(4096);
    encoder.set_capacity(512).unwrap();
    encoder
        .insert_literal(b"a".to_vec(), b"1".to_vec())
        .unwrap();
    let section = encoder
        .encode_field_section(1, &[Field::new("a", "1")])
        .unwrap();
    let encoder_bytes = encoder.take_encoder_stream();

    let mut decoder = Decoder::new(4096, 1);
    assert_eq!(
        decoder.decode_field_section(1, &section),
        Err(Error::Blocked {
            required: 1,
            available: 0
        })
    );
    assert_eq!(decoder.blocked_streams(), 1);
    assert_eq!(
        decoder.decode_field_section(2, &section),
        Err(Error::TooManyBlockedStreams { limit: 1 })
    );

    decoder.feed_encoder_stream(&encoder_bytes).unwrap();
    let decoded = decoder.decode_field_section(1, &section).unwrap();
    assert_eq!(decoded.fields, vec![Field::new("a", "1")]);
    assert_eq!(decoder.blocked_streams(), 0);

    decoder.cancel_stream(1).unwrap();
    let cancellation = decoder.take_decoder_stream();
    encoder.feed_decoder_stream(&cancellation).unwrap();
    assert_eq!(encoder.outstanding_sections(), 0);
}

#[test]
fn insert_count_increment_and_duplicate_ack() {
    let mut encoder = Encoder::new(4096);
    let mut decoder = Decoder::new(4096, 10);
    encoder.set_capacity(1024).unwrap();
    encoder
        .insert_literal(b"a".to_vec(), b"1".to_vec())
        .unwrap();
    encoder
        .insert_literal(b"b".to_vec(), b"2".to_vec())
        .unwrap();
    decoder
        .feed_encoder_stream(&encoder.take_encoder_stream())
        .unwrap();
    assert!(decoder.acknowledge_inserts().unwrap());
    assert!(!decoder.acknowledge_inserts().unwrap());
    assert_eq!(
        encoder
            .feed_decoder_stream(&decoder.take_decoder_stream())
            .unwrap(),
        1
    );
    assert_eq!(encoder.known_received_count(), 2);

    assert_eq!(
        encoder.feed_decoder_stream(&[0x00]),
        Err(Error::ZeroIncrement)
    );
    assert_eq!(
        encoder.feed_decoder_stream(&[0x05]),
        Err(Error::IncrementOverflow {
            known: 7,
            insert_count: 2
        })
    );
}

#[test]
fn malformed_field_sections_do_not_panic() {
    let mut decoder = Decoder::new(4096, 4);
    assert_eq!(decoder.decode_field_section(1, &[]), Err(Error::Incomplete));
    assert_eq!(
        decoder.decode_field_section(1, &[0x00]),
        Err(Error::Incomplete)
    );
    assert_eq!(
        decoder.decode_field_section(1, &[0x00, 0x00, 0xff]),
        Err(Error::Incomplete)
    );
    assert_eq!(
        decoder.decode_field_section(1, &[0x00, 0x00, 0x80]),
        Err(Error::DynamicIndexOutOfRange(0))
    );
    assert_eq!(
        decoder.decode_field_section(1, &[0x00, 0x00, 0x10]),
        Err(Error::PostBaseIndexOutOfRange(0))
    );
    assert_eq!(
        decoder.decode_field_section(1, &[0x00, 0x00, 0xff, 0x24]),
        Err(Error::StaticIndexOutOfRange(99))
    );
    assert_eq!(
        decoder.decode_field_section(1, &[0x00, 0x80]),
        Err(Error::InvalidBase)
    );
    assert_eq!(
        decoder.decode_field_section(1, &[0xff, 0x00]),
        Err(Error::InvalidRequiredInsertCount)
    );

    let rfc = hex("0000510b2f696e6465782e68746d6c");
    for cut in 3..rfc.len() {
        assert!(decoder.decode_field_section(2, &rfc[..cut]).is_err());
    }
    let valid = decoder.decode_field_section(2, &rfc).unwrap();
    assert_eq!(valid.fields, vec![Field::new(":path", "/index.html")]);
}

#[test]
fn fuzz_like_random_inputs_do_not_panic() {
    let mut rng = Rng(0xdead_beef_cafe_babe);
    for _ in 0..2000 {
        let length = rng.below(96);
        let data: Vec<u8> = (0..length).map(|_| rng.byte()).collect();

        let _ = huffman_decode(&data);
        let _ = decode_string(&data);
        let _ = EncoderInstruction::decode(&data);
        let _ = DecoderInstruction::decode(&data);
        let _ = FieldLine::decode(&data);
        let _ = FieldSectionPrefix::decode(&data, rng.next() % 64, 2048);
        for prefix in 1..=8 {
            let _ = decode_integer(&data, prefix);
        }

        let mut decoder = Decoder::new(2048, 4);
        let _ = decoder.feed_encoder_stream(&data);
        let _ = decoder.decode_field_section(rng.next() % 16, &data);
    }

    let mut encoder = Encoder::new(2048);
    for _ in 0..200 {
        let length = rng.below(32);
        let data: Vec<u8> = (0..length).map(|_| rng.byte()).collect();
        let _ = encoder.feed_decoder_stream(&data);
    }
}

#[test]
fn rfc_qpack_example_sequence() {
    let mut decoder = Decoder::new(220, 100);
    let encoder_stream = hex(concat!(
        "3fbd01",
        "c00f7777772e6578616d706c652e636f6d",
        "c10c2f73616d706c652f70617468"
    ));
    assert_eq!(decoder.feed_encoder_stream(&encoder_stream).unwrap(), 3);
    assert_eq!(decoder.dynamic_table().capacity(), 220);
    assert_eq!(decoder.dynamic_table().insert_count(), 2);
    assert_eq!(decoder.dynamic_table().size(), 106);

    let section = hex("03811011");
    let decoded = decoder.decode_field_section(4, &section).unwrap();
    assert_eq!(decoded.required_insert_count, 2);
    assert_eq!(decoded.base, 0);
    assert_eq!(
        decoded.fields,
        vec![
            Field::new(":authority", "www.example.com"),
            Field::new(":path", "/sample/path"),
        ]
    );
    assert_eq!(decoder.take_decoder_stream(), hex("84"));

    let speculative = hex("4a637573746f6d2d6b65790c637573746f6d2d76616c7565");
    assert_eq!(decoder.feed_encoder_stream(&speculative).unwrap(), 1);
    assert!(decoder.acknowledge_inserts().unwrap());
    assert_eq!(decoder.take_decoder_stream(), hex("01"));

    assert_eq!(decoder.feed_encoder_stream(&hex("02")).unwrap(), 1);
    assert_eq!(decoder.dynamic_table().insert_count(), 4);
    assert_eq!(
        decoder.dynamic_table().get_relative(0).unwrap().name,
        b":authority"
    );
    assert_eq!(
        decoder.dynamic_table().get_relative(0).unwrap().value,
        b"www.example.com"
    );
}

#[test]
fn dynamic_name_reference_survives_eviction() {
    let mut encoder = Encoder::new(220);
    let mut decoder = Decoder::new(220, 10);
    encoder.set_capacity(34).unwrap();
    encoder
        .insert_literal(b"a".to_vec(), b"1".to_vec())
        .unwrap();
    encoder
        .insert_with_name_reference(NameRef::Dynamic(0), b"2".to_vec())
        .unwrap();
    assert_eq!(encoder.dynamic_table().insert_count(), 2);
    assert_eq!(encoder.dynamic_table().first_absolute_index(), 1);

    add_encoder_stream(&mut encoder, &mut decoder);
    assert_eq!(decoder.dynamic_table().insert_count(), 2);
    assert_eq!(decoder.dynamic_table().first_absolute_index(), 1);
    let entry = decoder.dynamic_table().get_relative(0).unwrap();
    assert_eq!(entry.name, b"a");
    assert_eq!(entry.value, b"2");
}

#[test]
fn reader_tracks_positions() {
    let mut reader = Reader::new(&[0x05, b'h', b'e', b'l', b'l', b'o', 0x7f]);
    assert_eq!(reader.remaining(), 7);
    assert_eq!(reader.peek().unwrap(), 0x05);
    assert_eq!(reader.read_string(8).unwrap(), b"hello");
    assert_eq!(reader.position(), 6);
    assert_eq!(reader.read_u8().unwrap(), 0x7f);
    assert!(reader.is_empty());
    assert_eq!(reader.read_u8(), Err(Error::Incomplete));
    assert_eq!(reader.skip(1), Err(Error::Incomplete));
}
