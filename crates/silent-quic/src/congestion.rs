//! NewReno congestion control и pacing (RFC 9002 §7–8).

use std::time::{Duration, Instant};

pub const DEFAULT_MAX_DATAGRAM_SIZE: u64 = 1200;
pub const INITIAL_WINDOW_BYTES: u64 = 14_720;
pub const INITIAL_WINDOW_PACKETS: u64 = 10;
pub const MINIMUM_WINDOW_PACKETS: u64 = 2;
pub const PACING_GAIN_SLOW_START: f64 = 1.25;
pub const PACING_GAIN_CONGESTION_AVOIDANCE: f64 = 1.0;
pub const PACING_BURST: u64 = 64 * 1024;

#[derive(Clone, Debug)]
pub struct Pacer {
    tokens: f64,
    capacity: f64,
    last_update: Option<Instant>,
}

impl Pacer {
    pub fn new(capacity: u64) -> Self {
        let capacity = capacity.max(1) as f64;
        Self {
            tokens: capacity,
            capacity,
            last_update: None,
        }
    }

    pub fn capacity(&self) -> u64 {
        self.capacity as u64
    }

    pub fn tokens(&self) -> f64 {
        self.tokens
    }

    pub fn delay(&mut self, now: Instant, bytes: u64, rate: f64) -> Duration {
        self.refill(now, rate);
        let bytes = bytes as f64;
        if self.tokens >= bytes {
            Duration::ZERO
        } else {
            Duration::from_secs_f64((bytes - self.tokens) / rate.max(1.0))
        }
    }

    pub fn consume(&mut self, bytes: usize) {
        self.tokens -= bytes as f64;
    }

    fn refill(&mut self, now: Instant, rate: f64) {
        if let Some(last) = self.last_update {
            let elapsed = now.saturating_duration_since(last).as_secs_f64();
            self.tokens = (self.tokens + elapsed * rate.max(1.0)).min(self.capacity);
        }
        self.last_update = Some(now);
    }
}

#[derive(Clone, Debug)]
pub struct CongestionControl {
    max_datagram_size: u64,
    cwnd: u64,
    ssthresh: u64,
    bytes_in_flight: u64,
    recovery_start_time: Option<Instant>,
    pacer: Pacer,
}

impl CongestionControl {
    pub fn new(max_datagram_size: usize) -> Self {
        let max_datagram_size = (max_datagram_size as u64).max(64);
        let initial_window = (INITIAL_WINDOW_PACKETS * max_datagram_size)
            .min((MINIMUM_WINDOW_PACKETS * max_datagram_size).max(INITIAL_WINDOW_BYTES));
        Self {
            max_datagram_size,
            cwnd: initial_window,
            ssthresh: u64::MAX,
            bytes_in_flight: 0,
            recovery_start_time: None,
            pacer: Pacer::new(PACING_BURST.max(initial_window)),
        }
    }

    pub const fn cwnd(&self) -> u64 {
        self.cwnd
    }

    pub const fn ssthresh(&self) -> u64 {
        self.ssthresh
    }

    pub const fn bytes_in_flight(&self) -> u64 {
        self.bytes_in_flight
    }

    pub const fn max_datagram_size(&self) -> u64 {
        self.max_datagram_size
    }

    pub fn send_allowance(&self) -> u64 {
        self.cwnd.saturating_sub(self.bytes_in_flight)
    }

    pub const fn can_send(&self, bytes: u64) -> bool {
        self.bytes_in_flight.saturating_add(bytes) <= self.cwnd
    }

    pub fn in_recovery(&self, sent_time: Instant) -> bool {
        self.recovery_start_time
            .is_some_and(|start| sent_time <= start)
    }

    pub fn pacing_rate(&self, smoothed_rtt: Duration) -> f64 {
        let seconds = smoothed_rtt.as_secs_f64().max(0.001);
        let gain = if self.cwnd < self.ssthresh {
            PACING_GAIN_SLOW_START
        } else {
            PACING_GAIN_CONGESTION_AVOIDANCE
        };
        self.cwnd as f64 / seconds * gain
    }

    pub fn pacing_delay(&mut self, now: Instant, bytes: u64, smoothed_rtt: Duration) -> Duration {
        let rate = self.pacing_rate(smoothed_rtt);
        self.pacer.delay(now, bytes, rate)
    }

    pub fn on_packet_sent(&mut self, size: usize) {
        let bytes = size as u64;
        self.bytes_in_flight = self.bytes_in_flight.saturating_add(bytes);
        self.pacer.consume(size);
    }

