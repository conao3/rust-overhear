//! Silence gate that pauses ASR feeding while audio is quiet.
//!
//! `april-asr` runs continuous inference on every sample fed to it, burning roughly
//! 60% of a CPU core even during complete silence. Suppressing quiet intervals keeps
//! idle CPU near zero, while [`ClockMap`] records cumulative skipped samples so ASR
//! token timestamps map back accurately to [`crate::ring::RingBuffer`] wall time.

use std::collections::VecDeque;

/// Default PCM16 amplitude threshold above which audio is treated as active speech.
pub const DEFAULT_THRESHOLD: u16 = 300;
/// Trailing duration kept open after speech drops below threshold so word endings are not clipped.
const HANGOVER_MS: usize = 400;
const LOOKBACK_MS: usize = 128;

pub struct SilenceGate {
    threshold: u16,
    hangover: usize,
    /// Remaining hangover samples before closing (`0` means closed).
    remaining: usize,
    /// Pre-speech lookback ring flushed when the gate opens so initial consonants are preserved.
    lookback: VecDeque<i16>,
    lookback_samples: usize,
    /// Cumulative number of samples withheld from the ASR engine.
    skipped: u64,
}

impl SilenceGate {
    pub fn new(threshold: u16, sample_rate: u32) -> Self {
        let lookback_samples = sample_rate as usize * LOOKBACK_MS / 1000;
        Self {
            threshold,
            hangover: sample_rate as usize * HANGOVER_MS / 1000,
            remaining: 0,
            lookback: VecDeque::with_capacity(lookback_samples),
            lookback_samples,
            skipped: 0,
        }
    }

    pub fn skipped_samples(&self) -> u64 {
        self.skipped
    }

    pub fn is_open(&self) -> bool {
        self.remaining > 0
    }

    /// Inspect an incoming PCM chunk and return any pieces that should be fed to ASR.
    ///
    /// `force_closed` is set during clip replay so monitor output is never re-transcribed.
    pub fn admit(&mut self, chunk: &[i16], force_closed: bool) -> Vec<Vec<i16>> {
        if force_closed {
            self.remaining = 0;
            self.lookback.clear();
            self.skipped += chunk.len() as u64;
            return Vec::new();
        }
        let loud = chunk.iter().any(|s| s.unsigned_abs() > self.threshold);
        if loud {
            self.remaining = self.hangover;
            let mut samples = Vec::with_capacity(self.lookback.len() + chunk.len());
            self.skipped -= self.lookback.len() as u64;
            samples.extend(self.lookback.drain(..));
            samples.extend_from_slice(chunk);
            return vec![samples];
        }

        if self.remaining > 0 {
            self.remaining = self.remaining.saturating_sub(chunk.len());
            return vec![chunk.to_vec()];
        }
        let skipped = chunk;
        self.skipped += skipped.len() as u64;
        if skipped.len() >= self.lookback_samples {
            self.lookback.clear();
            self.lookback
                .extend(&skipped[skipped.len() - self.lookback_samples..]);
        } else {
            let remove =
                (self.lookback.len() + skipped.len()).saturating_sub(self.lookback_samples);
            self.lookback.drain(..remove);
            self.lookback.extend(skipped);
        }
        Vec::new()
    }
}

/// Piecewise mapping from ASR session time (fed samples) to capture wall time (pushed samples).
///
/// Because `april-asr` often finalizes an utterance only after the next utterance begins,
/// adding a single current skip delta at finalization time would shift earlier tokens forward
/// by the silence gap between sentences. Recording a step point each time the gate reopens
/// lets each token look up the exact cumulative skip active when it was spoken.
#[derive(Debug, Default)]
pub struct ClockMap {
    /// `(fed_sample_offset, cumulative_skipped_samples)` pairs sorted ascending by `fed_sample_offset`.
    points: Vec<(u64, u64)>,
    /// Cumulative skipped samples from the most recently evicted point.
    evicted_skipped: u64,
}

/// Maximum retained mapping points; older points fall outside the audio ring buffer.
const MAX_CLOCK_POINTS: usize = 4096;

impl ClockMap {
    /// Record that ASR sample positions from `fed` onward have skipped `skipped` cumulative samples.
    pub fn record(&mut self, fed: u64, skipped: u64) {
        match self.points.last_mut() {
            Some(&mut (_, last)) if last == skipped => return,
            Some(last) if last.0 == fed => {
                last.1 = skipped;
                return;
            }
            _ => {}
        }
        self.points.push((fed, skipped));
        if self.points.len() > MAX_CLOCK_POINTS {
            if let Some((_, skipped)) = self.points.drain(..MAX_CLOCK_POINTS / 2).next_back() {
                self.evicted_skipped = skipped;
            }
        }
    }

