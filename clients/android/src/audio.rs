//! Audio for Live mode: the microphone records 16 kHz (every Android
//! device has it); the protocol carries 24 kHz PCM16 mono (`audio_in`).

/// Linear 16 kHz to 24 kHz (3 out for every 2 in), carrying the last sample
/// across chunks so consecutive chunks join without a click.
#[derive(Debug, Default)]
pub struct Upsampler {
    last: Option<i16>,
    /// Position of the next output sample, in input samples, relative to
    /// the start of the next chunk (may be negative: between `last` and it).
    pos: f64,
}

impl Upsampler {
    pub fn push(&mut self, input: &[i16]) -> Vec<i16> {
        self.convert(input, 16_000)
    }

    /// Any input rate to 24 kHz.
    pub fn convert(&mut self, input: &[i16], rate: u32) -> Vec<i16> {
        if input.is_empty() {
            return Vec::new();
        }
        let step = rate as f64 / 24_000.0;
        let mut out = Vec::with_capacity((input.len() as f64 / step) as usize + 2);
        let sample = |i: isize, last: Option<i16>| -> f64 {
            if i < 0 {
                last.unwrap_or(input[0]) as f64
            } else {
                input[i as usize] as f64
            }
        };
        let mut p = self.pos;
        // Strictly before the last sample: a point on it needs the next
        // chunk's first sample, and comes out of the next call (at -1).
        while p < (input.len() - 1) as f64 {
            let i = p.floor() as isize;
            let frac = p - i as f64;
            let a = sample(i, self.last);
            let b = sample(i + 1, self.last);
            out.push((a + (b - a) * frac).round().clamp(i16::MIN as f64, i16::MAX as f64) as i16);
            p += step;
        }
        self.pos = p - input.len() as f64;
        self.last = input.last().copied();
        out
    }
}

/// A PCM16 WAV file: (samples of the first channel, sample rate). For the
/// emulator, whose microphone hears nothing: a recorded request played in.
pub fn read_wav(bytes: &[u8]) -> Result<(Vec<i16>, u32), String> {
    if bytes.len() < 12 || &bytes[..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err("not a WAV file".into());
    }
    let (mut channels, mut rate, mut bits) = (0u16, 0u32, 0u16);
    let mut at = 12;
    while at + 8 <= bytes.len() {
        let id = &bytes[at..at + 4];
        let len = u32::from_le_bytes(bytes[at + 4..at + 8].try_into().unwrap()) as usize;
        let body = &bytes[at + 8..(at + 8 + len).min(bytes.len())];
        if id == b"fmt " && body.len() >= 16 {
            channels = u16::from_le_bytes([body[2], body[3]]);
            rate = u32::from_le_bytes(body[4..8].try_into().unwrap());
            bits = u16::from_le_bytes([body[14], body[15]]);
        } else if id == b"data" {
            if bits != 16 || channels == 0 {
                return Err(format!("need 16-bit PCM, got {bits}-bit, {channels} channels"));
            }
            let frame = 2 * channels as usize;
            let samples = body
                .chunks_exact(frame)
                .map(|f| i16::from_le_bytes([f[0], f[1]]))
                .collect();
            return Ok((samples, rate));
        }
        at += 8 + len + (len & 1);
    }
    Err("no data chunk".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upsamples_three_for_two_across_chunks() {
        let mut u = Upsampler::default();
        let a = u.push(&[0, 300, 600, 900]);
        let b = u.push(&[1200, 1500, 1800, 2100]);
        let all: Vec<i16> = a.into_iter().chain(b).collect();
        // A ramp stays a ramp at 2/3 the step, with no jump between chunks.
        for w in all.windows(2) {
            assert_eq!(w[1] - w[0], 200, "{all:?}");
        }
        assert_eq!(all.len(), 11);
    }

    #[test]
    fn a_point_on_the_last_sample_waits_for_the_next_chunk() {
        // 48 kHz steps by 2: the third point lands exactly on index 2.
        let mut u = Upsampler::default();
        assert_eq!(u.convert(&[0, 100, 200], 48_000), vec![0]);
        assert_eq!(u.convert(&[300, 400, 500], 48_000), vec![200, 400]);
    }

    #[test]
    fn reads_a_pcm16_wav() {
        let mut wav = Vec::new();
        wav.extend_from_slice(b"RIFF\0\0\0\0WAVEfmt ");
        wav.extend_from_slice(&16u32.to_le_bytes());
        wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
        wav.extend_from_slice(&1u16.to_le_bytes()); // mono
        wav.extend_from_slice(&22_050u32.to_le_bytes());
        wav.extend_from_slice(&44_100u32.to_le_bytes());
        wav.extend_from_slice(&2u16.to_le_bytes());
        wav.extend_from_slice(&16u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&4u32.to_le_bytes());
        wav.extend_from_slice(&[1, 0, 0xff, 0xff]);
        assert_eq!(read_wav(&wav).unwrap(), (vec![1, -1], 22_050));
        assert!(read_wav(b"nope").is_err());
    }
}
