//! Clock synchronization and playback drift correction.

use std::{collections::VecDeque, sync::OnceLock, time::Instant};

use super::protocol::Anchor;

const WINDOW: usize = 8;
const EMA_ALPHA: f64 = 0.25;
const DEAD_ZONE_US: f64 = 300.0;
const HARD_SEEK_US: u64 = 18_000;
// Rodio's rate adjustment changes pitch as well as speed. Keep both sides close.
const MAX_SPEED_DELTA: f32 = 0.004;
pub const MIN_SPEED: f32 = 1.0 - MAX_SPEED_DELTA;
pub const MAX_SPEED: f32 = 1.0 + MAX_SPEED_DELTA;

/// Monotonic microseconds in this process's clock domain. The two peers' origins may differ.
pub(crate) fn now_us() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_micros() as u64
}

/// A media frame and the time it should reach the DAC, in local monotonic time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PlaybackStart {
    pub at_us: u64,
    pub position_us: u64,
}

impl PlaybackStart {
    /// Leave time to receive the selection, open the relay and prepare the decoder.
    /// A seek or resume can reuse an already open stream.
    pub fn source(
        now: u64,
        position_us: u64,
        cold: bool,
        output_delay_us: u64,
        latency_ms: f64,
    ) -> Self {
        let lead = if cold { 400_000 } else { 180_000 };
        let delay_us = (-latency_offset_ms(latency_ms) * 1000.0).round().max(0.0) as u64;
        Self {
            at_us: now + lead.max(output_delay_us + 50_000) + delay_us,
            position_us,
        }
    }

    pub fn room_time(self, latency_ms: f64) -> u64 {
        self.at_us
            .saturating_add_signed((latency_offset_ms(latency_ms) * 1000.0).round() as i64)
    }

    /// Convert the room's deadline to this device's clock. Handle a start before
    /// this process existed without losing the elapsed part to unsigned rounding.
    pub fn follow(
        now: u64,
        deadline: u64,
        position_us: u64,
        offset_us: f64,
        latency_ms: f64,
    ) -> Self {
        let delta = (deadline as i128 - now as i128) as f64
            - offset_us
            - latency_offset_ms(latency_ms) * 1000.0;
        Self {
            at_us: now.saturating_add(delta.round().max(0.0) as u64),
            position_us: position_us.saturating_add((-delta).round().max(0.0) as u64),
        }
    }

    /// Project again at the actual render frame, including output buffering and
    /// any delay between the session command and the decoder receiving it.
    pub fn position_at(self, presentation_us: u64) -> u64 {
        self.position_us
            .saturating_add(presentation_us.saturating_sub(self.at_us))
    }

    /// New clock probes can improve the first estimate while the stream is
    /// priming. Once frames may be in the device queue they cannot be recalled.
    pub fn can_retime(self, next: Self, now: u64, output_delay_us: u64) -> bool {
        self.position_us == next.position_us
            && self.at_us.abs_diff(next.at_us) >= 100
            && self.at_us.min(next.at_us) > now + output_delay_us + 20_000
    }
}

#[derive(Debug, Clone, Copy)]
struct Sample {
    offset_us: f64,
    rtt_us: u64,
}

/// Estimates source time minus local time using NTP's four timestamps.
#[derive(Default)]
pub struct ClockEstimator {
    samples: VecDeque<Sample>,
    offset_us: Option<f64>,
    rtt_us: u64,
}

impl ClockEstimator {
    /// Updates the estimate, discarding impossible round-trip measurements.
    pub fn observe(&mut self, t0: u64, t1: u64, t2: u64, t3: u64) -> bool {
        let Some(rtt_us) = t3
            .checked_sub(t0)
            .and_then(|span| span.checked_sub(t2.checked_sub(t1)?))
        else {
            return false;
        };
        let offset_us = ((t1 as i128 - t0 as i128) + (t2 as i128 - t3 as i128)) as f64 / 2.0;
        let prev_rtt = self.rtt_us;
        let warming = self.samples.len() < WINDOW;
        if self.samples.len() == WINDOW {
            self.samples.pop_front();
        }
        self.samples.push_back(Sample { offset_us, rtt_us });
        // A single asymmetric exchange can have the lowest RTT and still be
        // biased. Take the median of three similarly fast exchanges when possible.
        let mut fastest: Vec<_> = self.samples.iter().rev().collect();
        fastest.sort_by_key(|s| s.rtt_us);
        let best = fastest[0];
        let estimate = if fastest.len() >= 3
            && fastest[2].rtt_us <= best.rtt_us.saturating_add((best.rtt_us / 2).max(20))
        {
            let mut offsets = [best.offset_us, fastest[1].offset_us, fastest[2].offset_us];
            offsets.sort_unstable_by(f64::total_cmp);
            offsets[1]
        } else {
            best.offset_us
        };
        self.offset_us = Some(match self.offset_us {
            None => estimate,
            Some(_) if warming && best.rtt_us < prev_rtt => estimate,
            Some(prev) => prev + EMA_ALPHA * (estimate - prev),
        });
        self.rtt_us = best.rtt_us;
        true
    }

