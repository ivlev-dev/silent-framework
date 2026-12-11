use silent_hpack::huffman;
use silent_hpack::int::{decode_integer, encode_integer_prefixed};
use silent_hpack::static_table;
use silent_hpack::string::{decode_string, encode_string};
use silent_hpack::{Decoder, DynamicTable, Encoder, Error, HeaderField, Indexing, Limits};

fn hex(text: &str) -> Vec<u8> {
    let mut out = Vec::new();
    let mut high: Option<u8> = None;
    for ch in text.chars() {
        let Some(digit) = ch.to_digit(16) else {
            continue;
        };
        let digit = digit as u8;
        match high {
            Some(current) => {
                out.push((current << 4) | digit);
                high = None;
            }
            None => high = Some(digit),
        }
    }
    out
}

fn fields(pairs: &[(&str, &str)]) -> Vec<HeaderField> {
    pairs
        .iter()
        .map(|&(name, value)| HeaderField::new(name, value))
        .collect()
}

fn triplets(headers: &[HeaderField]) -> Vec<(Vec<u8>, Vec<u8>)> {
    headers
        .iter()
        .map(|field| (field.name.clone(), field.value.clone()))
        .collect()
}

fn expected(pairs: &[(&str, &str)]) -> Vec<(Vec<u8>, Vec<u8>)> {
    pairs
        .iter()
        .map(|&(name, value)| (name.as_bytes().to_vec(), value.as_bytes().to_vec()))
        .collect()
}

#[test]
fn integer_rfc_examples() {
    let mut out = Vec::new();
    encode_integer_prefixed(10, 5, 0, &mut out).unwrap();
    assert_eq!(out, vec![0x0a]);

    out.clear();
    encode_integer_prefixed(1337, 5, 0, &mut out).unwrap();
    assert_eq!(out, vec![0x1f, 0x9a, 0x0a]);

    out.clear();
    encode_integer_prefixed(42, 8, 0, &mut out).unwrap();
    assert_eq!(out, vec![0x2a]);
}

#[test]
fn integer_roundtrip() {
    let values = [
        0u64,
        1,
        30,
        31,
        127,
        128,
        255,
        256,
        1337,
        u32::MAX as u64,
        u64::MAX,
    ];
    for value in values {
        for prefix in 1..=8 {
            let mut out = Vec::new();
            encode_integer_prefixed(value, prefix, 0, &mut out).unwrap();
            let (decoded, consumed) = decode_integer(&out, prefix).unwrap();
            assert_eq!(decoded, value);
            assert_eq!(consumed, out.len());
        }
    }
}

#[test]
fn integer_errors() {
    assert_eq!(decode_integer(&[], 5), Err(Error::Incomplete));
    assert_eq!(decode_integer(&[0x1f], 5), Err(Error::Incomplete));
    assert!(matches!(
        decode_integer(&[0xff; 16], 5),
        Err(Error::IntegerOverflow)
    ));
    assert_eq!(
        decode_integer(&[0x00], 0),
        Err(Error::InvalidIntegerPrefix(0))
    );
    assert_eq!(
        decode_integer(&[0x00], 9),
        Err(Error::InvalidIntegerPrefix(9))
    );
}

#[test]
fn string_roundtrip() {
    let inputs: [&[u8]; 5] = [
        b"",
        b"www.example.com",
        b"custom-header",
        b"foo=ASDJKHQKBZXOQWEOPIUAXQWEOIU; max-age=3600; version=1",
        &[0, 1, 2, 127, 128, 255],
    ];
    for input in inputs {
        for use_huffman in [false, true] {
            let mut out = Vec::new();
            encode_string(input, use_huffman, &mut out).unwrap();
            let (decoded, consumed) = decode_string(&out, 4096).unwrap();
            assert_eq!(decoded, input);
            assert_eq!(consumed, out.len());
        }
    }
}

#[test]
fn huffman_known_vector_and_all_bytes() {
    assert_eq!(
        huffman::encode(b"www.example.com"),
        hex("f1e3c2e5f23a6ba0ab90f4ff")
    );

    let all: Vec<u8> = (0..=255u8).collect();
    let encoded = huffman::encode(&all);
    assert_eq!(huffman::encoded_len(&all), encoded.len());
    assert_eq!(huffman::decode(&encoded).unwrap(), all);
}

