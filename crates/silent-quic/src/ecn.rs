//! Explicit Congestion Notification (RFC 9000 §13.4).

use crate::frame::EcnCounts;

pub const ECN_SPACES: usize = 3;
const ECN_MASK: u8 = 0x03;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EcnCodepoint {
    #[default]
    NotEct,
    Ect1,
    Ect0,
    Ce,
}

impl EcnCodepoint {
    pub const fn from_bits(bits: u8) -> Self {
        match bits & ECN_MASK {
            0b01 => Self::Ect1,
            0b10 => Self::Ect0,
            0b11 => Self::Ce,
            _ => Self::NotEct,
        }
    }

    pub const fn bits(self) -> u8 {
        match self {
            Self::NotEct => 0b00,
            Self::Ect1 => 0b01,
            Self::Ect0 => 0b10,
            Self::Ce => 0b11,
        }
    }

    pub const fn is_ect(self) -> bool {
        matches!(self, Self::Ect0 | Self::Ect1)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EcnConfig {
    #[default]
    Disabled,
    Enabled,
}

impl EcnConfig {
    pub const fn enabled(self) -> bool {
        matches!(self, Self::Enabled)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EcnState {
    #[default]
    Disabled,
    Testing,
    Capable,
    Failed,
}

impl EcnState {
    pub const fn is_active(self) -> bool {
        matches!(self, Self::Testing | Self::Capable)
    }

    pub const fn failed(self) -> bool {
        matches!(self, Self::Failed)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EcnAckOutcome {
    pub ce_increase: u64,
    pub failed: bool,
    pub state: EcnState,
}

#[derive(Clone, Debug)]
pub struct EcnValidation {
    config: EcnConfig,
    state: EcnState,
    sent_ect0: u64,
    sent_ect1: u64,
    last_counts: [EcnCounts; ECN_SPACES],
    last_largest: [Option<u64>; ECN_SPACES],
}

impl EcnValidation {
    pub fn new(config: EcnConfig) -> Self {
        let state = if config.enabled() {
            EcnState::Testing
        } else {
            EcnState::Disabled
        };
        Self {
            config,
            state,
            sent_ect0: 0,
            sent_ect1: 0,
            last_counts: [EcnCounts::ZERO; ECN_SPACES],
            last_largest: [None; ECN_SPACES],
        }
    }

    pub const fn config(&self) -> EcnConfig {
        self.config
    }

    pub const fn state(&self) -> EcnState {
        self.state
    }

    pub const fn sent_ect0(&self) -> u64 {
        self.sent_ect0
    }

    pub const fn sent_ect1(&self) -> u64 {
        self.sent_ect1
    }

    pub fn last_counts(&self, space: usize) -> EcnCounts {
        self.last_counts
            .get(space)
            .copied()
            .unwrap_or(EcnCounts::ZERO)
    }

    pub fn mark_outgoing(&mut self) -> Option<EcnCodepoint> {
        if !self.state.is_active() {
            return None;
        }
        self.sent_ect0 = self.sent_ect0.saturating_add(1);
        Some(EcnCodepoint::Ect0)
    }

    pub fn on_ack(
        &mut self,
        space: usize,
        counts: Option<EcnCounts>,
        newly_acked_ect0: u64,
        newly_acked_ect1: u64,
        largest_acked: u64,
    ) -> EcnAckOutcome {
        let mut outcome = EcnAckOutcome {
            state: self.state,
            ..EcnAckOutcome::default()
        };
        if !self.state.is_active() || space >= ECN_SPACES {
            return outcome;
        }
        if self
            .last_largest
            .get(space)
            .copied()
            .flatten()
            .is_some_and(|largest| largest_acked <= largest)
        {
            return outcome;
        }
        let Some(counts) = counts else {
            if newly_acked_ect0 > 0 || newly_acked_ect1 > 0 {
                self.fail();
            }
            outcome.state = self.state;
            outcome.failed = self.state.failed();
            return outcome;
        };
        let Some(delta) = counts.checked_delta(self.last_counts[space]) else {
            self.fail();
            outcome.state = self.state;
            outcome.failed = true;
            return outcome;
        };
        if counts.ect0 > self.sent_ect0
            || counts.ect1 > self.sent_ect1
            || newly_acked_ect0 > delta.ect0.saturating_add(delta.ce)
            || newly_acked_ect1 > delta.ect1.saturating_add(delta.ce)
        {
            self.fail();
            outcome.state = self.state;
            outcome.failed = true;
            return outcome;
        }
        self.last_counts[space] = counts;
        self.last_largest[space] = Some(largest_acked);
        let total_ect0 = self
            .last_counts
            .iter()
            .map(|counts| counts.ect0)
            .sum::<u64>();
        let total_ect1 = self
            .last_counts
            .iter()
            .map(|counts| counts.ect1)
            .sum::<u64>();
        if total_ect0 > self.sent_ect0 || total_ect1 > self.sent_ect1 {
            self.fail();
            outcome.state = self.state;
            outcome.failed = true;
            return outcome;
        }
        if self.state == EcnState::Testing && newly_acked_ect0.saturating_add(newly_acked_ect1) > 0
        {
            self.state = EcnState::Capable;
        }
        outcome.ce_increase = delta.ce;
        outcome.state = self.state;
        outcome
    }

    pub fn fail(&mut self) {
        self.state = EcnState::Failed;
    }

    pub fn reset(&mut self) {
        *self = Self::new(self.config);
    }
}

impl EcnCounts {
    pub fn record(&mut self, codepoint: EcnCodepoint) {
        match codepoint {
            EcnCodepoint::Ect0 => self.ect0 = self.ect0.saturating_add(1),
            EcnCodepoint::Ect1 => self.ect1 = self.ect1.saturating_add(1),
            EcnCodepoint::Ce => self.ce = self.ce.saturating_add(1),
            EcnCodepoint::NotEct => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn codepoint_bits_roundtrip() {
        let cases = [
            (0b00u8, EcnCodepoint::NotEct),
            (0b01, EcnCodepoint::Ect1),
            (0b10, EcnCodepoint::Ect0),
            (0b11, EcnCodepoint::Ce),
        ];
        for (bits, codepoint) in cases {
            assert_eq!(EcnCodepoint::from_bits(bits), codepoint);
            assert_eq!(codepoint.bits(), bits);
        }
        assert_eq!(EcnCodepoint::from_bits(0b1111_0110), EcnCodepoint::Ect0);
        assert!(EcnCodepoint::Ect0.is_ect());
        assert!(!EcnCodepoint::Ce.is_ect());
    }

    #[test]
    fn counts_record_codepoints() {
        let mut counts = EcnCounts::ZERO;
        counts.record(EcnCodepoint::Ect0);
        counts.record(EcnCodepoint::Ect0);
        counts.record(EcnCodepoint::Ect1);
        counts.record(EcnCodepoint::Ce);
        counts.record(EcnCodepoint::NotEct);
        assert_eq!(counts.ect0, 2);
        assert_eq!(counts.ect1, 1);
        assert_eq!(counts.ce, 1);
        assert_eq!(counts.total(), 4);
    }

    #[test]
    fn counts_delta_rejects_decrease() {
        let base = EcnCounts {
            ect0: 5,
            ect1: 1,
            ce: 2,
        };
        let next = EcnCounts {
            ect0: 7,
            ect1: 1,
            ce: 3,
        };
        assert_eq!(
            next.checked_delta(base),
            Some(EcnCounts {
                ect0: 2,
                ect1: 0,
                ce: 1
            })
        );
        assert_eq!(base.checked_delta(next), None);
    }

    #[test]
    fn disabled_ecn_never_marks_or_validates() {
        let mut validation = EcnValidation::new(EcnConfig::Disabled);
        assert_eq!(validation.state(), EcnState::Disabled);
        assert_eq!(validation.mark_outgoing(), None);
        let outcome = validation.on_ack(0, None, 3, 0, 10);
        assert!(!outcome.failed);
        assert_eq!(outcome.ce_increase, 0);
        assert_eq!(validation.state(), EcnState::Disabled);
    }

    #[test]
    fn enabled_ecn_marks_ect0_and_becomes_capable() {
        let mut validation = EcnValidation::new(EcnConfig::Enabled);
        assert_eq!(validation.state(), EcnState::Testing);
        assert_eq!(validation.mark_outgoing(), Some(EcnCodepoint::Ect0));
        assert_eq!(validation.sent_ect0(), 1);
        let outcome = validation.on_ack(
            0,
            Some(EcnCounts {
                ect0: 1,
                ect1: 0,
                ce: 0,
            }),
            1,
            0,
            5,
        );
        assert!(!outcome.failed);
        assert_eq!(outcome.ce_increase, 0);
        assert_eq!(validation.state(), EcnState::Capable);
    }

    #[test]
    fn ce_markings_report_increase() {
        let mut validation = EcnValidation::new(EcnConfig::Enabled);
        for _ in 0..5 {
            validation.mark_outgoing();
        }
        let outcome = validation.on_ack(
            2,
            Some(EcnCounts {
                ect0: 4,
                ect1: 0,
                ce: 1,
            }),
            1,
            0,
            9,
        );
        assert!(!outcome.failed);
        assert_eq!(outcome.ce_increase, 1);
        assert_eq!(outcome.state, EcnState::Capable);
        let second = validation.on_ack(
            2,
            Some(EcnCounts {
                ect0: 4,
                ect1: 0,
                ce: 3,
            }),
            1,
            0,
            12,
        );
        assert_eq!(second.ce_increase, 2);
    }

    #[test]
    fn missing_counts_fail_validation() {
        let mut validation = EcnValidation::new(EcnConfig::Enabled);
        validation.mark_outgoing();
        let outcome = validation.on_ack(0, None, 1, 0, 1);
        assert!(outcome.failed);
        assert_eq!(validation.state(), EcnState::Failed);
        assert_eq!(validation.mark_outgoing(), None);
    }

    #[test]
    fn token_loss_fails_validation() {
        let mut validation = EcnValidation::new(EcnConfig::Enabled);
        validation.mark_outgoing();
        validation.mark_outgoing();
        let outcome = validation.on_ack(
            0,
            Some(EcnCounts {
                ect0: 1,
                ect1: 0,
                ce: 0,
            }),
            2,
            0,
            3,
        );
        assert!(outcome.failed);
        assert_eq!(validation.state(), EcnState::Failed);
    }

    #[test]
    fn decreasing_counts_fail_validation() {
        let mut validation = EcnValidation::new(EcnConfig::Enabled);
        for _ in 0..5 {
            validation.mark_outgoing();
        }
        validation.on_ack(
            1,
            Some(EcnCounts {
                ect0: 3,
                ect1: 0,
                ce: 0,
            }),
            3,
            0,
            3,
        );
        let outcome = validation.on_ack(
            1,
            Some(EcnCounts {
                ect0: 1,
                ect1: 0,
                ce: 0,
            }),
            1,
            0,
            4,
        );
        assert!(outcome.failed);
        assert_eq!(validation.state(), EcnState::Failed);
    }

    #[test]
    fn unexpected_ects_fail_validation() {
        let mut validation = EcnValidation::new(EcnConfig::Enabled);
        validation.mark_outgoing();
        let outcome = validation.on_ack(
            0,
            Some(EcnCounts {
                ect0: 1,
                ect1: 2,
                ce: 0,
            }),
            1,
            0,
            1,
        );
        assert!(outcome.failed);
    }

    #[test]
    fn reordered_ack_does_not_fail_validation() {
        let mut validation = EcnValidation::new(EcnConfig::Enabled);
        validation.mark_outgoing();
        validation.on_ack(
            0,
            Some(EcnCounts {
                ect0: 1,
                ect1: 0,
                ce: 0,
            }),
            1,
            0,
            5,
        );
        let outcome = validation.on_ack(
            0,
            Some(EcnCounts {
                ect0: 0,
                ect1: 0,
                ce: 0,
            }),
            1,
            0,
            4,
        );
        assert!(!outcome.failed);
        assert_eq!(validation.state(), EcnState::Capable);
    }

    #[test]
    fn summed_counts_across_spaces_cannot_exceed_sent() {
        let mut validation = EcnValidation::new(EcnConfig::Enabled);
        for _ in 0..6 {
            validation.mark_outgoing();
        }
        let first = validation.on_ack(
            0,
            Some(EcnCounts {
                ect0: 4,
                ect1: 0,
                ce: 0,
            }),
            4,
            0,
            4,
        );
        assert!(!first.failed);
        let second = validation.on_ack(
            1,
            Some(EcnCounts {
                ect0: 4,
                ect1: 0,
                ce: 0,
            }),
            2,
            0,
            2,
        );
        assert!(second.failed);
        assert_eq!(validation.state(), EcnState::Failed);
    }

    #[test]
    fn counts_are_tracked_per_space() {
        let mut validation = EcnValidation::new(EcnConfig::Enabled);
        for _ in 0..4 {
            validation.mark_outgoing();
        }
        validation.on_ack(
            0,
            Some(EcnCounts {
                ect0: 2,
                ect1: 0,
                ce: 0,
            }),
            2,
            0,
            2,
        );
        validation.on_ack(
            1,
            Some(EcnCounts {
                ect0: 2,
                ect1: 0,
                ce: 0,
            }),
            2,
            0,
            2,
        );
        assert_eq!(validation.last_counts(0).ect0, 2);
        assert_eq!(validation.last_counts(1).ect0, 2);
        assert_eq!(validation.last_counts(2), EcnCounts::ZERO);
    }
}
