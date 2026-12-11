//! Congestion control (NewReno, CUBIC) и pacing (RFC 9002 §7–8, RFC 9438).

use std::time::{Duration, Instant};

pub const DEFAULT_MAX_DATAGRAM_SIZE: u64 = 1200;
pub const INITIAL_WINDOW_BYTES: u64 = 14_720;
pub const INITIAL_WINDOW_PACKETS: u64 = 10;
pub const MINIMUM_WINDOW_PACKETS: u64 = 2;
pub const MAX_CONGESTION_WINDOW: u64 = 1 << 31;
pub const PACING_GAIN_SLOW_START: f64 = 1.25;
pub const PACING_GAIN_CONGESTION_AVOIDANCE: f64 = 1.0;
pub const PACING_BURST: u64 = 64 * 1024;
pub const CUBIC_BETA: f64 = 0.7;
pub const CUBIC_C: f64 = 0.4;
pub const CUBIC_ALPHA: f64 = 3.0 * (1.0 - CUBIC_BETA) / (1.0 + CUBIC_BETA);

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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CongestionControllerKind {
    #[default]
    NewReno,
    Cubic,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CongestionStats {
    pub kind: CongestionControllerKind,
    pub cwnd: u64,
    pub ssthresh: u64,
    pub bytes_in_flight: u64,
    pub max_datagram_size: u64,
}

#[derive(Clone, Debug)]
struct Core {
    max_datagram_size: u64,
    cwnd: u64,
    ssthresh: u64,
    bytes_in_flight: u64,
    recovery_start_time: Option<Instant>,
    pacer: Pacer,
}

impl Core {
    fn new(max_datagram_size: usize) -> Self {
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

    fn minimum_window(&self) -> u64 {
        MINIMUM_WINDOW_PACKETS * self.max_datagram_size
    }

    fn clamp_window(&self, window: u64) -> u64 {
        window.clamp(self.minimum_window(), MAX_CONGESTION_WINDOW)
    }

    fn in_recovery(&self, sent_time: Instant) -> bool {
        self.recovery_start_time
            .is_some_and(|start| sent_time <= start)
    }

    fn enter_recovery(&mut self, now: Instant) -> bool {
        self.recovery_start_time = Some(now);
        true
    }

    fn remove_in_flight(&mut self, bytes: u64) {
        self.bytes_in_flight = self.bytes_in_flight.saturating_sub(bytes);
    }

    fn pacing_rate(&self, smoothed_rtt: Duration) -> f64 {
        let seconds = smoothed_rtt.as_secs_f64().max(0.001);
        let gain = if self.cwnd < self.ssthresh {
            PACING_GAIN_SLOW_START
        } else {
            PACING_GAIN_CONGESTION_AVOIDANCE
        };
        self.cwnd as f64 / seconds * gain
    }

    fn pacing_delay(&mut self, now: Instant, bytes: u64, smoothed_rtt: Duration) -> Duration {
        let rate = self.pacing_rate(smoothed_rtt);
        self.pacer.delay(now, bytes, rate)
    }
}

#[derive(Clone, Debug)]
pub struct NewReno {
    core: Core,
}

impl NewReno {
    pub fn new(max_datagram_size: usize) -> Self {
        Self {
            core: Core::new(max_datagram_size),
        }
    }

    pub const fn kind() -> CongestionControllerKind {
        CongestionControllerKind::NewReno
    }

    pub const fn cwnd(&self) -> u64 {
        self.core.cwnd
    }

    pub const fn ssthresh(&self) -> u64 {
        self.core.ssthresh
    }

    pub const fn bytes_in_flight(&self) -> u64 {
        self.core.bytes_in_flight
    }

    pub const fn max_datagram_size(&self) -> u64 {
        self.core.max_datagram_size
    }

    pub fn send_allowance(&self) -> u64 {
        self.core.cwnd.saturating_sub(self.core.bytes_in_flight)
    }

    pub const fn can_send(&self, bytes: u64) -> bool {
        self.core.bytes_in_flight.saturating_add(bytes) <= self.core.cwnd
    }

    pub fn in_recovery(&self, sent_time: Instant) -> bool {
        self.core.in_recovery(sent_time)
    }

    pub fn pacing_rate(&self, smoothed_rtt: Duration) -> f64 {
        self.core.pacing_rate(smoothed_rtt)
    }

    pub fn pacing_delay(&mut self, now: Instant, bytes: u64, smoothed_rtt: Duration) -> Duration {
        self.core.pacing_delay(now, bytes, smoothed_rtt)
    }

    pub fn on_packet_sent(&mut self, size: usize) {
        self.core.bytes_in_flight = self.core.bytes_in_flight.saturating_add(size as u64);
        self.core.pacer.consume(size);
    }

    pub fn on_packet_acked(
        &mut self,
        size: usize,
        sent_time: Instant,
        _now: Instant,
        _rtt: Duration,
    ) {
        let bytes = size as u64;
        self.core.remove_in_flight(bytes);
        if self.core.in_recovery(sent_time) {
            return;
        }
        if self.core.cwnd < self.core.ssthresh {
            self.core.cwnd = self.core.clamp_window(self.core.cwnd.saturating_add(bytes));
            return;
        }
        let increment = self
            .core
            .max_datagram_size
            .saturating_mul(bytes)
            .checked_div(self.core.cwnd.max(1))
            .unwrap_or(0)
            .max(1);
        self.core.cwnd = self
            .core
            .clamp_window(self.core.cwnd.saturating_add(increment));
    }

    pub fn on_packet_lost(&mut self, size: usize, sent_time: Instant, now: Instant) -> bool {
        self.core.remove_in_flight(size as u64);
        if self.core.in_recovery(sent_time) {
            return false;
        }
        self.core.enter_recovery(now);
        self.core.ssthresh = self.core.cwnd / 2;
        self.core.ssthresh = self.core.clamp_window(self.core.ssthresh);
        self.core.cwnd = self.core.ssthresh;
        true
    }

    pub fn on_ecn_ce(&mut self, sent_time: Instant, now: Instant) -> bool {
        if self.core.in_recovery(sent_time) {
            return false;
        }
        self.core.enter_recovery(now);
        self.core.ssthresh = self.core.clamp_window(self.core.cwnd / 2);
        self.core.cwnd = self.core.ssthresh;
        true
    }

    pub fn discard(&mut self, size: usize) {
        self.core.remove_in_flight(size as u64);
    }

    pub fn reset(&mut self) {
        *self = Self::new(self.core.max_datagram_size as usize);
    }
}

#[derive(Clone, Debug)]
pub struct Cubic {
    core: Core,
    fast_convergence: bool,
    w_max: f64,
    cwnd_prior: f64,
    w_est: f64,
    alpha: f64,
    k: f64,
    epoch_start: Option<Instant>,
    last_rtt: Duration,
}

impl Cubic {
    pub fn new(max_datagram_size: usize) -> Self {
        Self {
            core: Core::new(max_datagram_size),
            fast_convergence: true,
            w_max: 0.0,
            cwnd_prior: 0.0,
            w_est: 0.0,
            alpha: CUBIC_ALPHA,
            k: 0.0,
            epoch_start: None,
            last_rtt: Duration::from_millis(100),
        }
    }

    pub fn with_fast_convergence(max_datagram_size: usize, fast_convergence: bool) -> Self {
        let mut controller = Self::new(max_datagram_size);
        controller.fast_convergence = fast_convergence;
        controller
    }

    pub const fn kind() -> CongestionControllerKind {
        CongestionControllerKind::Cubic
    }

    pub const fn cwnd(&self) -> u64 {
        self.core.cwnd
    }

    pub const fn ssthresh(&self) -> u64 {
        self.core.ssthresh
    }

    pub const fn bytes_in_flight(&self) -> u64 {
        self.core.bytes_in_flight
    }

    pub const fn max_datagram_size(&self) -> u64 {
        self.core.max_datagram_size
    }

    pub fn send_allowance(&self) -> u64 {
        self.core.cwnd.saturating_sub(self.core.bytes_in_flight)
    }

    pub const fn can_send(&self, bytes: u64) -> bool {
        self.core.bytes_in_flight.saturating_add(bytes) <= self.core.cwnd
    }

    pub fn in_recovery(&self, sent_time: Instant) -> bool {
        self.core.in_recovery(sent_time)
    }

    pub fn pacing_rate(&self, smoothed_rtt: Duration) -> f64 {
        self.core.pacing_rate(smoothed_rtt)
    }

    pub fn pacing_delay(&mut self, now: Instant, bytes: u64, smoothed_rtt: Duration) -> Duration {
        self.core.pacing_delay(now, bytes, smoothed_rtt)
    }

    pub fn w_max(&self) -> u64 {
        window_from_f64(self.w_max)
    }

    pub fn w_est(&self) -> u64 {
        window_from_f64(self.w_est)
    }

    pub fn on_packet_sent(&mut self, size: usize) {
        self.core.bytes_in_flight = self.core.bytes_in_flight.saturating_add(size as u64);
        self.core.pacer.consume(size);
    }

    pub fn on_packet_acked(
        &mut self,
        size: usize,
        sent_time: Instant,
        now: Instant,
        rtt: Duration,
    ) {
        let bytes = size as u64;
        self.core.remove_in_flight(bytes);
        if self.core.in_recovery(sent_time) {
            return;
        }
        if self.core.cwnd < self.core.ssthresh {
            self.core.cwnd = self.core.clamp_window(self.core.cwnd.saturating_add(bytes));
            if self.core.cwnd >= self.core.ssthresh {
                self.begin_epoch(now);
            }
            return;
        }
        self.congestion_avoidance(bytes, now, rtt);
    }

    pub fn on_packet_lost(&mut self, size: usize, sent_time: Instant, now: Instant) -> bool {
        self.core.remove_in_flight(size as u64);
        if self.core.in_recovery(sent_time) {
            return false;
        }
        self.core.enter_recovery(now);
        self.reduce(now);
        true
    }

    pub fn on_ecn_ce(&mut self, sent_time: Instant, now: Instant) -> bool {
        if self.core.in_recovery(sent_time) {
            return false;
        }
        self.core.enter_recovery(now);
        self.reduce(now);
        true
    }

    pub fn discard(&mut self, size: usize) {
        self.core.remove_in_flight(size as u64);
    }

    pub fn reset(&mut self) {
        let fast_convergence = self.fast_convergence;
        *self = Self::with_fast_convergence(self.core.max_datagram_size as usize, fast_convergence);
    }

    fn begin_epoch(&mut self, now: Instant) {
        let cwnd = self.core.cwnd as f64;
        self.cwnd_prior = cwnd;
        self.w_max = cwnd;
        self.w_est = cwnd;
        self.alpha = CUBIC_ALPHA;
        self.k = 0.0;
        self.epoch_start = Some(now);
    }

    fn reduce(&mut self, now: Instant) {
        let mss = self.core.max_datagram_size as f64;
        let cwnd = self.core.cwnd as f64;
        self.cwnd_prior = cwnd;
        if self.fast_convergence && cwnd < self.w_max {
            self.w_max = cwnd * (1.0 + CUBIC_BETA) / 2.0;
        } else {
            self.w_max = cwnd;
        }
        let reduced = (cwnd * CUBIC_BETA).max(self.core.minimum_window() as f64);
        self.core.ssthresh = window_from_f64(reduced);
        self.core.cwnd = self.core.ssthresh;
        self.epoch_start = Some(now);
        self.w_est = reduced;
        self.alpha = CUBIC_ALPHA;
        let delta = (self.w_max - reduced).max(0.0);
        self.k = (delta / (CUBIC_C * mss)).cbrt();
    }

    fn congestion_avoidance(&mut self, bytes: u64, now: Instant, rtt: Duration) {
        let Some(epoch) = self.epoch_start else {
            self.begin_epoch(now);
            return;
        };
        let mss = self.core.max_datagram_size as f64;
        let cwnd = self.core.cwnd as f64;
        let rtt = if rtt.is_zero() { self.last_rtt } else { rtt };
        self.last_rtt = rtt;
        let elapsed = now.saturating_duration_since(epoch).as_secs_f64();
        let future = elapsed + rtt.as_secs_f64();
        let cubic = self.w_max + CUBIC_C * mss * (future - self.k).powi(3);
        let target = cubic.clamp(cwnd, cwnd * 1.5);
        if self.w_est >= self.cwnd_prior {
            self.alpha = 1.0;
        }
        self.w_est =
            (self.w_est + self.alpha * bytes as f64 * mss / cwnd).min(MAX_CONGESTION_WINDOW as f64);
        let next = if self.w_est > target {
            self.w_est
        } else {
            cwnd + (target - cwnd) * bytes as f64 / cwnd
        }
        .max(self.w_est);
        self.core.cwnd = self.core.clamp_window(window_from_f64(next));
    }
}

fn window_from_f64(value: f64) -> u64 {
    if !value.is_finite() || value <= 0.0 {
        0
    } else if value >= MAX_CONGESTION_WINDOW as f64 {
        MAX_CONGESTION_WINDOW
    } else {
        value as u64
    }
}

#[derive(Clone, Debug)]
pub enum CongestionController {
    NewReno(NewReno),
    Cubic(Cubic),
}

impl CongestionController {
    pub fn new(max_datagram_size: usize) -> Self {
        Self::new_with_kind(CongestionControllerKind::NewReno, max_datagram_size)
    }

    pub fn new_with_kind(kind: CongestionControllerKind, max_datagram_size: usize) -> Self {
        match kind {
            CongestionControllerKind::NewReno => Self::NewReno(NewReno::new(max_datagram_size)),
            CongestionControllerKind::Cubic => Self::Cubic(Cubic::new(max_datagram_size)),
        }
    }

    pub const fn kind(&self) -> CongestionControllerKind {
        match self {
            Self::NewReno(_) => CongestionControllerKind::NewReno,
            Self::Cubic(_) => CongestionControllerKind::Cubic,
        }
    }

    pub const fn cwnd(&self) -> u64 {
        match self {
            Self::NewReno(controller) => controller.cwnd(),
            Self::Cubic(controller) => controller.cwnd(),
        }
    }

    pub const fn ssthresh(&self) -> u64 {
        match self {
            Self::NewReno(controller) => controller.ssthresh(),
            Self::Cubic(controller) => controller.ssthresh(),
        }
    }

    pub const fn bytes_in_flight(&self) -> u64 {
        match self {
            Self::NewReno(controller) => controller.bytes_in_flight(),
            Self::Cubic(controller) => controller.bytes_in_flight(),
        }
    }

    pub const fn max_datagram_size(&self) -> u64 {
        match self {
            Self::NewReno(controller) => controller.max_datagram_size(),
            Self::Cubic(controller) => controller.max_datagram_size(),
        }
    }

    pub fn send_allowance(&self) -> u64 {
        match self {
            Self::NewReno(controller) => controller.send_allowance(),
            Self::Cubic(controller) => controller.send_allowance(),
        }
    }

    pub const fn can_send(&self, bytes: u64) -> bool {
        match self {
            Self::NewReno(controller) => controller.can_send(bytes),
            Self::Cubic(controller) => controller.can_send(bytes),
        }
    }

    pub fn in_recovery(&self, sent_time: Instant) -> bool {
        match self {
            Self::NewReno(controller) => controller.in_recovery(sent_time),
            Self::Cubic(controller) => controller.in_recovery(sent_time),
        }
    }

    pub fn pacing_rate(&self, smoothed_rtt: Duration) -> f64 {
        match self {
            Self::NewReno(controller) => controller.pacing_rate(smoothed_rtt),
            Self::Cubic(controller) => controller.pacing_rate(smoothed_rtt),
        }
    }

    pub fn pacing_delay(&mut self, now: Instant, bytes: u64, smoothed_rtt: Duration) -> Duration {
        match self {
            Self::NewReno(controller) => controller.pacing_delay(now, bytes, smoothed_rtt),
            Self::Cubic(controller) => controller.pacing_delay(now, bytes, smoothed_rtt),
        }
    }

    pub fn on_packet_sent(&mut self, size: usize) {
        match self {
            Self::NewReno(controller) => controller.on_packet_sent(size),
            Self::Cubic(controller) => controller.on_packet_sent(size),
        }
    }

    pub fn on_packet_acked(
        &mut self,
        size: usize,
        sent_time: Instant,
        now: Instant,
        rtt: Duration,
    ) {
        match self {
            Self::NewReno(controller) => controller.on_packet_acked(size, sent_time, now, rtt),
            Self::Cubic(controller) => controller.on_packet_acked(size, sent_time, now, rtt),
        }
    }

    pub fn on_packet_lost(&mut self, size: usize, sent_time: Instant, now: Instant) -> bool {
        match self {
            Self::NewReno(controller) => controller.on_packet_lost(size, sent_time, now),
            Self::Cubic(controller) => controller.on_packet_lost(size, sent_time, now),
        }
    }

    pub fn on_ecn_ce(&mut self, sent_time: Instant, now: Instant) -> bool {
        match self {
            Self::NewReno(controller) => controller.on_ecn_ce(sent_time, now),
            Self::Cubic(controller) => controller.on_ecn_ce(sent_time, now),
        }
    }

    pub fn discard(&mut self, size: usize) {
        match self {
            Self::NewReno(controller) => controller.discard(size),
            Self::Cubic(controller) => controller.discard(size),
        }
    }

    pub fn reset(&mut self) {
        match self {
            Self::NewReno(controller) => controller.reset(),
            Self::Cubic(controller) => controller.reset(),
        }
    }

    pub fn stats(&self) -> CongestionStats {
        CongestionStats {
            kind: self.kind(),
            cwnd: self.cwnd(),
            ssthresh: self.ssthresh(),
            bytes_in_flight: self.bytes_in_flight(),
            max_datagram_size: self.max_datagram_size(),
        }
    }

    pub fn cubic_w_max(&self) -> Option<u64> {
        match self {
            Self::Cubic(controller) => Some(controller.w_max()),
            Self::NewReno(_) => None,
        }
    }

    pub fn cubic_w_est(&self) -> Option<u64> {
        match self {
            Self::Cubic(controller) => Some(controller.w_est()),
            Self::NewReno(_) => None,
        }
    }
}

pub type CongestionControl = CongestionController;

#[cfg(test)]
mod tests {
    use super::*;

    const MSS: usize = 1200;
    const RTT: Duration = Duration::from_millis(100);

    fn cubic() -> CongestionController {
        CongestionController::new_with_kind(CongestionControllerKind::Cubic, MSS)
    }

    fn reno() -> CongestionController {
        CongestionController::new_with_kind(CongestionControllerKind::NewReno, MSS)
    }

    fn ack_after(controller: &mut CongestionController, base: Instant, offset: Duration) {
        let sent = base + offset;
        controller.on_packet_sent(MSS);
        controller.on_packet_acked(MSS, sent, sent + RTT, RTT);
    }

    #[test]
    fn initial_window_follows_rfc() {
        let control = CongestionControl::new(MSS);
        assert_eq!(control.cwnd(), 12_000);
        assert_eq!(control.ssthresh(), u64::MAX);
        assert_eq!(control.bytes_in_flight(), 0);
        assert_eq!(
            CongestionControl::new(1500).cwnd(),
            (INITIAL_WINDOW_PACKETS * 1500).min(INITIAL_WINDOW_BYTES)
        );
    }

    #[test]
    fn default_kind_is_new_reno() {
        let control = CongestionControl::new(MSS);
        assert_eq!(control.kind(), CongestionControllerKind::NewReno);
        assert_eq!(control.cubic_w_max(), None);
        assert_eq!(control.cubic_w_est(), None);
        let stats = control.stats();
        assert_eq!(stats.kind, CongestionControllerKind::NewReno);
        assert_eq!(stats.max_datagram_size, 1200);
    }

    #[test]
    fn slow_start_grows_by_acked_bytes() {
        let mut control = reno();
        control.on_packet_sent(MSS);
        assert_eq!(control.bytes_in_flight(), 1200);
        control.on_packet_acked(MSS, Instant::now(), Instant::now(), RTT);
        assert_eq!(control.bytes_in_flight(), 0);
        assert_eq!(control.cwnd(), 13_200);
    }

    #[test]
    fn loss_halves_window_and_enters_recovery() {
        let mut control = reno();
        let now = Instant::now();
        control.on_packet_sent(MSS);
        assert!(control.on_packet_lost(MSS, now, now));
        assert_eq!(control.cwnd(), 6_000);
        assert_eq!(control.ssthresh(), 6_000);
        assert_eq!(control.bytes_in_flight(), 0);
        assert!(control.in_recovery(now));
    }

    #[test]
    fn recovery_ignores_further_losses_and_acks() {
        let mut control = reno();
        let now = Instant::now();
        control.on_packet_sent(MSS);
        control.on_packet_lost(MSS, now, now);
        let cwnd = control.cwnd();
        control.on_packet_sent(MSS);
        assert!(!control.on_packet_lost(
            MSS,
            now - Duration::from_millis(1),
            now + Duration::from_millis(1)
        ));
        assert_eq!(control.cwnd(), cwnd);
        control.on_packet_sent(MSS);
        control.on_packet_acked(MSS, now, now + Duration::from_millis(2), RTT);
        assert_eq!(control.cwnd(), cwnd);
    }

    #[test]
    fn congestion_avoidance_grows_by_mss_per_rtt() {
        let mut control = reno();
        let now = Instant::now();
        control.on_packet_sent(MSS);
        control.on_packet_lost(MSS, now, now);
        assert_eq!(control.cwnd(), 6_000);
        control.on_packet_sent(MSS);
        control.on_packet_acked(
            MSS,
            now + Duration::from_millis(10),
            now + Duration::from_millis(20),
            RTT,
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
        let control = reno();
        let rate = control.pacing_rate(Duration::from_millis(100));
        assert!((rate - 150_000.0).abs() < 0.5);
    }

    #[test]
    fn send_allowance_tracks_cwnd() {
        let mut control = reno();
        assert_eq!(control.send_allowance(), 12_000);
        control.on_packet_sent(6_000);
        assert_eq!(control.send_allowance(), 6_000);
        assert!(control.can_send(6_000));
        assert!(!control.can_send(6_001));
    }

    #[test]
    fn new_reno_ecn_ce_halves_once_per_flight() {
        let mut control = reno();
        let now = Instant::now();
        assert!(control.on_ecn_ce(now, now));
        assert_eq!(control.cwnd(), 6_000);
        assert_eq!(control.ssthresh(), 6_000);
        let cwnd = control.cwnd();
        assert!(!control.on_ecn_ce(now, now + Duration::from_millis(1)));
        assert_eq!(control.cwnd(), cwnd);
        assert!(control.on_ecn_ce(now + Duration::from_secs(1), now + Duration::from_secs(1)));
    }

    #[test]
    fn new_reno_ce_and_loss_share_one_reduction() {
        let mut control = reno();
        let now = Instant::now();
        control.on_packet_sent(MSS);
        assert!(control.on_packet_lost(MSS, now, now));
        assert_eq!(control.cwnd(), 6_000);
        assert!(!control.on_ecn_ce(now, now + Duration::from_millis(1)));
        assert_eq!(control.cwnd(), 6_000);
    }

    #[test]
    fn cubic_initial_state_matches_new_reno() {
        let control = cubic();
        assert_eq!(control.kind(), CongestionControllerKind::Cubic);
        assert_eq!(control.cwnd(), 12_000);
        assert_eq!(control.ssthresh(), u64::MAX);
        assert_eq!(control.bytes_in_flight(), 0);
        assert_eq!(control.cubic_w_est(), Some(0));
    }

    #[test]
    fn cubic_slow_start_grows_by_acked_bytes() {
        let mut control = cubic();
        control.on_packet_sent(MSS);
        control.on_packet_acked(MSS, Instant::now(), Instant::now(), RTT);
        assert_eq!(control.cwnd(), 13_200);
    }

    #[test]
    fn cubic_loss_applies_beta() {
        let mut control = cubic();
        let now = Instant::now();
        control.on_packet_sent(MSS);
        assert!(control.on_packet_lost(MSS, now, now));
        assert_eq!(control.cwnd(), 8_400);
        assert_eq!(control.ssthresh(), 8_400);
        assert!(control.in_recovery(now));
        assert_eq!(control.cubic_w_max(), Some(12_000));
    }

    #[test]
    fn cubic_recovery_ignores_duplicate_signals() {
        let mut control = cubic();
        let now = Instant::now();
        control.on_packet_sent(MSS);
        control.on_packet_lost(MSS, now, now);
        let cwnd = control.cwnd();
        control.on_packet_sent(MSS);
        assert!(!control.on_packet_lost(
            MSS,
            now - Duration::from_millis(1),
            now + Duration::from_millis(1)
        ));
        assert!(!control.on_ecn_ce(now, now + Duration::from_millis(2)));
        assert_eq!(control.cwnd(), cwnd);
        control.on_packet_sent(MSS);
        control.on_packet_acked(MSS, now, now + Duration::from_millis(3), RTT);
        assert_eq!(control.cwnd(), cwnd);
    }

    #[test]
    fn cubic_grows_during_congestion_avoidance() {
        let mut control = cubic();
        let base = Instant::now();
        control.on_packet_sent(MSS);
        assert!(control.on_packet_lost(MSS, base, base));
        let start = control.cwnd();
        for index in 1..=7u64 {
            ack_after(&mut control, base, Duration::from_millis(index * 10));
        }
        assert!(control.cwnd() > start);
        assert!(control.cwnd() < 12_000);
    }

    #[test]
    fn cubic_fast_convergence_reduces_w_max() {
        let mut control = cubic();
        let base = Instant::now();
        control.on_packet_sent(MSS);
        control.on_packet_lost(MSS, base, base);
        for index in 1..=7u64 {
            ack_after(&mut control, base, Duration::from_millis(index * 10));
        }
        let before = control.cwnd();
        assert!(before < 12_000);
        let second_loss = base + Duration::from_secs(1);
        control.on_packet_sent(MSS);
        assert!(control.on_packet_lost(MSS, second_loss, second_loss));
        let expected = (before as f64 * (1.0 + CUBIC_BETA) / 2.0) as u64;
        assert_eq!(control.cubic_w_max(), Some(expected));
        assert!(control.cubic_w_max().is_some_and(|w| w < before));
    }

    #[test]
    fn cubic_fast_convergence_can_be_disabled() {
        let mut control = Cubic::with_fast_convergence(MSS, false);
        let base = Instant::now();
        control.on_packet_sent(MSS);
        assert!(control.on_packet_lost(MSS, base, base));
        for index in 1..=7u64 {
            let sent = base + Duration::from_millis(index * 10);
            control.on_packet_sent(MSS);
            control.on_packet_acked(MSS, sent, sent + RTT, RTT);
        }
        let before = control.cwnd();
        assert!(before < 12_000);
        let second_loss = base + Duration::from_secs(1);
        control.on_packet_sent(MSS);
        assert!(control.on_packet_lost(MSS, second_loss, second_loss));
        assert_eq!(control.w_max(), before);
    }

    #[test]
    fn cubic_tcp_friendly_keeps_window_above_estimate() {
        let mut control = cubic();
        let base = Instant::now();
        control.on_packet_sent(MSS);
        control.on_packet_lost(MSS, base, base);
        let mut previous = control.cwnd();
        for index in 1..=100u64 {
            ack_after(&mut control, base, Duration::from_millis(index * 10));
            let estimate = control.cubic_w_est().expect("cubic");
            assert!(control.cwnd() >= estimate);
            assert!(control.cwnd() >= previous);
            previous = control.cwnd();
        }
        assert!(previous > 12_000);
    }

    #[test]
    fn cubic_respects_minimum_window() {
        let mut control = cubic();
        let base = Instant::now();
        for second in 0..8u64 {
            let now = base + Duration::from_secs(second);
            control.on_packet_sent(MSS);
            control.on_packet_lost(MSS, now, now);
        }
        assert_eq!(control.cwnd(), MINIMUM_WINDOW_PACKETS * MSS as u64);
    }

    #[test]
    fn cubic_ecn_ce_reduces_once_per_flight() {
        let mut control = cubic();
        let now = Instant::now();
        assert!(control.on_ecn_ce(now, now));
        assert_eq!(control.cwnd(), 8_400);
        assert!(!control.on_ecn_ce(now, now + Duration::from_millis(1)));
        assert_eq!(control.cwnd(), 8_400);
        assert!(control.on_ecn_ce(now + RTT, now + RTT));
        assert_eq!(control.cwnd(), 5_880);
    }

    #[test]
    fn cubic_ce_and_loss_share_one_reduction() {
        let mut control = cubic();
        let now = Instant::now();
        assert!(control.on_ecn_ce(now, now));
        control.on_packet_sent(MSS);
        assert!(!control.on_packet_lost(MSS, now, now + Duration::from_millis(1)));
        assert_eq!(control.cwnd(), 8_400);
    }

    #[test]
    fn cubic_is_deterministic() {
        fn run() -> Vec<u64> {
            let mut control = cubic();
            let base = Instant::now();
            control.on_packet_sent(MSS);
            control.on_packet_lost(MSS, base, base);
            let mut windows = Vec::new();
            for index in 1..=40u64 {
                ack_after(&mut control, base, Duration::from_millis(index * 10));
                windows.push(control.cwnd());
            }
            windows
        }
        assert_eq!(run(), run());
    }

    #[test]
    fn cubic_cwnd_is_bounded() {
        let mut control =
            CongestionController::new_with_kind(CongestionControllerKind::Cubic, 1_000_000);
        let now = Instant::now();
        for _ in 0..4096 {
            control.on_packet_sent(1 << 20);
            control.on_packet_acked(1 << 20, now, now, RTT);
        }
        assert!(control.cwnd() <= MAX_CONGESTION_WINDOW);
        assert!(control.send_allowance() <= MAX_CONGESTION_WINDOW);
    }

    #[test]
    fn reset_restores_initial_state() {
        let mut control = cubic();
        let now = Instant::now();
        control.on_packet_sent(MSS);
        control.on_packet_lost(MSS, now, now);
        control.reset();
        assert_eq!(control.cwnd(), 12_000);
        assert_eq!(control.ssthresh(), u64::MAX);
        assert_eq!(control.bytes_in_flight(), 0);
        assert_eq!(control.kind(), CongestionControllerKind::Cubic);
    }
}