#[test]
fn huffman_padding_and_eos() {
    assert_eq!(
        huffman::decode(&[0xff, 0xff, 0xff, 0xff]),
        Err(Error::HuffmanEos)
    );
    assert_eq!(huffman::decode(&[0xff]), Err(Error::HuffmanPadding));
    assert_eq!(huffman::decode(&[0x00]), Err(Error::HuffmanPadding));
    assert_eq!(
        huffman::decode_limited(&huffman::encode(b"abcdef"), 3),
        Err(Error::StringTooLong {
            limit: 3,
            actual: 4
        })
    );
}

#[test]
fn static_table_indices() {
    assert_eq!(static_table::STATIC_TABLE.len(), 61);
    assert_eq!(static_table::get(1).unwrap().name, ":authority");
    assert_eq!(static_table::get(1).unwrap().value, "");
    assert_eq!(static_table::get(2).unwrap().name, ":method");
    assert_eq!(static_table::get(2).unwrap().value, "GET");
    assert_eq!(static_table::get(3).unwrap().value, "POST");
    assert_eq!(static_table::get(8).unwrap().value, "200");
    assert_eq!(static_table::get(16).unwrap().value, "gzip, deflate");
    assert_eq!(static_table::get(61).unwrap().name, "www-authenticate");
    assert!(matches!(static_table::get(0), Err(Error::InvalidIndex(0))));
    assert_eq!(static_table::get(62), Err(Error::StaticIndexOutOfRange(62)));
    assert_eq!(static_table::find_exact(b":method", b"GET"), Some(2));
    assert_eq!(static_table::find_name(b":status"), Some(8));
    assert_eq!(static_table::find_name(b"x-unknown"), None);
}

#[test]
fn dynamic_table_insert_evict_and_limits() {
    let mut table = DynamicTable::new(70);
    table.insert(b"a", b"a").unwrap();
    table.insert(b"b", b"b").unwrap();
    assert_eq!(table.len(), 2);
    assert_eq!(table.size(), 68);
    assert_eq!(table.get(1).unwrap().name(), b"b");
    assert_eq!(table.get(2).unwrap().name(), b"a");

    table.insert(b"c", b"c").unwrap();
    assert_eq!(table.len(), 2);
    assert_eq!(table.size(), 68);
    assert_eq!(table.get(1).unwrap().name(), b"c");
    assert_eq!(table.get(2).unwrap().name(), b"b");

    table
        .insert(b"oversized-name-that-does-not-fit-at-all", b"value")
        .unwrap();
    assert!(table.is_empty());
    assert_eq!(table.size(), 0);

    assert_eq!(
        table.set_max_size(71),
        Err(Error::TableSizeLimitExceeded {
            requested: 71,
            limit: 70
        })
    );
    table.set_max_size(0).unwrap();
    assert!(table.is_empty());
    table.set_capacity_limit(128).unwrap();
    table.set_max_size(128).unwrap();
    assert_eq!(table.max_size(), 128);
}