    /// Smoothed source minus local clock offset and the selected sample's RTT, in microseconds.
    pub fn estimate(&self) -> Option<(f64, u64)> {
        self.offset_us.map(|offset| (offset, self.rtt_us))
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum DriftAction {
    Hold,
    Speed(f32),
    Seek(u64),
}

/// Per-receiver filter. Never chase an isolated callback timestamp spike.
#[derive(Default)]
pub(crate) struct DriftController {
    filtered_us: f64,
    large_error: Option<i128>,
}

impl DriftController {
    pub fn correct(&mut self, target_us: u64, actual_us: u64) -> DriftAction {
        let error = target_us as i128 - actual_us as i128;
        if target_us.abs_diff(actual_us) >= HARD_SEEK_US {
            let confirmed = self
                .large_error
                .is_some_and(|last| last.signum() == error.signum());
            self.large_error = Some(error);
            self.filtered_us = 0.0;
            return if confirmed || error.unsigned_abs() >= 120_000 {
                DriftAction::Seek(target_us)
            } else {
                DriftAction::Hold
            };
        }
        self.large_error = None;
        self.filtered_us += EMA_ALPHA * (error as f64 - self.filtered_us);
        if self.filtered_us.abs() < DEAD_ZONE_US {
            return DriftAction::Hold;
        }
        let delta = (self.filtered_us / 900_000.0) as f32;
        DriftAction::Speed((1.0 + delta).clamp(MIN_SPEED, MAX_SPEED))
    }
}

/// Clamps a per-device output delay adjustment to the supported range.
pub fn latency_offset_ms(value: f64) -> f64 {
    if value.is_nan() {
        0.0
    } else {
        value.clamp(-500.0, 500.0)
    }
}

/// Projects a source anchor into the local device's media timeline. Positive
/// delay compensation advances this device to offset a slower output path.
pub fn target_position_us(anchor: Anchor, local_us: u64, offset_us: f64, latency_ms: f64) -> u64 {
    if !anchor.playing {
        return anchor.position_us;
    }
    let elapsed = local_us as i128 - anchor.source_time_us as i128;
    let projected = anchor.position_us as f64
        + (elapsed as f64 + offset_us).max(0.0)
        + latency_offset_ms(latency_ms) * 1000.0;
    projected.max(0.0).round() as u64
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scheduled_deadlines_include_both_calibrations_and_survive_a_late_join() {
        let source = PlaybackStart::source(1_000_000, 5_000_000, true, 40_000, 12.5);
        assert_eq!(source.at_us, 1_400_000);
        let deadline = source.room_time(12.5);
        let receiver = PlaybackStart::follow(900_000, deadline, source.position_us, 50_000.0, -2.0);
        assert_eq!(receiver.at_us, 1_364_500);
        assert_eq!(receiver.position_us, source.position_us);
        let refined =
            PlaybackStart::follow(1_000_000, deadline, source.position_us, 51_000.0, -2.0);
        assert!(receiver.can_retime(refined, 1_000_000, 30_000));
        assert!(!receiver.can_retime(refined, 1_325_000, 30_000));
        let late = PlaybackStart::follow(1_400_000, deadline, source.position_us, 50_000.0, -2.0);
        assert_eq!(late.at_us, 1_400_000);
        assert_eq!(late.position_at(1_440_000), 5_075_500);
        let new_process = PlaybackStart::follow(10, deadline, 0, 2_000_000.0, 0.0);
        assert_eq!(new_process.position_at(110), 587_610);

        let delayed = PlaybackStart::source(0, 0, false, 250_000, -20.0);
        assert_eq!(delayed.room_time(-20.0), 300_000);
        assert_eq!(delayed.at_us, 320_000);
    }

    #[test]
    fn lowest_rtt_alone_does_not_override_consistent_clock_samples() {
        let mut clock = ClockEstimator::default();
        for i in 0..8_u64 {
            let now = 100_000 * i;
            assert!(clock.observe(now, now + 11_000, now + 11_050, now + 2_050));
        }
        // A lower RTT, but nearly all of it spent in the outbound direction.
        for i in 8..16_u64 {
            let now = 100_000 * i;
            let (out, total) = if i % 8 == 0 {
                (1_700, 1_800)
            } else {
                (1_000, 2_000)
            };
            assert!(clock.observe(now, now + 10_000 + out, now + 10_000 + out, now + total));
            assert_eq!(clock.estimate().unwrap().0, 10_000.0);
        }
    }

    #[test]
    fn rejects_isolated_spikes_and_realigns_persistent_large_errors() {
        let mut controller = DriftController::default();
        assert_eq!(controller.correct(30_000, 0), DriftAction::Hold);
        assert_eq!(controller.correct(10_000, 10_100), DriftAction::Hold);
        assert_eq!(controller.correct(0, 40_000), DriftAction::Hold);
        assert_eq!(controller.correct(0, 41_000), DriftAction::Seek(0));
    }

    #[test]
    fn tracks_clock_drift_with_small_rate_changes_under_jitter() {
        // Two minutes at 60 ms feedback intervals with independent audio clocks.
        for skew in [-150e-6, 150e-6] {
            let mut controller = DriftController::default();
            let mut actual = 12_000.0_f64;
            for tick in 0..2_000 {
                let target = tick * 60_000;
                let noise = [-160.0, 130.0, -80.0, 110.0][tick as usize % 4];
                let speed = match controller.correct(target, (actual + noise).round() as u64) {
                    DriftAction::Seek(_) => panic!("unnecessary hard seek at tick {tick}"),
                    DriftAction::Hold => 1.0,
                    DriftAction::Speed(speed) => speed,
                };
                assert!((0.996..=1.004).contains(&speed));
                if tick >= 100 {
                    assert!(
                        (target as f64 - actual).abs() < 500.0,
                        "tick {tick}, skew {skew}"
                    );
                }
                actual += 60_000.0 * f64::from(speed) * (1.0 + skew);
            }
        }
    }

    #[test]
    fn rejects_invalid_timestamps_and_uses_eight_sample_minimum_then_ema() {
        let mut clock = ClockEstimator::default();
        assert!(!clock.observe(100, 101, 99, 120));
        assert!(!clock.observe(100, 100, 150, 120));
        assert_eq!(clock.estimate(), None);
        assert!(clock.observe(10_000, 9_001, 9_011, 10_012));
        assert_eq!(clock.estimate(), Some((-1_000.0, 2)));
        for _ in 0..7 {
            assert!(clock.observe(10_000, 9_920, 9_930, 10_050));
        }
        assert_eq!(clock.estimate(), Some((-1_000.0, 2)));
        assert!(clock.observe(10_000, 9_920, 9_930, 10_050));
        assert_eq!(clock.estimate(), Some((-775.0, 40)));
        assert!(clock.observe(10_000, 10_301, 10_315, 10_016));
        assert_eq!(clock.estimate(), Some((-506.25, 2)));
    }

    #[test]
    fn projects_playing_and_paused_anchors_with_clamped_device_delay() {
        let anchor = Anchor {
            source_time_us: 100_000,
            position_us: 500_000,
            playing: true,
        };
        assert_eq!(
            target_position_us(anchor, 50_000, 150_000.0, 900.0),
            1_100_000
        );
        assert_eq!(target_position_us(anchor, 10, 0.0, -900.0), 0);
        assert_eq!(target_position_us(anchor, 200_000, 0.0, f64::NAN), 600_000);
        assert_eq!(
            target_position_us(
                Anchor {
                    playing: false,
                    ..anchor
                },
                200_000,
                0.0,
                500.0
            ),
            500_000
        );
    }
}
