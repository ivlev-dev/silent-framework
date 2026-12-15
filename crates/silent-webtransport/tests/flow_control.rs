use silent_h3::Settings;
use silent_webtransport::{
    Capsule, CapsuleOutcome, ControlCapsule, DataSendOutcome, FlowControl, FlowControlConfig,
    FlowControlError, FlowControlSettings, StreamKind, StreamOpenOutcome, MAX_DATA_VALUE,
    MAX_STREAMS_VALUE, SETTINGS_WT_INITIAL_MAX_DATA, SETTINGS_WT_INITIAL_MAX_STREAMS_BIDI,
    SETTINGS_WT_INITIAL_MAX_STREAMS_UNI, WT_FLOW_CONTROL_ERROR, WT_MAX_DATA, WT_MAX_STREAM_DATA,
    WT_SESSION_GONE, WT_STREAM_DATA_BLOCKED,
};

fn enabled_flow(local_data: u64, local_bidi: u64, local_uni: u64) -> FlowControl {
    FlowControl::new(
        FlowControlSettings::new(local_data, local_bidi, local_uni),
        FlowControlSettings::new(local_data, local_bidi, local_uni),
    )
    .expect("flow control")
}

#[test]
fn constants_match_draft() {
    assert_eq!(SETTINGS_WT_INITIAL_MAX_DATA, 0x2b61);
    assert_eq!(SETTINGS_WT_INITIAL_MAX_STREAMS_UNI, 0x2b64);
    assert_eq!(SETTINGS_WT_INITIAL_MAX_STREAMS_BIDI, 0x2b65);
    assert_eq!(WT_SESSION_GONE, 0x170d7b68);
    assert_eq!(WT_FLOW_CONTROL_ERROR, 0x045d4487);
    assert_eq!(WT_MAX_STREAM_DATA, 0x190b4d3e);
    assert_eq!(WT_STREAM_DATA_BLOCKED, 0x190b4d42);
    assert_eq!(
        silent_h3::SETTINGS_WT_INITIAL_MAX_DATA,
        SETTINGS_WT_INITIAL_MAX_DATA
    );
    assert_eq!(
        silent_h3::SETTINGS_WT_INITIAL_MAX_STREAMS_BIDI,
        SETTINGS_WT_INITIAL_MAX_STREAMS_BIDI
    );
    assert_eq!(
        silent_h3::SETTINGS_WT_INITIAL_MAX_STREAMS_UNI,
        SETTINGS_WT_INITIAL_MAX_STREAMS_UNI
    );
}

#[test]
fn initial_limits_from_settings_and_h3_settings() {
    let mut settings = Settings::new();
    settings.set_wt_initial_max_data(4096).unwrap();
    settings.set_wt_initial_max_streams_bidi(4).unwrap();
    settings.set_wt_initial_max_streams_uni(7).unwrap();
    let local = FlowControlSettings::from_h3_settings(&settings);
    assert_eq!(local, FlowControlSettings::new(4096, 4, 7));
    assert!(local.declares_flow_control());

    let remote = FlowControlSettings::new(8192, 2, 3);
    let flow = FlowControl::new(local, remote).unwrap();
    assert!(flow.is_enabled());
    assert_eq!(flow.recv_max_data(), 4096);
    assert_eq!(flow.recv_max_streams(StreamKind::Bidirectional), 4);
    assert_eq!(flow.recv_max_streams(StreamKind::Unidirectional), 7);
    assert_eq!(flow.send_max_data(), 8192);
    assert_eq!(flow.send_max_streams(StreamKind::Bidirectional), 2);
    assert_eq!(flow.send_max_streams(StreamKind::Unidirectional), 3);
    assert_eq!(flow.send_consumed_data(), 0);
    assert_eq!(flow.send_available_data(), 8192);
}