#[test]
fn rfc_c2_field_representations() {
    let indexed = hex("400a 6375 7374 6f6d 2d6b 6579 0d63 7573 746f 6d2d 6865 6164 6572");
    let mut decoder = Decoder::new(4096);
    let (headers, consumed) = decoder.decode(&indexed).unwrap();
    assert_eq!(consumed, indexed.len());
    assert_eq!(headers[0].name, b"custom-key");
    assert_eq!(headers[0].value, b"custom-header");
    assert_eq!(headers[0].indexing, Indexing::Incremental);
    assert_eq!(decoder.table_len(), 1);
    assert_eq!(decoder.table_size(), 55);

    let mut encoder = Encoder::new(4096);
    encoder.set_huffman(false);
    assert_eq!(
        encoder
            .encode(&fields(&[("custom-key", "custom-header")]))
            .unwrap(),
        indexed
    );

    let without = hex("040c 2f73 616d 706c 652f 7061 7468");
    let mut decoder = Decoder::new(4096);
    let (headers, _) = decoder.decode(&without).unwrap();
    assert_eq!(headers[0].indexing, Indexing::WithoutIndexing);
    assert_eq!(headers[0].value, b"/sample/path");
    assert_eq!(decoder.table_len(), 0);

    let mut encoder = Encoder::new(4096);
    encoder.set_huffman(false);
    assert_eq!(
        encoder
            .encode(&[HeaderField::with_indexing(
                ":path",
                "/sample/path",
                Indexing::WithoutIndexing
            )])
            .unwrap(),
        without
    );

    let never = hex("1008 7061 7373 776f 7264 0673 6563 7265 74");
    let mut decoder = Decoder::new(4096);
    let (headers, _) = decoder.decode(&never).unwrap();
    assert_eq!(headers[0].indexing, Indexing::NeverIndexed);
    assert_eq!(headers[0].name, b"password");
    assert_eq!(decoder.table_len(), 0);

    let mut encoder = Encoder::new(4096);
    encoder.set_huffman(false);
    assert_eq!(
        encoder
            .encode(&[HeaderField::sensitive("password", "secret")])
            .unwrap(),
        never
    );

    let mut encoder = Encoder::new(4096);
    assert_eq!(
        encoder.encode(&fields(&[(":method", "GET")])).unwrap(),
        vec![0x82]
    );
    let mut decoder = Decoder::new(4096);
    let (headers, consumed) = decoder.decode(&[0x82]).unwrap();
    assert_eq!(consumed, 1);
    assert_eq!(headers[0].name, b":method");
    assert_eq!(headers[0].value, b"GET");

    let mut encoder = Encoder::new(4096);
    encoder.set_huffman(false);
    let forced_literal = encoder
        .encode(&[HeaderField::with_indexing(
            ":method",
            "GET",
            Indexing::WithoutIndexing,
        )])
        .unwrap();
    assert_eq!(forced_literal, hex("0203 4745 54"));
    let mut decoder = Decoder::new(4096);
    let (headers, _) = decoder.decode(&forced_literal).unwrap();
    assert_eq!(headers[0].indexing, Indexing::WithoutIndexing);

    let mut encoder = Encoder::new(4096);
    encoder.set_huffman(false);
    let never_static = encoder
        .encode(&[HeaderField::with_indexing(
            ":method",
            "GET",
            Indexing::NeverIndexed,
        )])
        .unwrap();
    assert_eq!(never_static, hex("1203 4745 54"));
    let mut decoder = Decoder::new(4096);
    let (headers, _) = decoder.decode(&never_static).unwrap();
    assert_eq!(headers[0].indexing, Indexing::NeverIndexed);
}

fn assert_request_vectors(huffman: bool, steps: &[(&[(&str, &str)], &str)]) {
    let mut encoder = Encoder::new(4096);
    encoder.set_huffman(huffman);
    let mut decoder = Decoder::new(4096);
    for (pairs, vector) in steps {
        let vector = hex(vector);
        let (decoded, consumed) = decoder.decode(&vector).unwrap();
        assert_eq!(consumed, vector.len());
        assert_eq!(triplets(&decoded), expected(pairs));
        assert_eq!(encoder.encode(&fields(pairs)).unwrap(), vector);
    }
}

#[test]
fn rfc_c3_requests_without_huffman() {
    assert_request_vectors(
        false,
        &[
            (
                &[
                    (":method", "GET"),
                    (":scheme", "http"),
                    (":path", "/"),
                    (":authority", "www.example.com"),
                ],
                "8286 8441 0f77 7777 2e65 7861 6d70 6c65 2e63 6f6d",
            ),
            (
                &[
                    (":method", "GET"),
                    (":scheme", "http"),
                    (":path", "/"),
                    (":authority", "www.example.com"),
                    ("cache-control", "no-cache"),
                ],
                "8286 84be 5808 6e6f 2d63 6163 6865",
            ),
            (
                &[
                    (":method", "GET"),
                    (":scheme", "https"),
                    (":path", "/index.html"),
                    (":authority", "www.example.com"),
                    ("custom-key", "custom-value"),
                ],
                "8287 85bf 400a 6375 7374 6f6d 2d6b 6579 0c63 7573 746f 6d2d 7661 6c75 65",
            ),
        ],
    );
}

