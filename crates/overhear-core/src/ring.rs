//! Fixed-capacity PCM16 ring buffer retaining the most recent N seconds of audio.
//!
//! Backs both subtitle replay and Anki audio export, indexing samples on an absolute
//! monotonic counter aligned with `ClockMap`-adjusted ASR timestamps.

pub struct RingBuffer {
    buf: Vec<i16>,
    /// Monotonic count of all samples ever pushed into this buffer.
    total: u64,
    sample_rate: u32,
}

impl RingBuffer {
    pub fn new(sample_rate: u32, seconds: usize) -> Self {
        assert!(sample_rate > 0, "sample rate must be positive");
        let capacity = sample_rate as usize * seconds;
        Self {
            buf: vec![0; capacity],
            total: 0,
            sample_rate,
        }
    }

    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    pub fn capacity(&self) -> usize {
        self.buf.len()
    }

    pub fn total_samples(&self) -> u64 {
        self.total
    }

    pub fn total_ms(&self) -> u64 {
        self.samples_to_ms(self.total)
    }

    pub fn buffered_ms(&self) -> u64 {
        self.samples_to_ms(self.total.min(self.buf.len() as u64))
    }

    fn samples_to_ms(&self, samples: u64) -> u64 {
        let ms = u128::from(samples) * 1000 / u128::from(self.sample_rate);
        ms.min(u128::from(u64::MAX)) as u64
    }

    pub fn push(&mut self, data: &[i16]) {
        let cap = self.buf.len();
        let start = self.total;
        self.total += data.len() as u64;
        if cap == 0 {
            return;
        }
        // Even if a single chunk exceeds capacity and only the tail fits, advance `total`
        // by the full input length so absolute timestamps stay aligned with ASR `time_ms`.
        let kept = if data.len() > cap {
            &data[data.len() - cap..]
        } else {
            data
        };

        // Absolute sample offset where `kept[0]` will reside.
        let start_abs = start + (data.len() - kept.len()) as u64;
        let begin = (start_abs % cap as u64) as usize;
        let first = (cap - begin).min(kept.len());
        self.buf[begin..begin + first].copy_from_slice(&kept[..first]);
        if first < kept.len() {
            let rest = kept.len() - first;
            self.buf[..rest].copy_from_slice(&kept[first..]);
        }
    }

    /// Copy samples in `[start_ms, end_ms)`, or return `None` if already evicted from the ring.
    pub fn slice_ms(&self, start_ms: u64, end_ms: u64) -> Option<Vec<i16>> {
        if end_ms <= start_ms || self.buf.is_empty() {
            return None;
        }
        let to_samples = |ms: u64| {
            let samples = u128::from(ms) * u128::from(self.sample_rate) / 1000;
            samples.min(u128::from(self.total)) as u64
        };
        let start = to_samples(start_ms);
        let end = to_samples(end_ms);
        if start >= end {
            return None;
        }
        let cap = self.buf.len() as u64;
        let oldest = self.total.saturating_sub(cap);
        if start < oldest {
            return None; // Evicted from the ring buffer.
        }

        let len = (end - start) as usize;
        let mut out = Vec::with_capacity(len);
        // Convert absolute sample offset to circular buffer index.
        let begin = (start % cap) as usize;
        let first = (self.buf.len() - begin).min(len);
        out.extend_from_slice(&self.buf[begin..begin + first]);
        if first < len {
            out.extend_from_slice(&self.buf[..len - first]);
        }
        Some(out)
    }
}