    /// Convert an ASR session timestamp (ms) to capture wall time (ms).
    pub fn to_absolute_ms(&self, asr_ms: u64, sample_rate: u32) -> u64 {
        let rate = sample_rate.max(1) as u64;
        let fed = asr_ms * rate / 1000;
        let index = self.points.partition_point(|&(at, _)| at <= fed);
        let skipped = if index == 0 {
            self.evicted_skipped
        } else {
            self.points[index - 1].1
        };
        asr_ms + skipped * 1000 / rate
    }
}

impl Default for SilenceGate {
    fn default() -> Self {
        Self::new(DEFAULT_THRESHOLD, 16_000)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ring::RingBuffer;

    fn quiet() -> Vec<i16> {
        vec![10; 100]
    }
    fn loud() -> Vec<i16> {
        vec![5000; 100]
    }

    #[test]
    fn closed_while_quiet() {
        let mut gate = SilenceGate::new(DEFAULT_THRESHOLD, 1_000);
        assert!(gate.admit(&quiet(), false).is_empty());
        assert!(gate.admit(&quiet(), false).is_empty());
        // Withheld samples are tracked in `skipped_samples`.
        assert_eq!(gate.skipped_samples(), 200);
        assert!(!gate.is_open());
    }

    #[test]
    fn opens_with_lookback() {
        let mut gate = SilenceGate::new(DEFAULT_THRESHOLD, 1_000);
        gate.admit(&quiet(), false); // Retained in the lookback buffer.
        let out = gate.admit(&loud(), false);
        // Flush lookback samples ahead of the active chunk so word onsets are preserved.
        assert_eq!(out, vec![[quiet(), loud()].concat()]);
        // Flushed lookback samples are no longer counted as skipped.
        assert_eq!(gate.skipped_samples(), 0);
        assert!(gate.is_open());
    }

    #[test]
    fn hangover_keeps_feeding_after_speech() {
        let mut gate = SilenceGate::new(DEFAULT_THRESHOLD, 1_000);
        gate.admit(&loud(), false);
        // Continue feeding quiet chunks while hangover remains active.
        for _ in 0..4 {
            assert_eq!(gate.admit(&quiet(), false).len(), 1);
        }
        // Close once hangover expires.
        assert!(gate.admit(&quiet(), false).is_empty());
    }

    #[test]
    fn clock_map_offsets_each_token_by_its_own_gap() {
        let mut clock = ClockMap::default();
        // Skip 1s before sample 0, speak for 2s, then skip another 3s.
        clock.record(0, 16_000);
        clock.record(32_000, 64_000);
        // First utterance shifts by 1s even if finalized after the second gap.
        assert_eq!(clock.to_absolute_ms(500, 16_000), 1_500);
        assert_eq!(clock.to_absolute_ms(1_999, 16_000), 2_999);
        // Second utterance shifts by 4s total.
        assert_eq!(clock.to_absolute_ms(2_000, 16_000), 6_000);
    }

    #[test]
    fn clock_map_merges_points() {
        let mut clock = ClockMap::default();
        assert_eq!(clock.to_absolute_ms(100, 16_000), 100);
        clock.record(0, 1_600);
        clock.record(0, 3_200); // Overwrite identical fed offset.
        clock.record(800, 3_200); // Ignore unchanged skip delta.
        assert_eq!(clock.points, vec![(0, 3_200)]);
    }

    #[test]
    fn force_closed_ignores_loud_audio() {
        let mut gate = SilenceGate::new(DEFAULT_THRESHOLD, 1_000);
        // Muted playback intervals stay closed regardless of amplitude.
        assert!(gate.admit(&loud(), true).is_empty());
        assert_eq!(gate.skipped_samples(), 100);
    }

    #[test]
    fn gate_timing_is_independent_of_capture_chunk_size() {
        for chunk_size in [1, 5, 10, 20, 40, 100] {
            let mut gate = SilenceGate::new(DEFAULT_THRESHOLD, 1_000);
            let mut input = vec![0; 1_000];
            input.extend(vec![5000; 200]);
            input.extend(vec![0; 1_000]);
            let admitted: Vec<_> = input
                .chunks(chunk_size)
                .flat_map(|chunk| gate.admit(chunk, false))
                .flatten()
                .collect();
            assert_eq!(admitted.len(), 128 + 200 + 400, "chunk_size={chunk_size}");
            assert_eq!(
                gate.skipped_samples() as usize + admitted.len(),
                input.len()
            );
            assert_eq!(&admitted[128..328], &[5000; 200]);
        }
    }

    #[test]
    fn latency_subtracted_after_clock_map_prevents_rewind() {
        let mut clock = ClockMap::default();
        // 2s speech (0..32_000 fed), then 20s silence (320_000 skipped).
        clock.record(32_000, 320_000);
        // Token arrives at raw ASR ms 2_150 (150ms after resume).
        let raw_asr_ms = 2_150;
        let latency_ms = 400;
        let fixed = clock
            .to_absolute_ms(raw_asr_ms, 16_000)
            .saturating_sub(latency_ms);
        assert_eq!(fixed, 21_750);
    }

    #[test]
    fn clock_map_preserves_evicted_skipped_base() {
        let mut clock = ClockMap::default();
        for i in 1..=(MAX_CLOCK_POINTS as u64 + 10) {
            clock.record(i * 100, i * 1_600);
        }
        assert!(clock.evicted_skipped > 0);
        // Querying before the oldest remaining point must not drop back to 0.
        assert_eq!(
            clock.to_absolute_ms(0, 16_000),
            clock.evicted_skipped * 1000 / 16_000
        );
    }

    #[test]
    fn muting_discards_hangover_and_lookback() {
        let mut gate = SilenceGate::new(DEFAULT_THRESHOLD, 1_000);
        gate.admit(&loud(), false);
        assert!(gate.admit(&loud(), true).is_empty());
        assert!(!gate.is_open());
        assert_eq!(gate.admit(&loud(), false), vec![loud()]);
        assert_eq!(gate.skipped_samples(), 100);
    }

    #[test]
    fn randomized_sample_conservation_clock_monotonicity_and_ring_alignment() {
        let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
        let mut next_u64 = || {
            seed = seed
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            seed
        };
        // Use 1,000 Hz (1 sample == 1 ms) to verify exact sample-to-millisecond RingBuffer alignment.
        let sample_rate = 1_000u32;
        for _case in 0..32 {
            let mut gate = SilenceGate::new(DEFAULT_THRESHOLD, sample_rate);
            let mut clock = ClockMap::default();
            let mut ring = RingBuffer::new(sample_rate, 60);
            let mut total_in: u64 = 0;
            let mut total_fed: u64 = 0;
            let mut prev_abs_ms: u64 = 0;
            let mut spoken_spans: Vec<(u64, u64, i16, usize)> = Vec::new();

            for step in 0..80 {
                let len = ((next_u64() % 256) + 1) as usize;
                let loud = (next_u64() % 3) == 0;
                let muted = (next_u64() % 8) == 0;
                let sample = if muted {
                    0
                } else if loud {
                    1_000 + step as i16
                } else {
                    10
                };
                let chunk = vec![sample; len];
                ring.push(&chunk);
                total_in += len as u64;

                let pieces = gate.admit(&chunk, muted);
                if !pieces.is_empty() {
                    clock.record(total_fed, gate.skipped_samples());
                }
                if loud && !muted {
                    assert_eq!(pieces.len(), 1);
                    let piece_len = pieces[0].len();
                    let lookback_len = piece_len - len;
                    let asr_start_ms = total_fed + lookback_len as u64;
                    let asr_last_ms = asr_start_ms + len as u64 - 1;
                    spoken_spans.push((asr_start_ms, asr_last_ms, sample, len));
                }
                for piece in pieces {
                    total_fed += piece.len() as u64;
                }
                if total_fed > 0 {
                    let abs_ms = clock.to_absolute_ms(total_fed - 1, sample_rate);
                    assert!(
                        abs_ms >= prev_abs_ms,
                        "clock went backwards: {abs_ms} < {prev_abs_ms}"
                    );
                    prev_abs_ms = abs_ms;
                }
            }

            assert_eq!(ring.total_samples(), total_in);
            assert_eq!(gate.skipped_samples() + total_fed, total_in);

            // Every spoken chunk's inclusive ASR timestamp range must map back to the exact samples in RingBuffer.
            for (asr_start, asr_last, expected_sample, expected_len) in spoken_spans {
                let abs_start = clock.to_absolute_ms(asr_start, sample_rate);
                let abs_end = clock.to_absolute_ms(asr_last, sample_rate) + 1;
                assert_eq!(abs_end - abs_start, expected_len as u64);
                let sliced = ring
                    .slice_ms(abs_start, abs_end)
                    .expect("spoken span must remain buffered in ring");
                assert_eq!(sliced, vec![expected_sample; expected_len]);
            }
        }
    }
}