#[test]
fn rfc_c4_requests_with_huffman() {
    assert_request_vectors(
        true,
        &[
            (
                &[
                    (":method", "GET"),
                    (":scheme", "http"),
                    (":path", "/"),
                    (":authority", "www.example.com"),
                ],
                "8286 8441 8cf1 e3c2 e5f2 3a6b a0ab 90f4 ff",
            ),
            (
                &[
                    (":method", "GET"),
                    (":scheme", "http"),
                    (":path", "/"),
                    (":authority", "www.example.com"),
                    ("cache-control", "no-cache"),
                ],
                "8286 84be 5886 a8eb 1064 9cbf",
            ),
            (
                &[
                    (":method", "GET"),
                    (":scheme", "https"),
                    (":path", "/index.html"),
                    (":authority", "www.example.com"),
                    ("custom-key", "custom-value"),
                ],
                "8287 85bf 4088 25a8 49e9 5ba9 7d7f 8925 a849 e95b b8e8 b4bf",
            ),
        ],
    );
}

fn assert_response_vectors(huffman: bool, steps: &[(&[(&str, &str)], &str)]) {
    let mut encoder = Encoder::new(256);
    encoder.set_huffman(huffman);
    let mut decoder = Decoder::new(256);
    for (pairs, vector) in steps {
        let vector = hex(vector);
        let (decoded, consumed) = decoder.decode(&vector).unwrap();
        assert_eq!(consumed, vector.len());
        assert_eq!(triplets(&decoded), expected(pairs));
        assert_eq!(encoder.encode(&fields(pairs)).unwrap(), vector);
    }
}

#[test]
fn rfc_c5_responses_without_huffman() {
    assert_response_vectors(
        false,
        &[
            (
                &[
                    (":status", "302"),
                    ("cache-control", "private"),
                    ("date", "Mon, 21 Oct 2013 20:13:21 GMT"),
                    ("location", "https://www.example.com"),
                ],
                "4803 3330 3258 0770 7269 7661 7465 611d 4d6f 6e2c 2032 3120 4f63 7420 3230 3133 2032 303a 3133 3a32 3120 474d 546e 1768 7474 7073 3a2f 2f77 7777 2e65 7861 6d70 6c65 2e63 6f6d",
            ),
            (
                &[
                    (":status", "307"),
                    ("cache-control", "private"),
                    ("date", "Mon, 21 Oct 2013 20:13:21 GMT"),
                    ("location", "https://www.example.com"),
                ],
                "4803 3330 37c1 c0bf",
            ),
            (
                &[
                    (":status", "200"),
                    ("cache-control", "private"),
                    ("date", "Mon, 21 Oct 2013 20:13:22 GMT"),
                    ("location", "https://www.example.com"),
                    ("content-encoding", "gzip"),
                    (
                        "set-cookie",
                        "foo=ASDJKHQKBZXOQWEOPIUAXQWEOIU; max-age=3600; version=1",
                    ),
                ],
                "88c1 611d 4d6f 6e2c 2032 3120 4f63 7420 3230 3133 2032 303a 3133 3a32 3220 474d 54c0 5a04 677a 6970 7738 666f 6f3d 4153 444a 4b48 514b 425a 584f 5157 454f 5049 5541 5851 5745 4f49 553b 206d 6178 2d61 6765 3d33 3630 303b 2076 6572 7369 6f6e 3d31",
            ),
        ],
    );
}

