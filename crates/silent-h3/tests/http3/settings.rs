use silent_h3::{
    Frame, FrameType, Http3Error, Settings, MAX_VARINT, SETTINGS_ENABLE_CONNECT_PROTOCOL,
    SETTINGS_H3_DATAGRAM, SETTINGS_MAX_FIELD_SECTION_SIZE, SETTINGS_QPACK_BLOCKED_STREAMS,
    SETTINGS_QPACK_MAX_TABLE_CAPACITY, SETTINGS_WT_ENABLED, SETTINGS_WT_INITIAL_MAX_DATA,
    SETTINGS_WT_INITIAL_MAX_STREAMS_BIDI, SETTINGS_WT_INITIAL_MAX_STREAMS_UNI,
};

use crate::common::frame_bytes;

#[test]
fn settings_roundtrip_and_accessors() {
    let mut settings = Settings::new();
    settings.set_qpack_max_table_capacity(4096).unwrap();
    settings.set_max_field_section_size(65536).unwrap();
    settings.set_qpack_blocked_streams(16).unwrap();
    settings.set_enable_connect_protocol(true).unwrap();
    settings.set_h3_datagram(true).unwrap();
    settings.set_wt_enabled(true).unwrap();
    settings.set_wt_initial_max_data(1_000_000).unwrap();
    settings.set_wt_initial_max_streams_bidi(16).unwrap();
    settings.set_wt_initial_max_streams_uni(8).unwrap();
    settings.insert(0x99, 0x1234).unwrap();

    let mut payload = Vec::new();
    settings.encode(&mut payload).unwrap();
    let decoded = Settings::decode(&payload).unwrap();
    assert_eq!(decoded, settings);
    assert_eq!(decoded.qpack_max_table_capacity(), Some(4096));
    assert_eq!(decoded.max_field_section_size(), Some(65536));
    assert_eq!(decoded.qpack_blocked_streams(), Some(16));
    assert_eq!(decoded.enable_connect_protocol(), Some(true));
    assert_eq!(decoded.h3_datagram(), Some(true));
    assert_eq!(decoded.wt_enabled(), Some(true));
    assert_eq!(decoded.wt_initial_max_data(), Some(1_000_000));
    assert_eq!(decoded.wt_initial_max_streams_bidi(), Some(16));
    assert_eq!(decoded.wt_initial_max_streams_uni(), Some(8));
    assert_eq!(decoded.get(0x99), Some(0x1234));
    assert_eq!(decoded.get(SETTINGS_ENABLE_CONNECT_PROTOCOL), Some(1));

    let frame = settings.frame().unwrap();
    assert_eq!(frame.frame_type, FrameType::Settings);
    let mut encoded = Vec::new();
    frame.encode(&mut encoded).unwrap();
    assert_eq!(encoded, frame_bytes(&frame));
}

#[test]
fn settings_duplicates_and_reserved_ids() {
    let mut settings = Settings::new();
    settings.set_h3_datagram(true).unwrap();
    assert_eq!(
        settings.set_h3_datagram(false),
        Err(Http3Error::DuplicateSetting(SETTINGS_H3_DATAGRAM))
    );
    assert_eq!(
        settings.insert(0x02, 0),
        Err(Http3Error::ReservedSettingId(0x02))
    );
    assert_eq!(
        Settings::decode(&[0x08, 0x02]),
        Err(Http3Error::InvalidSettingValue {
            id: SETTINGS_ENABLE_CONNECT_PROTOCOL,
            value: 2
        })
    );
    assert_eq!(
        Settings::decode(&[0x08, 0x01, 0x08, 0x01]),
        Err(Http3Error::DuplicateSetting(
            SETTINGS_ENABLE_CONNECT_PROTOCOL
        ))
    );
    assert_eq!(
        Settings::decode(&[0x02, 0x00]),
        Err(Http3Error::ReservedSettingId(0x02))
    );
}

#[test]
fn settings_incomplete_payload_and_unknown_ids() {
    assert_eq!(
        Settings::decode(&[0x08]),
        Err(Http3Error::InvalidFramePayload {
            frame_type: FrameType::Settings.code()
        })
    );
    let mut settings = Settings::new();
    settings.insert(0x1234, 0x5678).unwrap();
    let mut payload = Vec::new();
    settings.encode(&mut payload).unwrap();
    assert_eq!(
        Settings::decode(&payload).unwrap().get(0x1234),
        Some(0x5678)
    );
}

