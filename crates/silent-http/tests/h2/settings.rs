use bytes::Bytes;
use silent_http::h2::{
    setting_id, Event, H2Error, Setting, Settings, DEFAULT_HEADER_TABLE_SIZE,
    DEFAULT_INITIAL_WINDOW_SIZE, DEFAULT_MAX_FRAME_SIZE,
};

use crate::common::start_pair;

#[test]
fn setting_validation_covers_known_identifiers() {
    assert!(Setting::new(setting_id::ENABLE_PUSH, 0).validate().is_ok());
    assert!(Setting::new(setting_id::ENABLE_PUSH, 1).validate().is_ok());
    assert!(Setting::new(setting_id::ENABLE_PUSH, 2).validate().is_err());
    assert!(Setting::new(setting_id::INITIAL_WINDOW_SIZE, 0x7fff_ffff)
        .validate()
        .is_ok());
    assert!(Setting::new(setting_id::INITIAL_WINDOW_SIZE, 0x8000_0000)
        .validate()
        .is_err());
    assert!(Setting::new(setting_id::MAX_FRAME_SIZE, 16_383)
        .validate()
        .is_err());
    assert!(Setting::new(setting_id::MAX_FRAME_SIZE, 16_384)
        .validate()
        .is_ok());
    assert!(Setting::new(setting_id::MAX_FRAME_SIZE, 16_777_215)
        .validate()
        .is_ok());
    assert!(Setting::new(setting_id::MAX_FRAME_SIZE, 16_777_216)
        .validate()
        .is_err());
    assert!(Setting::new(0x99, u32::MAX).validate().is_ok());
}

#[test]
fn settings_store_unknown_values_and_last_value_wins() {
    let mut settings = Settings::new();
    settings.set(Setting::new(0x99, 1)).expect("unknown");
    settings.set(Setting::new(0x99, 2)).expect("unknown update");
    assert_eq!(settings.len(), 1);
    assert_eq!(settings.get(0x99), Some(2));
    assert_eq!(settings.header_table_size(), DEFAULT_HEADER_TABLE_SIZE);
    assert_eq!(settings.initial_window_size(), DEFAULT_INITIAL_WINDOW_SIZE);
    assert_eq!(settings.max_frame_size(), DEFAULT_MAX_FRAME_SIZE);
    assert_eq!(settings.enable_push(), None);
    assert_eq!(settings.max_concurrent_streams(), None);
    assert_eq!(settings.max_header_list_size(), None);

    settings
        .set(Setting::new(setting_id::ENABLE_PUSH, 1))
        .expect("push");
    assert_eq!(settings.enable_push(), Some(true));
    assert!(settings
        .set(Setting::new(setting_id::ENABLE_PUSH, 2))
        .is_err());

    let entries = vec![
        Setting::new(setting_id::HEADER_TABLE_SIZE, 1024),
        Setting::new(setting_id::HEADER_TABLE_SIZE, 2048),
    ];
    let settings = Settings::from_entries(entries).expect("entries");
    assert_eq!(settings.header_table_size(), 2048);
}

#[test]
fn peer_settings_are_applied_to_new_streams() {
    let (mut client, mut server) = start_pair();
    server
        .send_settings(&[
            Setting::new(setting_id::INITIAL_WINDOW_SIZE, 1024),
            Setting::new(setting_id::MAX_FRAME_SIZE, 32_768),
            Setting::new(0x77, 5),
        ])
        .expect("send settings");
    let events = client.feed(&server.take_output()).expect("apply settings");
    assert!(matches!(events[0], Event::Settings { .. }));

    assert_eq!(client.peer_settings().initial_window_size(), 1024);
    assert_eq!(client.peer_settings().max_frame_size(), 32_768);
    assert_eq!(client.peer_settings().get(0x77), Some(5));
    assert_eq!(client.peer_max_frame_size(), 32_768);

    client
        .send_headers(1, Bytes::from_static(b"block"), false)
        .expect("headers");
    assert_eq!(client.stream(1).expect("stream").send_window(), 1024);
}

#[test]
fn initial_window_change_adjusts_existing_streams() {
    let (mut client, mut server) = start_pair();
    client
        .send_headers(1, Bytes::from_static(b"block"), false)
        .expect("headers");
    server.feed(&client.take_output()).expect("headers");
    assert_eq!(client.stream(1).expect("stream").send_window(), 65_535);

    server
        .send_settings(&[Setting::new(setting_id::INITIAL_WINDOW_SIZE, 100)])
        .expect("settings");
    client.feed(&server.take_output()).expect("apply");
    assert_eq!(client.stream(1).expect("stream").send_window(), 100);
}

#[test]
fn enable_push_from_server_is_rejected_by_client() {
    let (mut client, mut server) = start_pair();
    server
        .send_settings(&[Setting::new(setting_id::ENABLE_PUSH, 1)])
        .expect("settings");
    let error = client
        .feed(&server.take_output())
        .expect_err("push must be rejected");
    assert_eq!(
        error,
        H2Error::InvalidSetting {
            id: setting_id::ENABLE_PUSH,
            value: 1
        }
    );
    assert!(client.is_failed());
}

#[test]
fn settings_ack_is_delivered_and_has_no_payload() {
    let (mut client, mut server) = start_pair();
    server.send_settings_ack().expect("ack");
    let events = client.feed(&server.take_output()).expect("ack event");
    assert_eq!(events, vec![Event::SettingsAck]);
}

#[test]
fn invalid_settings_are_rejected_before_encoding() {
    let (mut client, _server) = start_pair();
    assert!(client
        .send_settings(&[Setting::new(setting_id::MAX_FRAME_SIZE, 1000)])
        .is_err());
    assert!(client
        .send_settings(&[Setting::new(setting_id::ENABLE_PUSH, 9)])
        .is_err());
}