#[test]
fn zero_or_missing_settings_disable_flow_control() {
    let empty = Settings::new();
    let from_empty = FlowControlSettings::from_h3_settings(&empty);
    assert_eq!(from_empty, FlowControlSettings::default());
    assert!(!from_empty.declares_flow_control());

    let local_zero = FlowControlSettings::new(0, 0, 0);
    let remote_nonzero = FlowControlSettings::new(100, 1, 1);
    let flow = FlowControl::new(local_zero, remote_nonzero).unwrap();
    assert!(!flow.is_enabled());

    let local_nonzero = FlowControlSettings::new(100, 1, 1);
    let remote_zero = FlowControlSettings::new(0, 0, 0);
    let flow = FlowControl::new(local_nonzero, remote_zero).unwrap();
    assert!(!flow.is_enabled());

    let zero_valued = FlowControlSettings::new(0, 0, 0);
    let mut flow = FlowControl::new(zero_valued, zero_valued).unwrap();
    assert!(!flow.is_enabled());
    assert_eq!(
        flow.on_capsule(&ControlCapsule::MaxData(10)),
        CapsuleOutcome::Ignored
    );
    assert_eq!(
        flow.on_capsule(&ControlCapsule::MaxStreams {
            bidirectional: true,
            maximum: 5
        }),
        CapsuleOutcome::Ignored
    );
}

#[test]
fn disabled_flow_control_ignores_capsules_and_limits() {
    let local = FlowControlSettings::default();
    let remote = FlowControlSettings::new(10, 1, 1);
    let mut flow = FlowControl::new(local, remote).unwrap();
    assert!(!flow.is_enabled());
    assert_eq!(
        flow.on_capsule(&ControlCapsule::MaxData(100)),
        CapsuleOutcome::Ignored
    );
    assert_eq!(
        flow.on_capsule(&ControlCapsule::MaxData(5)),
        CapsuleOutcome::Ignored
    );
    assert_eq!(
        flow.on_capsule(&ControlCapsule::MaxStreams {
            bidirectional: false,
            maximum: 2
        }),
        CapsuleOutcome::Ignored
    );
    assert_eq!(
        flow.on_capsule(&ControlCapsule::DataBlocked(10)),
        CapsuleOutcome::Ignored
    );
    assert_eq!(
        flow.on_capsule(&ControlCapsule::StreamsBlocked {
            bidirectional: true,
            maximum: 1
        }),
        CapsuleOutcome::Ignored
    );
    assert_eq!(
        flow.send_data(u64::MAX).unwrap(),
        DataSendOutcome::Granted(u64::MAX)
    );
    assert_eq!(
        flow.open_stream(StreamKind::Bidirectional, 0).unwrap(),
        StreamOpenOutcome::Opened
    );
    assert_eq!(flow.close_stream(StreamKind::Bidirectional, 0), Ok(()));
    assert_eq!(
        flow.stream_opened_by_peer(StreamKind::Unidirectional, 3),
        Ok(())
    );
    assert_eq!(
        flow.stream_closed(StreamKind::Unidirectional, 3).unwrap(),
        None
    );
    assert_eq!(flow.consume_data(u64::MAX).unwrap(), None);
}

#[test]
fn send_data_respects_credit_and_resumes_after_max_data() {
    let local = FlowControlSettings::new(1000, 0, 0);
    let remote = FlowControlSettings::new(500, 0, 0);
    let mut flow = FlowControl::new(local, remote).unwrap();

    assert_eq!(flow.send_data(300).unwrap(), DataSendOutcome::Granted(300));
    assert_eq!(flow.send_consumed_data(), 300);
    assert_eq!(flow.send_available_data(), 200);

    assert_eq!(
        flow.send_data(250).unwrap(),
        DataSendOutcome::Blocked {
            available: 200,
            capsule: ControlCapsule::DataBlocked(500),
        }
    );
    assert_eq!(flow.send_consumed_data(), 300);

    assert_eq!(flow.send_data(200).unwrap(), DataSendOutcome::Granted(200));
    assert_eq!(
        flow.send_data(1).unwrap(),
        DataSendOutcome::Blocked {
            available: 0,
            capsule: ControlCapsule::DataBlocked(500),
        }
    );

    assert_eq!(
        flow.on_capsule(&ControlCapsule::MaxData(900)),
        CapsuleOutcome::Applied
    );
    assert_eq!(flow.send_max_data(), 900);
    assert_eq!(flow.send_data(400).unwrap(), DataSendOutcome::Granted(400));
    assert_eq!(flow.send_available_data(), 0);
}

