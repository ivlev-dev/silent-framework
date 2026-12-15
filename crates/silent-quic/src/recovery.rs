//! Восстановление потерь, RTT и PTO (RFC 9002 §5–6).

use crate::error::Result;
use crate::frame::{
    AckFrame, CryptoFrame, Direction, Frame, MaxStreamDataFrame, MaxStreamsFrame,
    NewConnectionIdFrame, ResetStreamAtFrame, ResetStreamFrame, StopSendingFrame,
    StreamDataBlockedFrame, StreamFrame, StreamsBlockedFrame,
};
use bytes::Bytes;
use std::collections::BTreeMap;
use std::time::{Duration, Instant};

pub const SPACES: usize = 3;
pub const INITIAL_RTT: Duration = Duration::from_millis(333);
pub const TIMER_GRANULARITY: Duration = Duration::from_millis(1);
pub const MAX_ACK_DELAY: Duration = Duration::from_millis(25);
pub const PACKET_THRESHOLD: u64 = 3;
pub const LOSS_TIME_THRESHOLD: u32 = 9;
pub const LOSS_TIME_DENOMINATOR: u32 = 8;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SentFrame {
    Crypto {
        offset: u64,
        data: Bytes,
    },
    Stream {
        stream_id: u64,
        offset: u64,
        data: Bytes,
        fin: bool,
    },
    MaxData(u64),
    MaxStreamData {
        stream_id: u64,
        maximum_data: u64,
    },
    MaxStreams {
        direction: Direction,
        maximum_streams: u64,
    },
    DataBlocked(u64),
    StreamDataBlocked {
        stream_id: u64,
        stream_data_limit: u64,
    },
    StreamsBlocked {
        direction: Direction,
        stream_limit: u64,
    },
    ResetStream {
        stream_id: u64,
        application_error_code: u64,
        final_size: u64,
    },
    ResetStreamAt {
        stream_id: u64,
        application_error_code: u64,
        final_size: u64,
        reliable_size: u64,
    },
    StopSending {
        stream_id: u64,
        application_error_code: u64,
    },
    HandshakeDone,
    Ping,
    NewConnectionId(NewConnectionIdFrame),
    RetireConnectionId(u64),
}

impl SentFrame {
    pub fn to_frame(&self) -> Frame {
        match self {
            Self::Crypto { offset, data } => Frame::Crypto(CryptoFrame {
                offset: *offset,
                data: data.clone(),
            }),
            Self::Stream {
                stream_id,
                offset,
                data,
                fin,
            } => Frame::Stream(StreamFrame {
                stream_id: *stream_id,
                offset: *offset,
                data: data.clone(),
                fin: *fin,
                has_length: true,
            }),
            Self::MaxData(value) => Frame::MaxData(*value),
            Self::MaxStreamData {
                stream_id,
                maximum_data,
            } => Frame::MaxStreamData(MaxStreamDataFrame {
                stream_id: *stream_id,
                maximum_data: *maximum_data,
            }),
            Self::MaxStreams {
                direction,
                maximum_streams,
            } => Frame::MaxStreams(MaxStreamsFrame {
                direction: *direction,
                maximum_streams: *maximum_streams,
            }),
            Self::DataBlocked(limit) => Frame::DataBlocked(*limit),
            Self::StreamDataBlocked {
                stream_id,
                stream_data_limit,
            } => Frame::StreamDataBlocked(StreamDataBlockedFrame {
                stream_id: *stream_id,
                stream_data_limit: *stream_data_limit,
            }),
            Self::StreamsBlocked {
                direction,
                stream_limit,
            } => Frame::StreamsBlocked(StreamsBlockedFrame {
                direction: *direction,
                stream_limit: *stream_limit,
            }),
            Self::ResetStream {
                stream_id,
                application_error_code,
                final_size,
            } => Frame::ResetStream(ResetStreamFrame {
                stream_id: *stream_id,
                application_error_code: *application_error_code,
                final_size: *final_size,
            }),
            Self::ResetStreamAt {
                stream_id,
                application_error_code,
                final_size,
                reliable_size,
            } => Frame::ResetStreamAt(ResetStreamAtFrame {
                stream_id: *stream_id,
                application_error_code: *application_error_code,
                final_size: *final_size,
                reliable_size: *reliable_size,
            }),
            Self::StopSending {
                stream_id,
                application_error_code,
            } => Frame::StopSending(StopSendingFrame {
                stream_id: *stream_id,
                application_error_code: *application_error_code,
            }),
            Self::HandshakeDone => Frame::HandshakeDone,
            Self::Ping => Frame::Ping,
            Self::NewConnectionId(frame) => Frame::NewConnectionId(frame.clone()),
            Self::RetireConnectionId(sequence) => Frame::RetireConnectionId(*sequence),
        }
    }