/// Encode mono PCM16 samples as a RIFF WAV byte vector served by `/audio/{id}.wav`.
pub fn encode_wav(samples: &[i16], sample_rate: u32) -> Vec<u8> {
    let byte_len = samples
        .len()
        .checked_mul(2)
        .expect("WAV payload size overflow");
    let data_len = u32::try_from(byte_len).expect("WAV payload exceeds u32 max");
    let _riff_size = 36u32
        .checked_add(data_len)
        .expect("WAV RIFF chunk exceeds u32 max");
    let mut out = Vec::with_capacity(44 + byte_len);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&_riff_size.to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes()); // PCM chunk size
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&1u16.to_le_bytes()); // mono
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&(sample_rate * 2).to_le_bytes()); // byte rate
    out.extend_from_slice(&2u16.to_le_bytes()); // block align
    out.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    for s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slice_returns_pushed_range() {
        let mut ring = RingBuffer::new(1000, 2); // 2,000 samples
        let data: Vec<i16> = (0..1500).map(|i| i as i16).collect();
        ring.push(&data);
        assert_eq!(ring.total_ms(), 1500);
        let got = ring.slice_ms(500, 1000).unwrap();
        assert_eq!(got.len(), 500);
        assert_eq!(got[0], 500);
        assert_eq!(got[499], 999);
    }

    #[test]
    fn slice_returns_none_when_evicted() {
        let mut ring = RingBuffer::new(1000, 1); // 1,000 samples
        let data: Vec<i16> = (0..2500).map(|i| i as i16).collect();
        ring.push(&data);
        // Range 0..1500 has already been evicted.
        assert!(ring.slice_ms(0, 500).is_none());
        let got = ring.slice_ms(2000, 2500).unwrap();
        assert_eq!(got.len(), 500);
        assert_eq!(got[0], 2000);
    }

    #[test]
    fn buffered_duration_stops_at_capacity_and_retains_latest_audio() {
        let mut ring = RingBuffer::new(1000, 2);
        assert_eq!(ring.buffered_ms(), 0);
        ring.push(&vec![1; 1500]);
        assert_eq!(ring.buffered_ms(), 1500);
        ring.push(&vec![2; 1000]);
        assert_eq!(ring.total_ms(), 2500);
        assert_eq!(ring.buffered_ms(), 2000);
        assert!(ring.slice_ms(0, 500).is_none());
        assert_eq!(ring.slice_ms(500, 1500).unwrap(), vec![1; 1000]);
        assert_eq!(ring.slice_ms(1500, 2500).unwrap(), vec![2; 1000]);
        ring.push(&vec![3; 3000]);
        assert_eq!(ring.total_ms(), 5500);
        assert_eq!(ring.buffered_ms(), 2000);
        assert_eq!(ring.slice_ms(3500, 5500).unwrap(), vec![3; 2000]);
    }

    #[test]
    fn disabled_retention_still_advances_the_capture_clock() {
        let mut ring = RingBuffer::new(1000, 0);
        ring.push(&[7, 8, 9]);
        assert_eq!(ring.total_ms(), 3);
        assert_eq!(ring.buffered_ms(), 0);
        assert_eq!(ring.slice_ms(0, 3), None);
    }

    #[test]
    fn slices_clamp_to_current_audio_without_timestamp_overflow() {
        let mut ring = RingBuffer::new(1000, 1);
        ring.push(&[7, 8, 9]);
        assert_eq!(ring.slice_ms(1, u64::MAX), Some(vec![8, 9]));
        assert_eq!(ring.slice_ms(u64::MAX - 1, u64::MAX), None);
    }

    #[test]
    fn wav_header_is_44_bytes() {
        let wav = encode_wav(&[0, 1, 2, 3], 16000);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(wav.len(), 44 + 8);
    }

    #[test]
    fn encode_wav_writes_valid_header() {
        let wav = encode_wav(&[0, 1000, -1000], 16_000);
        assert_eq!(&wav[0..4], b"RIFF");
        assert_eq!(u32::from_le_bytes(wav[4..8].try_into().unwrap()), 42);
        assert_eq!(&wav[8..12], b"WAVE");
        assert_eq!(u32::from_le_bytes(wav[24..28].try_into().unwrap()), 16_000);
        assert_eq!(u32::from_le_bytes(wav[40..44].try_into().unwrap()), 6);
        assert_eq!(wav.len(), 50);
    }
}