#[test]
fn send_data_blocked_capsule_encodes_on_wire() {
    let mut flow = enabled_flow(100, 0, 0);
    let DataSendOutcome::Blocked { capsule, .. } = flow.send_data(101).unwrap() else {
        panic!("ожидалась блокировка");
    };
    let mut wire = Vec::new();
    capsule.encode(&mut wire).unwrap();
    let mut decoder = silent_webtransport::CapsuleDecoder::new(64);
    let capsules = decoder.feed(&wire).unwrap();
    assert_eq!(capsules.len(), 1);
    assert_eq!(
        ControlCapsule::parse(&capsules[0]).unwrap(),
        Some(ControlCapsule::DataBlocked(100))
    );
}

#[test]
fn open_stream_limits_and_max_streams_capsule() {
    let local = FlowControlSettings::new(0, 10, 10);
    let remote = FlowControlSettings::new(0, 2, 1);
    let mut flow = FlowControl::new(local, remote).unwrap();

    assert_eq!(
        flow.open_stream(StreamKind::Bidirectional, 0).unwrap(),
        StreamOpenOutcome::Opened
    );
    assert_eq!(
        flow.open_stream(StreamKind::Bidirectional, 4).unwrap(),
        StreamOpenOutcome::Opened
    );
    assert_eq!(
        flow.open_stream(StreamKind::Bidirectional, 8).unwrap(),
        StreamOpenOutcome::Blocked {
            capsule: ControlCapsule::StreamsBlocked {
                bidirectional: true,
                maximum: 2,
            },
        }
    );

    assert_eq!(
        flow.open_stream(StreamKind::Unidirectional, 2).unwrap(),
        StreamOpenOutcome::Opened
    );
    assert_eq!(
        flow.open_stream(StreamKind::Unidirectional, 6).unwrap(),
        StreamOpenOutcome::Blocked {
            capsule: ControlCapsule::StreamsBlocked {
                bidirectional: false,
                maximum: 1,
            },
        }
    );

    assert_eq!(
        flow.on_capsule(&ControlCapsule::MaxStreams {
            bidirectional: true,
            maximum: 4,
        }),
        CapsuleOutcome::Applied
    );
    assert_eq!(flow.send_max_streams(StreamKind::Bidirectional), 4);
    assert_eq!(
        flow.open_stream(StreamKind::Bidirectional, 8).unwrap(),
        StreamOpenOutcome::Opened
    );
    assert_eq!(
        flow.open_stream(StreamKind::Bidirectional, 12).unwrap(),
        StreamOpenOutcome::Opened
    );
    assert_eq!(
        flow.open_stream(StreamKind::Bidirectional, 16).unwrap(),
        StreamOpenOutcome::Blocked {
            capsule: ControlCapsule::StreamsBlocked {
                bidirectional: true,
                maximum: 4,
            },
        }
    );
    assert_eq!(
        flow.on_capsule(&ControlCapsule::MaxStreams {
            bidirectional: false,
            maximum: 3,
        }),
        CapsuleOutcome::Applied
    );
    assert_eq!(
        flow.open_stream(StreamKind::Unidirectional, 6).unwrap(),
        StreamOpenOutcome::Opened
    );
}

#[test]
fn closing_our_stream_does_not_restore_stream_credit() {
    let mut flow = FlowControl::new(
        FlowControlSettings::new(0, 1, 0),
        FlowControlSettings::new(0, 1, 0),
    )
    .unwrap();
    assert_eq!(
        flow.open_stream(StreamKind::Bidirectional, 0).unwrap(),
        StreamOpenOutcome::Opened
    );
    assert_eq!(flow.close_stream(StreamKind::Bidirectional, 0), Ok(()));
    assert_eq!(flow.send_opened_streams(StreamKind::Bidirectional), 1);
    assert_eq!(flow.send_active_streams(StreamKind::Bidirectional), 0);
    assert_eq!(
        flow.open_stream(StreamKind::Bidirectional, 4).unwrap(),
        StreamOpenOutcome::Blocked {
            capsule: ControlCapsule::StreamsBlocked {
                bidirectional: true,
                maximum: 1,
            },
        }
    );
    assert_eq!(
        flow.on_capsule(&ControlCapsule::MaxStreams {
            bidirectional: true,
            maximum: 2,
        }),
        CapsuleOutcome::Applied
    );
    assert_eq!(
        flow.open_stream(StreamKind::Bidirectional, 4).unwrap(),
        StreamOpenOutcome::Opened
    );
    assert_eq!(
        flow.close_stream(StreamKind::Bidirectional, 0),
        Err(FlowControlError::InvalidStream(
            "неизвестный открытый поток"
        ))
    );
}