#[test]
fn rfc_c6_responses_with_huffman() {
    assert_response_vectors(
        true,
        &[
            (
                &[
                    (":status", "302"),
                    ("cache-control", "private"),
                    ("date", "Mon, 21 Oct 2013 20:13:21 GMT"),
                    ("location", "https://www.example.com"),
                ],
                "4882 6402 5885 aec3 771a 4b61 96d0 7abe 9410 54d4 44a8 2005 9504 0b81 66e0 82a6 2d1b ff6e 919d 29ad 1718 63c7 8f0b 97c8 e9ae 82ae 43d3",
            ),
            (
                &[
                    (":status", "307"),
                    ("cache-control", "private"),
                    ("date", "Mon, 21 Oct 2013 20:13:21 GMT"),
                    ("location", "https://www.example.com"),
                ],
                "4883 640e ffc1 c0bf",
            ),
            (
                &[
                    (":status", "200"),
                    ("cache-control", "private"),
                    ("date", "Mon, 21 Oct 2013 20:13:22 GMT"),
                    ("location", "https://www.example.com"),
                    ("content-encoding", "gzip"),
                    (
                        "set-cookie",
                        "foo=ASDJKHQKBZXOQWEOPIUAXQWEOIU; max-age=3600; version=1",
                    ),
                ],
                "88c1 6196 d07a be94 1054 d444 a820 0595 040b 8166 e084 a62d 1bff c05a 839b d9ab 77ad 94e7 821d d7f2 e6c7 b335 dfdf cd5b 3960 d5af 2708 7f36 72c1 ab27 0fb5 291f 9587 3160 65c0 03ed 4ee5 b106 3d50 07",
            ),
        ],
    );
}

#[test]
fn partial_feed_roundtrip() {
    let mut encoder = Encoder::new(4096);
    let block = encoder
        .encode(&fields(&[
            (":method", "GET"),
            (":path", "/"),
            ("x-test", "value"),
        ]))
        .unwrap();
    for split in 0..=block.len() {
        let mut decoder = Decoder::new(4096);
        assert_eq!(decoder.feed(&block[..split]).unwrap(), split);
        assert_eq!(decoder.feed(&block[split..]).unwrap(), block.len() - split);
        let (headers, consumed) = decoder.finish().unwrap();
        assert_eq!(consumed, block.len());
        assert_eq!(headers.len(), 3);
    }

    let mut decoder = Decoder::new(4096);
    for byte in &block {
        assert_eq!(decoder.feed(std::slice::from_ref(byte)).unwrap(), 1);
    }
    let (headers, consumed) = decoder.finish().unwrap();
    assert_eq!(consumed, block.len());
    assert_eq!(headers.len(), 3);
}

#[test]
fn incomplete_input_rolls_back_dynamic_table() {
    let mut encoder = Encoder::new(4096);
    let block = encoder
        .encode(&fields(&[("x-a", "1"), ("x-b", "2")]))
        .unwrap();
    let mut decoder = Decoder::new(4096);
    assert_eq!(
        decoder.decode(&block[..block.len() - 1]).unwrap_err(),
        Error::Incomplete
    );
    assert_eq!(decoder.table_len(), 0);
    let (headers, consumed) = decoder.decode(&block).unwrap();
    assert_eq!(consumed, block.len());
    assert_eq!(headers.len(), 2);
    assert_eq!(decoder.table_len(), 2);
}

#[test]
fn decoder_limits_prevent_hpack_bomb() {
    let mut decoder = Decoder::with_limits(Limits {
        max_header_count: 2,
        ..Limits::default()
    });
    assert_eq!(
        decoder.decode(&[0x82, 0x82, 0x82]).unwrap_err(),
        Error::TooManyHeaders { limit: 2 }
    );

    let mut decoder = Decoder::with_limits(Limits {
        max_header_list_size: 32,
        ..Limits::default()
    });
    assert!(matches!(
        decoder.decode(&[0x82]),
        Err(Error::HeaderListTooLarge { limit: 32, .. })
    ));

    let mut encoder = Encoder::new(4096);
    let block = encoder
        .encode(&[HeaderField::with_indexing(
            "x-long",
            "0123456789",
            Indexing::WithoutIndexing,
        )])
        .unwrap();
    let mut decoder = Decoder::with_limits(Limits {
        max_string_size: 5,
        ..Limits::default()
    });
    assert!(matches!(
        decoder.decode(&block),
        Err(Error::StringTooLong { limit: 5, .. })
    ));

    let mut decoder = Decoder::new(4096);
    let mut block = Vec::new();
    encode_integer_prefixed(8192, 5, 0x20, &mut block).unwrap();
    assert_eq!(
        decoder.decode(&block).unwrap_err(),
        Error::TableSizeLimitExceeded {
            requested: 8192,
            limit: 4096
        }
    );
}