    pub fn on_packet_acked(&mut self, size: usize, sent_time: Instant, _now: Instant) {
        let bytes = size as u64;
        self.bytes_in_flight = self.bytes_in_flight.saturating_sub(bytes);
        if self.in_recovery(sent_time) {
            return;
        }
        if self.cwnd < self.ssthresh {
            self.cwnd = self.cwnd.saturating_add(bytes);
        } else {
            let increment = self
                .max_datagram_size
                .saturating_mul(bytes)
                .checked_div(self.cwnd.max(1))
                .unwrap_or(0)
                .max(1);
            self.cwnd = self.cwnd.saturating_add(increment);
        }
    }

    pub fn on_packet_lost(&mut self, size: usize, sent_time: Instant, now: Instant) -> bool {
        let bytes = size as u64;
        self.bytes_in_flight = self.bytes_in_flight.saturating_sub(bytes);
        if self.in_recovery(sent_time) {
            return false;
        }
        self.recovery_start_time = Some(now);
        self.ssthresh = (self.cwnd / 2).max(self.minimum_window());
        self.cwnd = self.ssthresh;
        true
    }

    pub fn discard(&mut self, size: usize) {
        self.bytes_in_flight = self.bytes_in_flight.saturating_sub(size as u64);
    }

    fn minimum_window(&self) -> u64 {
        MINIMUM_WINDOW_PACKETS * self.max_datagram_size
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn initial_window_follows_rfc() {
        let control = CongestionControl::new(1200);
        assert_eq!(control.cwnd(), 12_000);
        assert_eq!(control.ssthresh(), u64::MAX);
        assert_eq!(control.bytes_in_flight(), 0);
        assert_eq!(
            CongestionControl::new(1500).cwnd(),
            (INITIAL_WINDOW_PACKETS * 1500).min(INITIAL_WINDOW_BYTES)
        );
    }

    #[test]
    fn slow_start_grows_by_acked_bytes() {
        let mut control = CongestionControl::new(1200);
        control.on_packet_sent(1200);
        assert_eq!(control.bytes_in_flight(), 1200);
        control.on_packet_acked(1200, Instant::now(), Instant::now());
        assert_eq!(control.bytes_in_flight(), 0);
        assert_eq!(control.cwnd(), 13_200);
    }

    #[test]
    fn loss_halves_window_and_enters_recovery() {
        let mut control = CongestionControl::new(1200);
        let now = Instant::now();
        control.on_packet_sent(1200);
        assert!(control.on_packet_lost(1200, now, now));
        assert_eq!(control.cwnd(), 6_000);
        assert_eq!(control.ssthresh(), 6_000);
        assert_eq!(control.bytes_in_flight(), 0);
        assert!(control.in_recovery(now));
    }

    #[test]
    fn recovery_ignores_further_losses_and_acks() {
        let mut control = CongestionControl::new(1200);
        let now = Instant::now();
        control.on_packet_sent(1200);
        control.on_packet_lost(1200, now, now);
        let cwnd = control.cwnd();
        control.on_packet_sent(1200);
        assert!(!control.on_packet_lost(
            1200,
            now - Duration::from_millis(1),
            now + Duration::from_millis(1)
        ));
        assert_eq!(control.cwnd(), cwnd);
        control.on_packet_sent(1200);
        control.on_packet_acked(1200, now, now + Duration::from_millis(2));
        assert_eq!(control.cwnd(), cwnd);
    }

    #[test]
    fn congestion_avoidance_grows_by_mss_per_rtt() {
        let mut control = CongestionControl::new(1200);
        let now = Instant::now();
        control.on_packet_sent(1200);
        control.on_packet_lost(1200, now, now);
        assert_eq!(control.cwnd(), 6_000);
        control.on_packet_sent(1200);
        control.on_packet_acked(
            1200,
            now + Duration::from_millis(10),
            now + Duration::from_millis(20),
        );
        assert_eq!(control.cwnd(), 6_240);
    }

    #[test]
    fn pacer_refills_over_time() {
        let start = Instant::now();
        let mut pacer = Pacer::new(1200);
        assert_eq!(pacer.delay(start, 1200, 12_000.0), Duration::ZERO);
        pacer.consume(1200);
        assert_eq!(
            pacer.delay(start, 1200, 12_000.0),
            Duration::from_millis(100)
        );
        assert_eq!(
            pacer.delay(start + Duration::from_millis(50), 1200, 12_000.0),
            Duration::from_millis(50)
        );
    }

    #[test]
    fn pacing_rate_uses_slow_start_gain() {
        let control = CongestionControl::new(1200);
        let rate = control.pacing_rate(Duration::from_millis(100));
        assert!((rate - 150_000.0).abs() < 0.5);
    }

    #[test]
    fn send_allowance_tracks_cwnd() {
        let mut control = CongestionControl::new(1200);
        assert_eq!(control.send_allowance(), 12_000);
        control.on_packet_sent(6_000);
        assert_eq!(control.send_allowance(), 6_000);
        assert!(control.can_send(6_000));
        assert!(!control.can_send(6_001));
    }
}