#[test]
fn consume_data_issues_max_data_at_watermark() {
    let local = FlowControlSettings::new(1000, 0, 0);
    let remote = FlowControlSettings::new(1000, 0, 0);
    let config = FlowControlConfig::new(1000, 500, 1);
    let mut flow = FlowControl::with_config(local, remote, config).unwrap();

    assert_eq!(flow.consume_data(499).unwrap(), None);
    assert_eq!(flow.recv_consumed_data(), 499);
    assert_eq!(flow.recv_available_data(), 501);
    assert_eq!(
        flow.consume_data(1).unwrap(),
        Some(ControlCapsule::MaxData(1500))
    );
    assert_eq!(flow.recv_max_data(), 1500);
    assert_eq!(flow.recv_consumed_data(), 500);
    assert_eq!(flow.consume_data(100).unwrap(), None);
    assert_eq!(
        flow.consume_data(400).unwrap(),
        Some(ControlCapsule::MaxData(2000))
    );
    assert_eq!(flow.recv_max_data(), 2000);
}

#[test]
fn consume_data_default_config_uses_half_window() {
    let local = FlowControlSettings::new(100, 0, 0);
    let remote = FlowControlSettings::new(100, 0, 0);
    let mut flow = FlowControl::new(local, remote).unwrap();
    assert_eq!(flow.consume_data(49).unwrap(), None);
    assert_eq!(
        flow.consume_data(1).unwrap(),
        Some(ControlCapsule::MaxData(150))
    );
}

#[test]
fn consume_data_exceeding_receive_limit_is_session_error() {
    let mut flow = FlowControl::with_config(
        FlowControlSettings::new(100, 0, 0),
        FlowControlSettings::new(100, 0, 0),
        FlowControlConfig::new(0, 0, 0),
    )
    .unwrap();
    assert_eq!(flow.consume_data(60).unwrap(), None);
    let error = flow.consume_data(41).unwrap_err();
    assert_eq!(error.error_code(), WT_FLOW_CONTROL_ERROR);
    assert_eq!(flow.recv_consumed_data(), 60);
}

#[test]
fn manual_grant_increases_receive_limits() {
    let mut flow = FlowControl::new(
        FlowControlSettings::new(0, 1, 0),
        FlowControlSettings::new(1, 0, 0),
    )
    .unwrap();
    assert!(flow.is_enabled());
    assert_eq!(
        flow.grant_max_data(256).unwrap(),
        ControlCapsule::MaxData(256)
    );
    assert_eq!(
        flow.grant_max_streams(StreamKind::Unidirectional, 5)
            .unwrap(),
        ControlCapsule::MaxStreams {
            bidirectional: false,
            maximum: 5,
        }
    );
    assert_eq!(flow.recv_max_data(), 256);
    assert_eq!(flow.recv_max_streams(StreamKind::Unidirectional), 5);
    assert_eq!(
        flow.grant_max_data(256),
        Err(FlowControlError::InvalidLimit(
            "WT_MAX_DATA должен увеличивать лимит"
        ))
    );
    assert_eq!(
        flow.grant_max_streams(StreamKind::Unidirectional, 4),
        Err(FlowControlError::InvalidLimit(
            "WT_MAX_STREAMS должен увеличивать лимит"
        ))
    );
    assert_eq!(
        flow.grant_max_data(MAX_DATA_VALUE + 1),
        Err(FlowControlError::InvalidLimit(
            "WT_MAX_DATA превышает varint"
        ))
    );
    assert_eq!(
        flow.grant_max_streams(StreamKind::Bidirectional, MAX_STREAMS_VALUE + 1),
        Err(FlowControlError::InvalidLimit(
            "WT_MAX_STREAMS превышает 2^60"
        ))
    );
}