#[test]
fn settings_all_known_constants_are_recorded() {
    let mut settings = Settings::new();
    settings
        .insert(SETTINGS_QPACK_MAX_TABLE_CAPACITY, 1024)
        .unwrap();
    settings
        .insert(SETTINGS_MAX_FIELD_SECTION_SIZE, 2048)
        .unwrap();
    settings.insert(SETTINGS_QPACK_BLOCKED_STREAMS, 4).unwrap();
    settings
        .insert(SETTINGS_ENABLE_CONNECT_PROTOCOL, 0)
        .unwrap();
    settings.insert(SETTINGS_H3_DATAGRAM, 0).unwrap();
    settings.insert(SETTINGS_WT_ENABLED, 1).unwrap();
    assert_eq!(settings.entries().len(), 6);
}

#[test]
fn settings_frame_has_no_payload_when_empty() {
    let frame = Settings::new().frame().unwrap();
    assert_eq!(frame, Frame::new(FrameType::Settings, Vec::new()));
}

#[test]
fn webtransport_flow_control_settings_constants_and_zero() {
    assert_eq!(SETTINGS_WT_INITIAL_MAX_DATA, 0x2b61);
    assert_eq!(SETTINGS_WT_INITIAL_MAX_STREAMS_UNI, 0x2b64);
    assert_eq!(SETTINGS_WT_INITIAL_MAX_STREAMS_BIDI, 0x2b65);

    let mut settings = Settings::new();
    settings.set_wt_initial_max_data(0).unwrap();
    settings.set_wt_initial_max_streams_bidi(0).unwrap();
    settings.set_wt_initial_max_streams_uni(0).unwrap();
    assert_eq!(settings.wt_initial_max_data(), Some(0));
    assert_eq!(settings.wt_initial_max_streams_bidi(), Some(0));
    assert_eq!(settings.wt_initial_max_streams_uni(), Some(0));

    let mut payload = Vec::new();
    settings.encode(&mut payload).unwrap();
    let decoded = Settings::decode(&payload).unwrap();
    assert_eq!(decoded.wt_initial_max_data(), Some(0));
    assert_eq!(decoded.wt_initial_max_streams_bidi(), Some(0));
    assert_eq!(decoded.wt_initial_max_streams_uni(), Some(0));

    assert_eq!(
        settings.set_wt_initial_max_data(1),
        Err(Http3Error::DuplicateSetting(SETTINGS_WT_INITIAL_MAX_DATA))
    );
    assert_eq!(
        settings.set_wt_initial_max_streams_bidi(1),
        Err(Http3Error::DuplicateSetting(
            SETTINGS_WT_INITIAL_MAX_STREAMS_BIDI
        ))
    );
    assert_eq!(
        settings.set_wt_initial_max_streams_uni(1),
        Err(Http3Error::DuplicateSetting(
            SETTINGS_WT_INITIAL_MAX_STREAMS_UNI
        ))
    );
}

#[test]
fn webtransport_flow_control_settings_max_varint() {
    let mut settings = Settings::new();
    settings.set_wt_initial_max_data(MAX_VARINT).unwrap();
    settings
        .set_wt_initial_max_streams_bidi(MAX_VARINT)
        .unwrap();
    settings.set_wt_initial_max_streams_uni(MAX_VARINT).unwrap();
    let mut payload = Vec::new();
    settings.encode(&mut payload).unwrap();
    let decoded = Settings::decode(&payload).unwrap();
    assert_eq!(decoded.wt_initial_max_data(), Some(MAX_VARINT));
    assert_eq!(decoded.wt_initial_max_streams_bidi(), Some(MAX_VARINT));
    assert_eq!(decoded.wt_initial_max_streams_uni(), Some(MAX_VARINT));

    let mut too_large = Settings::new();
    assert_eq!(
        too_large.set_wt_initial_max_data(MAX_VARINT + 1),
        Err(Http3Error::InvalidSettingValue {
            id: SETTINGS_WT_INITIAL_MAX_DATA,
            value: MAX_VARINT + 1
        })
    );
    assert_eq!(
        too_large.set_wt_initial_max_streams_bidi(MAX_VARINT + 1),
        Err(Http3Error::InvalidSettingValue {
            id: SETTINGS_WT_INITIAL_MAX_STREAMS_BIDI,
            value: MAX_VARINT + 1
        })
    );
    assert_eq!(
        too_large.set_wt_initial_max_streams_uni(u64::MAX),
        Err(Http3Error::InvalidSettingValue {
            id: SETTINGS_WT_INITIAL_MAX_STREAMS_UNI,
            value: u64::MAX
        })
    );
}