#[test]
fn size_update_rules() {
    let mut encoder = Encoder::new(4096);
    encoder.set_max_table_size(0).unwrap();
    let block = encoder.encode(&fields(&[(":method", "GET")])).unwrap();
    assert_eq!(block, vec![0x20, 0x82]);

    let mut decoder = Decoder::new(4096);
    let (headers, consumed) = decoder.decode(&block).unwrap();
    assert_eq!(consumed, 2);
    assert_eq!(headers.len(), 1);
    assert_eq!(decoder.max_table_size(), 0);

    let mut decoder = Decoder::new(4096);
    let mut invalid = vec![0x82];
    encode_integer_prefixed(0, 5, 0x20, &mut invalid).unwrap();
    assert_eq!(
        decoder.decode(&invalid).unwrap_err(),
        Error::TableSizeUpdateNotAllowed
    );
}

#[test]
fn encoder_never_indexed_and_eviction() {
    let mut encoder = Encoder::new(80);
    encoder.set_huffman(false);
    let block = encoder
        .encode(&[HeaderField::sensitive("authorization", "secret")])
        .unwrap();
    assert_eq!(block[0] & 0xf0, 0x10);
    assert_eq!(encoder.table_len(), 0);

    let mut decoder = Decoder::new(80);
    let (headers, _) = decoder.decode(&block).unwrap();
    assert_eq!(headers[0].indexing, Indexing::NeverIndexed);
    assert_eq!(decoder.table_len(), 0);

    let mut encoder = Encoder::new(70);
    for index in 0..5 {
        let name = format!("x-{index}");
        let block = encoder.encode(&fields(&[(&name, "v")])).unwrap();
        let mut decoder = Decoder::new(70);
        decoder.decode(&block).unwrap();
    }
    assert!(encoder.table_len() <= 2);
    assert!(encoder.table_size() <= 70);
}

#[test]
fn finish_incomplete_preserves_buffer() {
    let mut encoder = Encoder::new(4096);
    let block = encoder
        .encode(&fields(&[("x-a", "1"), ("x-b", "2")]))
        .unwrap();
    let mut decoder = Decoder::new(4096);
    decoder.feed(&block[..block.len() - 1]).unwrap();
    assert_eq!(decoder.finish().unwrap_err(), Error::Incomplete);
    assert_eq!(decoder.buffered_len(), block.len() - 1);
    decoder.feed(&block[block.len() - 1..]).unwrap();
    let (headers, consumed) = decoder.finish().unwrap();
    assert_eq!(consumed, block.len());
    assert_eq!(headers.len(), 2);
}

#[test]
fn fuzz_like_random_inputs_do_not_panic() {
    let mut state = 0x1234_5678_9abc_def0u64;
    for _ in 0..3000 {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        let len = (state as usize) % 96;
        let mut input = Vec::with_capacity(len);
        for _ in 0..len {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            input.push((state & 0xff) as u8);
        }
        let mut decoder = Decoder::new(4096);
        let _ = decoder.decode(&input);
        let _ = huffman::decode(&input);
        let _ = decode_string(&input, 1024);
    }
}

#[test]
fn fuzz_like_roundtrip() {
    let mut state = 0x0bad_cafe_dead_beefu64;
    let mut next = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        state
    };
    for iteration in 0..1000 {
        let count = (next() as usize % 8) + 1;
        let mut list = Vec::with_capacity(count);
        for _ in 0..count {
            let name_len = next() as usize % 8;
            let value_len = next() as usize % 16;
            let name: Vec<u8> = (0..name_len).map(|_| (next() & 0xff) as u8).collect();
            let value: Vec<u8> = (0..value_len).map(|_| (next() & 0xff) as u8).collect();
            list.push(HeaderField::new(name, value));
        }
        let mut encoder = Encoder::new(4096);
        encoder.set_huffman(iteration % 2 == 0);
        let block = encoder.encode(&list).unwrap();
        let mut decoder = Decoder::new(4096);
        let (decoded, consumed) = decoder.decode(&block).unwrap();
        assert_eq!(consumed, block.len());
        assert_eq!(triplets(&decoded), triplets(&list));
    }
}