#[test]
fn peer_streams_and_max_streams_watermark() {
    let local = FlowControlSettings::new(0, 2, 0);
    let remote = FlowControlSettings::new(0, 2, 0);
    let config = FlowControlConfig::new(0, 0, 2);
    let mut flow = FlowControl::with_config(local, remote, config).unwrap();

    assert_eq!(
        flow.stream_opened_by_peer(StreamKind::Bidirectional, 0),
        Ok(())
    );
    assert_eq!(
        flow.stream_opened_by_peer(StreamKind::Bidirectional, 4),
        Ok(())
    );
    let error = flow
        .stream_opened_by_peer(StreamKind::Bidirectional, 8)
        .unwrap_err();
    assert_eq!(error.error_code(), WT_FLOW_CONTROL_ERROR);

    assert_eq!(
        flow.stream_closed(StreamKind::Bidirectional, 0).unwrap(),
        None
    );
    assert_eq!(flow.recv_active_streams(StreamKind::Bidirectional), 1);
    assert_eq!(
        flow.stream_closed(StreamKind::Bidirectional, 4).unwrap(),
        Some(ControlCapsule::MaxStreams {
            bidirectional: true,
            maximum: 4,
        })
    );
    assert_eq!(flow.recv_max_streams(StreamKind::Bidirectional), 4);
    assert_eq!(flow.recv_opened_streams(StreamKind::Bidirectional), 2);
    assert_eq!(
        flow.stream_opened_by_peer(StreamKind::Bidirectional, 8),
        Ok(())
    );
    assert_eq!(
        flow.stream_closed(StreamKind::Bidirectional, 12)
            .unwrap_err(),
        FlowControlError::InvalidStream("неизвестный входящий поток")
    );
}

#[test]
fn default_stream_watermark_replenishes_on_close() {
    let local = FlowControlSettings::new(0, 1, 0);
    let remote = FlowControlSettings::new(0, 1, 0);
    let mut flow = FlowControl::new(local, remote).unwrap();
    flow.stream_opened_by_peer(StreamKind::Bidirectional, 0)
        .unwrap();
    assert_eq!(
        flow.stream_closed(StreamKind::Bidirectional, 0).unwrap(),
        Some(ControlCapsule::MaxStreams {
            bidirectional: true,
            maximum: 2,
        })
    );
}

#[test]
fn max_data_must_increase() {
    let mut flow = enabled_flow(100, 0, 0);
    assert_eq!(
        flow.on_capsule(&ControlCapsule::MaxData(100)),
        CapsuleOutcome::Error(FlowControlError::Session(
            "WT_MAX_DATA не увеличивает лимит"
        ))
    );
    assert_eq!(
        flow.on_capsule(&ControlCapsule::MaxData(50)),
        CapsuleOutcome::Error(FlowControlError::Session(
            "WT_MAX_DATA не увеличивает лимит"
        ))
    );
    assert_eq!(flow.send_max_data(), 100);
    assert_eq!(
        flow.on_capsule(&ControlCapsule::MaxData(101)),
        CapsuleOutcome::Applied
    );
    assert_eq!(flow.send_max_data(), 101);
}