    pub fn encode(&self, payload: &mut Vec<u8>) -> Result<()> {
        self.to_frame().encode(payload)
    }
}

#[derive(Clone, Debug)]
pub struct SentPacket {
    pub number: u64,
    pub time_sent: Instant,
    pub size: usize,
    pub ack_eliciting: bool,
    pub in_flight: bool,
    pub frames: Vec<SentFrame>,
}

impl SentPacket {
    pub fn new(
        number: u64,
        time_sent: Instant,
        size: usize,
        ack_eliciting: bool,
        frames: Vec<SentFrame>,
    ) -> Self {
        Self {
            number,
            time_sent,
            size,
            ack_eliciting,
            in_flight: ack_eliciting,
            frames,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AckedPacket {
    pub number: u64,
    pub size: usize,
    pub time_sent: Instant,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LostPacket {
    pub number: u64,
    pub size: usize,
    pub time_sent: Instant,
    pub frames: Vec<SentFrame>,
}

#[derive(Clone, Debug, Default)]
pub struct AckOutcome {
    pub acked: Vec<AckedPacket>,
    pub lost: Vec<LostPacket>,
    pub newest_acked: Option<u64>,
    pub rtt_sample: Option<Duration>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TimeoutEvent {
    Loss {
        space: usize,
        lost: Vec<LostPacket>,
    },
    Probe {
        space: usize,
        count: usize,
        frames: Vec<SentFrame>,
    },
}

#[derive(Clone, Debug)]
pub struct RttEstimator {
    latest_rtt: Option<Duration>,
    min_rtt: Option<Duration>,
    smoothed_rtt: Duration,
    rttvar: Duration,
    max_ack_delay: Duration,
}

impl Default for RttEstimator {
    fn default() -> Self {
        Self {
            latest_rtt: None,
            min_rtt: None,
            smoothed_rtt: INITIAL_RTT,
            rttvar: INITIAL_RTT / 2,
            max_ack_delay: MAX_ACK_DELAY,
        }
    }
}

impl RttEstimator {
    pub fn new() -> Self {
        Self::default()
    }

    pub const fn latest_rtt(&self) -> Option<Duration> {
        self.latest_rtt
    }

    pub const fn min_rtt(&self) -> Option<Duration> {
        self.min_rtt
    }

    pub const fn smoothed_rtt(&self) -> Duration {
        self.smoothed_rtt
    }

    pub const fn rttvar(&self) -> Duration {
        self.rttvar
    }

    pub const fn max_ack_delay(&self) -> Duration {
        self.max_ack_delay
    }

    pub fn set_max_ack_delay(&mut self, delay: Duration) {
        self.max_ack_delay = delay;
    }

    pub fn sample(&mut self, latest_rtt: Duration, ack_delay: Duration, apply_ack_delay: bool) {
        if self.min_rtt.is_none_or(|min| latest_rtt < min) {
            self.min_rtt = Some(latest_rtt);
        }
        let min_rtt = self.min_rtt.unwrap_or(latest_rtt);
        let mut adjusted = latest_rtt;
        if apply_ack_delay {
            let delay = ack_delay.min(self.max_ack_delay);
            if latest_rtt >= min_rtt.saturating_add(delay) {
                adjusted = latest_rtt - delay;
            }
        }
        if self.latest_rtt.is_none() {
            self.smoothed_rtt = latest_rtt;
            self.rttvar = latest_rtt / 2;
        } else {
            let difference = self.smoothed_rtt.abs_diff(adjusted);
            self.rttvar = self.rttvar.saturating_mul(3) / 4 + difference / 4;
            self.smoothed_rtt = self.smoothed_rtt.saturating_mul(7) / 8 + adjusted / 8;
        }
        self.latest_rtt = Some(latest_rtt);
    }

    pub fn loss_delay(&self) -> Duration {
        let base = self
            .latest_rtt
            .unwrap_or(self.smoothed_rtt)
            .max(self.smoothed_rtt);
        let delay = base.saturating_mul(LOSS_TIME_THRESHOLD) / LOSS_TIME_DENOMINATOR;
        delay.max(TIMER_GRANULARITY)
    }

    pub fn pto_duration(&self, pto_count: u32, include_ack_delay: bool) -> Duration {
        let mut duration = self.smoothed_rtt + self.rttvar.saturating_mul(4).max(TIMER_GRANULARITY);
        if include_ack_delay {
            duration += self.max_ack_delay;
        }
        let factor = 1u32.checked_shl(pto_count).unwrap_or(u32::MAX);
        duration.saturating_mul(factor)
    }
}

#[derive(Clone, Debug, Default)]
struct PacketSpace {
    sent: BTreeMap<u64, SentPacket>,
    largest_acked: Option<u64>,
    loss_time: Option<Instant>,
    ack_eliciting: usize,
    last_sent: Option<Instant>,
}

#[derive(Clone, Debug, Default)]
pub struct LossRecovery {
    rtt: RttEstimator,
    spaces: [PacketSpace; SPACES],
    pto_count: u32,
    pto_anchor: Option<(usize, Instant)>,
}

impl LossRecovery {
    pub fn new() -> Self {
        Self::default()
    }

    pub const fn rtt(&self) -> &RttEstimator {
        &self.rtt
    }

    pub fn rtt_mut(&mut self) -> &mut RttEstimator {
        &mut self.rtt
    }

    pub fn reset_rtt(&mut self) {
        let max_ack_delay = self.rtt.max_ack_delay();
        self.rtt = RttEstimator::new();
        self.rtt.set_max_ack_delay(max_ack_delay);
        self.pto_count = 0;
        self.pto_anchor = None;
    }

    pub const fn pto_count(&self) -> u32 {
        self.pto_count
    }

    pub fn largest_acked(&self, space: usize) -> Option<u64> {
        self.spaces.get(space).and_then(|entry| entry.largest_acked)
    }

    pub fn outstanding(&self, space: usize) -> usize {
        self.spaces.get(space).map_or(0, |entry| entry.sent.len())
    }

    pub fn ack_eliciting_in_flight(&self, space: usize) -> usize {
        self.spaces
            .get(space)
            .map_or(0, |entry| entry.ack_eliciting)
    }

    pub fn on_packet_sent(&mut self, space: usize, packet: SentPacket) {
        let Some(entry) = self.spaces.get_mut(space) else {
            return;
        };
        if !packet.in_flight {
            return;
        }
        if packet.ack_eliciting {
            entry.ack_eliciting = entry.ack_eliciting.saturating_add(1);
        }
        entry.last_sent = Some(packet.time_sent);
        entry.sent.insert(packet.number, packet);
    }

    pub fn on_ack(
        &mut self,
        space: usize,
        ack: &AckFrame,
        now: Instant,
        apply_ack_delay: bool,
        ack_delay_exponent: u8,
    ) -> AckOutcome {
        let mut outcome = AckOutcome::default();
        let Some(entry) = self.spaces.get_mut(space) else {
            return outcome;
        };
        let largest = ack.largest_acknowledged;
        outcome.newest_acked = entry
            .largest_acked
            .is_none_or(|current| largest > current)
            .then_some(largest);
        if entry.largest_acked.is_none_or(|current| largest > current) {
            entry.largest_acked = Some(largest);
        }

        let rtt_sample = entry
            .sent
            .get(&largest)
            .filter(|packet| packet.ack_eliciting && ack_contains(ack, largest))
            .map(|packet| {
                (
                    now.saturating_duration_since(packet.time_sent),
                    packet.time_sent,
                )
            });

        let numbers: Vec<u64> = entry
            .sent
            .range(..=largest)
            .filter(|(number, _)| ack_contains(ack, **number))
            .map(|(number, _)| *number)
            .collect();
        let mut acked_ack_eliciting = false;
        for number in numbers {
            let Some(packet) = entry.sent.remove(&number) else {
                continue;
            };
            if packet.ack_eliciting {
                entry.ack_eliciting = entry.ack_eliciting.saturating_sub(1);
                acked_ack_eliciting = true;
            }
            if packet.in_flight {
                outcome.acked.push(AckedPacket {
                    number,
                    size: packet.size,
                    time_sent: packet.time_sent,
                });
            }
        }

        if let Some((latest_rtt, _)) = rtt_sample {
            let exponent = ack_delay_exponent.min(20);
            let micros = ack
                .ack_delay
                .saturating_mul(1u64.checked_shl(u32::from(exponent)).unwrap_or(1));
            let ack_delay = if apply_ack_delay {
                Duration::from_micros(micros)
            } else {
                Duration::ZERO
            };
            self.rtt.sample(latest_rtt, ack_delay, apply_ack_delay);
            outcome.rtt_sample = Some(latest_rtt);
        }

        if acked_ack_eliciting {
            self.pto_count = 0;
            self.pto_anchor = None;
        }

        self.detect_lost(space, now, &mut outcome);
        outcome
    }

    pub fn timer(&self) -> Option<Instant> {
        let mut loss: Option<(Instant, usize)> = None;
        for (index, space) in self.spaces.iter().enumerate() {
            let Some(time) = space.loss_time else {
                continue;
            };
            if loss.is_none_or(|(current, _)| time < current) {
                loss = Some((time, index));
            }
        }
        if let Some((time, _)) = loss {
            return Some(time);
        }
        self.pto_deadline().map(|(time, _)| time)
    }

    fn pto_deadline(&self) -> Option<(Instant, usize)> {
        let mut best: Option<(Instant, usize)> = None;
        for (index, space) in self.spaces.iter().enumerate() {
            if space.ack_eliciting == 0 {
                continue;
            }
            let Some(last) = space.last_sent else {
                continue;
            };
            let anchor = match self.pto_anchor {
                Some((anchor_space, anchor_time)) if anchor_space == index => last.max(anchor_time),
                _ => last,
            };
            let duration = self.rtt.pto_duration(self.pto_count, index == 2);
            let deadline = anchor.checked_add(duration).unwrap_or(anchor);
            if best.is_none_or(|(current, _)| deadline < current) {
                best = Some((deadline, index));
            }
        }
        best
    }

    pub fn on_timeout(&mut self, now: Instant) -> Option<TimeoutEvent> {
        let timer = self.timer()?;
        if now < timer {
            return None;
        }
        let mut loss_space: Option<(Instant, usize)> = None;
        for (index, space) in self.spaces.iter().enumerate() {
            let Some(time) = space.loss_time else {
                continue;
            };
            if time <= now && loss_space.is_none_or(|(current, _)| time < current) {
                loss_space = Some((time, index));
            }
        }
        if let Some((_, index)) = loss_space {
            if let Some(space) = self.spaces.get_mut(index) {
                space.loss_time = None;
            }
            let mut outcome = AckOutcome::default();
            self.detect_lost(index, now, &mut outcome);
            if !outcome.lost.is_empty() {
                return Some(TimeoutEvent::Loss {
                    space: index,
                    lost: outcome.lost,
                });
            }
        }
        let (_, space) = self.pto_deadline()?;
        self.pto_count = self.pto_count.saturating_add(1);
        self.pto_anchor = Some((space, now));
        let count = if space == 2 { 1 } else { 2 };
        let frames = self.oldest_frames(space, count);
        Some(TimeoutEvent::Probe {
            space,
            count,
            frames,
        })
    }

    pub fn discard_space(&mut self, space: usize) {
        if let Some(entry) = self.spaces.get_mut(space) {
            entry.sent.clear();
            entry.largest_acked = None;
            entry.loss_time = None;
            entry.ack_eliciting = 0;
            entry.last_sent = None;
        }
        if matches!(self.pto_anchor, Some((anchor_space, _)) if anchor_space == space) {
            self.pto_anchor = None;
        }
    }

    pub fn pto(&self) -> Option<Instant> {
        self.pto_deadline().map(|(time, _)| time)
    }

    fn oldest_frames(&self, space: usize, count: usize) -> Vec<SentFrame> {
        let Some(entry) = self.spaces.get(space) else {
            return Vec::new();
        };
        let mut frames = Vec::new();
        for packet in entry.sent.values().take(count) {
            frames.extend(packet.frames.iter().cloned());
        }
        frames
    }

    fn detect_lost(&mut self, space: usize, now: Instant, outcome: &mut AckOutcome) {
        let loss_delay = self.rtt.loss_delay();
        let Some(entry) = self.spaces.get_mut(space) else {
            return;
        };
        let Some(largest) = entry.largest_acked else {
            entry.loss_time = None;
            return;
        };
        let lost_before = now.checked_sub(loss_delay);
        let mut lost_numbers = Vec::new();
        let mut loss_time: Option<Instant> = None;
        for (&number, packet) in &entry.sent {
            if number > largest {
                break;
            }
            let below_threshold = number.saturating_add(PACKET_THRESHOLD) <= largest;
            let time_expired = lost_before.is_some_and(|before| packet.time_sent <= before);
            if below_threshold || time_expired {
                lost_numbers.push(number);
            } else {
                let deadline = packet.time_sent.checked_add(loss_delay).unwrap_or(now);
                loss_time = Some(loss_time.map_or(deadline, |current| current.min(deadline)));
            }
        }
        entry.loss_time = loss_time;
        for number in lost_numbers {
            let Some(packet) = entry.sent.remove(&number) else {
                continue;
            };
            if packet.ack_eliciting {
                entry.ack_eliciting = entry.ack_eliciting.saturating_sub(1);
            }
            outcome.lost.push(LostPacket {
                number,
                size: packet.size,
                time_sent: packet.time_sent,
                frames: packet.frames,
            });
        }
    }
}

fn ack_contains(ack: &AckFrame, number: u64) -> bool {
    ack.ranges
        .iter()
        .any(|range| number >= range.smallest && number <= range.largest)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::frame::AckRange;

    fn ack(largest: u64) -> AckFrame {
        AckFrame {
            largest_acknowledged: largest,
            ack_delay: 0,
            ranges: vec![AckRange {
                smallest: largest,
                largest,
            }],
            ecn: None,
        }
    }

    fn packet(number: u64, now: Instant) -> SentPacket {
        SentPacket::new(number, now, 1200, true, vec![SentFrame::Ping])
    }

    #[test]
    fn rtt_first_sample_and_variance() {
        let mut rtt = RttEstimator::new();
        rtt.sample(Duration::from_millis(100), Duration::ZERO, false);
        assert_eq!(rtt.latest_rtt(), Some(Duration::from_millis(100)));
        assert_eq!(rtt.min_rtt(), Some(Duration::from_millis(100)));
        assert_eq!(rtt.smoothed_rtt(), Duration::from_millis(100));
        assert_eq!(rtt.rttvar(), Duration::from_millis(50));

        rtt.sample(Duration::from_millis(200), Duration::from_millis(20), true);
        assert_eq!(rtt.min_rtt(), Some(Duration::from_millis(100)));
        assert_eq!(rtt.smoothed_rtt(), Duration::from_millis(110));
        assert_eq!(rtt.rttvar(), Duration::from_micros(57_500));
    }

    #[test]
    fn rtt_ignores_ack_delay_when_disabled() {
        let mut rtt = RttEstimator::new();
        rtt.sample(Duration::from_millis(100), Duration::ZERO, false);
        rtt.sample(Duration::from_millis(200), Duration::from_millis(20), false);
        assert_eq!(rtt.smoothed_rtt(), Duration::from_micros(112_500));
        assert_eq!(rtt.rttvar(), Duration::from_micros(62_500));
    }

    #[test]
    fn packet_threshold_declares_loss() {
        let mut recovery = LossRecovery::new();
        let now = Instant::now();
        for number in 0..5 {
            recovery.on_packet_sent(0, packet(number, now));
        }
        let outcome = recovery.on_ack(0, &ack(4), now, false, 3);
        let lost: Vec<u64> = outcome.lost.iter().map(|entry| entry.number).collect();
        assert_eq!(lost, vec![0, 1]);
        assert_eq!(outcome.acked.len(), 1);
        assert_eq!(recovery.outstanding(0), 2);
    }

    #[test]
    fn time_threshold_declares_loss() {
        let mut recovery = LossRecovery::new();
        let start = Instant::now();
        recovery.on_packet_sent(0, packet(0, start));
        recovery.on_packet_sent(0, packet(1, start + Duration::from_millis(300)));
        let outcome = recovery.on_ack(0, &ack(1), start + Duration::from_millis(600), false, 3);
        assert_eq!(outcome.lost.len(), 1);
        assert_eq!(outcome.lost[0].number, 0);
    }

    #[test]
    fn acked_packet_is_not_retransmitted() {
        let mut recovery = LossRecovery::new();
        let now = Instant::now();
        recovery.on_packet_sent(2, packet(7, now));
        let outcome = recovery.on_ack(2, &ack(7), now, true, 3);
        assert_eq!(outcome.acked.len(), 1);
        assert!(outcome.lost.is_empty());
        assert_eq!(recovery.outstanding(2), 0);
    }

    #[test]
    fn pto_backoff_doubles_deadline() {
        let mut recovery = LossRecovery::new();
        let start = Instant::now();
        recovery.on_packet_sent(0, packet(0, start));
        let first = recovery.timer().expect("pto");
        let first_delay = first.saturating_duration_since(start);
        let event = recovery.on_timeout(first).expect("probe");
        assert!(matches!(event, TimeoutEvent::Probe { space: 0, .. }));
        let second = recovery.timer().expect("backoff");
        let second_delay = second.saturating_duration_since(first);
        assert_eq!(second_delay, first_delay.saturating_mul(2));
        assert_eq!(recovery.pto_count(), 1);
    }

    #[test]
    fn pto_probe_repeats_oldest_frames() {
        let mut recovery = LossRecovery::new();
        let start = Instant::now();
        recovery.on_packet_sent(
            1,
            SentPacket::new(
                0,
                start,
                1200,
                true,
                vec![SentFrame::Crypto {
                    offset: 0,
                    data: Bytes::from_static(b"hello"),
                }],
            ),
        );
        let deadline = recovery.timer().expect("pto");
        let event = recovery.on_timeout(deadline).expect("probe");
        match event {
            TimeoutEvent::Probe { space, frames, .. } => {
                assert_eq!(space, 1);
                assert_eq!(
                    frames,
                    vec![SentFrame::Crypto {
                        offset: 0,
                        data: Bytes::from_static(b"hello")
                    }]
                );
            }
            TimeoutEvent::Loss { .. } => panic!("ожидался probe"),
        }
    }

    #[test]
    fn loss_timeout_returns_lost_after_timer() {
        let mut recovery = LossRecovery::new();
        let start = Instant::now();
        recovery.on_packet_sent(0, packet(0, start));
        recovery.on_packet_sent(0, packet(1, start));
        let outcome = recovery.on_ack(0, &ack(1), start + Duration::from_millis(100), false, 3);
        assert!(outcome.lost.is_empty());
        let deadline = recovery.timer().expect("loss timer");
        assert!(deadline > start);
        let event = recovery.on_timeout(deadline).expect("loss event");
        match event {
            TimeoutEvent::Loss { space, lost } => {
                assert_eq!(space, 0);
                assert_eq!(lost.len(), 1);
                assert_eq!(lost[0].number, 0);
            }
            TimeoutEvent::Probe { .. } => panic!("ожидался loss"),
        }
    }

    #[test]
    fn lost_control_frames_are_reported_for_retransmission() {
        let mut recovery = LossRecovery::new();
        let now = Instant::now();
        recovery.on_packet_sent(
            2,
            SentPacket::new(0, now, 1200, true, vec![SentFrame::MaxData(4096)]),
        );
        for number in 1..4 {
            recovery.on_packet_sent(2, packet(number, now));
        }
        let outcome = recovery.on_ack(2, &ack(3), now, true, 3);
        assert_eq!(outcome.lost.len(), 1);
        assert_eq!(outcome.lost[0].frames, vec![SentFrame::MaxData(4096)]);
    }

    #[test]
    fn retransmit_frames_roundtrip_to_wire() {
        let frame = SentFrame::Stream {
            stream_id: 4,
            offset: 8,
            data: Bytes::from_static(b"data"),
            fin: true,
        };
        let mut encoded = Vec::new();
        frame.encode(&mut encoded).expect("encode");
        let decoded =
            Frame::decode_all(&encoded, &crate::frame::Limits::default()).expect("decode");
        assert_eq!(decoded, vec![frame.to_frame()]);
    }

    #[test]
    fn timer_is_none_without_outstanding_packets() {
        let recovery = LossRecovery::new();
        assert!(recovery.timer().is_none());
        assert!(recovery.pto().is_none());
    }
}