#[test]
fn max_streams_must_increase_and_respect_cap() {
    let mut flow = enabled_flow(0, 5, 5);
    assert_eq!(
        flow.on_capsule(&ControlCapsule::MaxStreams {
            bidirectional: true,
            maximum: 5,
        }),
        CapsuleOutcome::Error(FlowControlError::Session(
            "WT_MAX_STREAMS не увеличивает лимит"
        ))
    );
    assert_eq!(
        flow.on_capsule(&ControlCapsule::MaxStreams {
            bidirectional: false,
            maximum: 4,
        }),
        CapsuleOutcome::Error(FlowControlError::Session(
            "WT_MAX_STREAMS не увеличивает лимит"
        ))
    );
    assert_eq!(
        flow.on_capsule(&ControlCapsule::MaxStreams {
            bidirectional: true,
            maximum: MAX_STREAMS_VALUE + 1,
        }),
        CapsuleOutcome::Error(FlowControlError::Session("WT_MAX_STREAMS превышает 2^60"))
    );
    assert_eq!(
        flow.on_capsule(&ControlCapsule::MaxStreams {
            bidirectional: true,
            maximum: 6,
        }),
        CapsuleOutcome::Applied
    );
    assert_eq!(
        flow.on_capsule(&ControlCapsule::MaxStreams {
            bidirectional: true,
            maximum: MAX_STREAMS_VALUE,
        }),
        CapsuleOutcome::Applied
    );
}

#[test]
fn blocked_capsules_are_validated() {
    let mut flow = enabled_flow(100, 5, 5);
    assert_eq!(
        flow.on_capsule(&ControlCapsule::DataBlocked(100)),
        CapsuleOutcome::Applied
    );
    assert_eq!(
        flow.on_capsule(&ControlCapsule::DataBlocked(MAX_DATA_VALUE + 1)),
        CapsuleOutcome::Error(FlowControlError::Session(
            "WT_DATA_BLOCKED превышает varint"
        ))
    );
    assert_eq!(
        flow.on_capsule(&ControlCapsule::StreamsBlocked {
            bidirectional: true,
            maximum: 3,
        }),
        CapsuleOutcome::Applied
    );
    assert_eq!(
        flow.on_capsule(&ControlCapsule::StreamsBlocked {
            bidirectional: false,
            maximum: MAX_STREAMS_VALUE + 1,
        }),
        CapsuleOutcome::Error(FlowControlError::Session(
            "WT_STREAMS_BLOCKED превышает 2^60"
        ))
    );
}

#[test]
fn prohibited_stream_data_capsules_are_session_errors() {
    let mut flow = enabled_flow(100, 1, 1);
    let outcomes = [
        flow.on_capsule(&ControlCapsule::MaxStreamData(10)),
        flow.on_capsule(&ControlCapsule::StreamDataBlocked(10)),
    ];
    for outcome in outcomes {
        let CapsuleOutcome::Error(error) = outcome else {
            panic!("ожидалась ошибка сессии");
        };
        assert_eq!(error.error_code(), WT_FLOW_CONTROL_ERROR);
    }

    let mut disabled = FlowControl::new(
        FlowControlSettings::default(),
        FlowControlSettings::new(100, 1, 1),
    )
    .unwrap();
    for capsule in [
        ControlCapsule::MaxStreamData(10),
        ControlCapsule::StreamDataBlocked(10),
    ] {
        let CapsuleOutcome::Error(error) = disabled.on_capsule(&capsule) else {
            panic!("запрещённая capsule должна быть ошибкой всегда");
        };
        assert_eq!(error.error_code(), WT_FLOW_CONTROL_ERROR);
    }
}

#[test]
fn prohibited_capsules_parse_and_encode() {
    for capsule in [
        ControlCapsule::MaxStreamData(64),
        ControlCapsule::StreamDataBlocked(128),
    ] {
        let wire_capsule = capsule.to_capsule();
        let parsed = ControlCapsule::parse(&wire_capsule)
            .unwrap()
            .expect("известная capsule");
        assert_eq!(parsed, capsule);
    }
    let raw = Capsule::new(WT_MAX_DATA, vec![1]);
    assert_eq!(
        ControlCapsule::parse(&raw).unwrap(),
        Some(ControlCapsule::MaxData(1))
    );
}

#[test]
fn session_capsules_are_ignored_by_flow_control() {
    let mut flow = enabled_flow(100, 1, 1);
    assert_eq!(
        flow.on_capsule(&ControlCapsule::DrainSession),
        CapsuleOutcome::Ignored
    );
    assert_eq!(
        flow.on_capsule(&ControlCapsule::CloseSession {
            error_code: 0,
            message: String::new(),
        }),
        CapsuleOutcome::Ignored
    );
}

#[test]
fn overflow_and_large_values_do_not_panic() {
    assert!(matches!(
        FlowControl::new(
            FlowControlSettings::new(MAX_DATA_VALUE + 1, 0, 0),
            FlowControlSettings::new(1, 1, 1),
        ),
        Err(FlowControlError::InvalidLimit(_))
    ));
    assert!(matches!(
        FlowControl::new(
            FlowControlSettings::new(0, MAX_STREAMS_VALUE + 1, 0),
            FlowControlSettings::new(1, 1, 1),
        ),
        Err(FlowControlError::InvalidLimit(_))
    ));
    assert!(matches!(
        FlowControl::new(
            FlowControlSettings::new(0, 0, u64::MAX),
            FlowControlSettings::new(1, 1, 1),
        ),
        Err(FlowControlError::InvalidLimit(_))
    ));

    let mut flow = enabled_flow(100, 1, 1);
    assert_eq!(
        flow.on_capsule(&ControlCapsule::MaxData(MAX_DATA_VALUE + 1)),
        CapsuleOutcome::Error(FlowControlError::Session("WT_MAX_DATA превышает varint"))
    );
    assert_eq!(
        flow.send_data(u64::MAX).unwrap(),
        DataSendOutcome::Blocked {
            available: 100,
            capsule: ControlCapsule::DataBlocked(100),
        }
    );
    assert!(matches!(
        flow.consume_data(u64::MAX),
        Err(FlowControlError::Session(_))
    ));
    assert_eq!(
        flow.consume_data(100).unwrap(),
        Some(ControlCapsule::MaxData(200))
    );
}

#[test]
fn automatic_limits_are_capped() {
    let local = FlowControlSettings::new(MAX_DATA_VALUE - 5, 0, 0);
    let remote = FlowControlSettings::new(MAX_DATA_VALUE, 0, 0);
    let config = FlowControlConfig::new(MAX_DATA_VALUE, 1, 1);
    let mut flow = FlowControl::with_config(local, remote, config).unwrap();
    assert_eq!(
        flow.consume_data(1).unwrap(),
        Some(ControlCapsule::MaxData(MAX_DATA_VALUE))
    );
    assert_eq!(flow.recv_max_data(), MAX_DATA_VALUE);
    assert_eq!(flow.consume_data(1).unwrap(), None);

    let local = FlowControlSettings::new(0, MAX_STREAMS_VALUE - 1, 0);
    let remote = FlowControlSettings::new(0, MAX_STREAMS_VALUE, 0);
    let config = FlowControlConfig::new(0, 0, 1);
    let mut flow = FlowControl::with_config(local, remote, config).unwrap();
    flow.stream_opened_by_peer(StreamKind::Bidirectional, 0)
        .unwrap();
    assert_eq!(
        flow.stream_closed(StreamKind::Bidirectional, 0).unwrap(),
        Some(ControlCapsule::MaxStreams {
            bidirectional: true,
            maximum: MAX_STREAMS_VALUE,
        })
    );
    flow.stream_opened_by_peer(StreamKind::Bidirectional, 4)
        .unwrap();
    assert_eq!(
        flow.stream_closed(StreamKind::Bidirectional, 4).unwrap(),
        None
    );
    assert_eq!(
        flow.recv_max_streams(StreamKind::Bidirectional),
        MAX_STREAMS_VALUE
    );
}

#[test]
fn zero_window_and_zero_watermark_can_be_disabled_per_feature() {
    let local = FlowControlSettings::new(100, 1, 0);
    let remote = FlowControlSettings::new(100, 1, 0);
    let config = FlowControlConfig::new(0, 0, 0);
    let mut flow = FlowControl::with_config(local, remote, config).unwrap();
    assert!(flow.is_enabled());
    assert_eq!(flow.consume_data(10).unwrap(), None);
    flow.stream_opened_by_peer(StreamKind::Bidirectional, 0)
        .unwrap();
    assert_eq!(
        flow.stream_closed(StreamKind::Bidirectional, 0).unwrap(),
        None
    );
}
