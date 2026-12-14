use serde::{Deserialize, Serialize};

use crate::{Error, Result, AUDIO_SAMPLE_RATE};

/// A bounded owned chunk of mono signed 16-bit PCM audio.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AudioChunk {
    /// Interleaved samples; mono is required by realtime providers.
    pub samples: Vec<i16>,
    /// Samples per second.
    pub sample_rate: u32,
}

impl AudioChunk {
    /// Construct a chunk, rejecting an absent or zero sample rate.
    pub fn new(samples: Vec<i16>, sample_rate: u32) -> Result<Self> {
        if sample_rate == 0 {
            return Err(Error::InvalidConfig("audio sample rate must be non-zero".into()));
        }
        if samples.len() > sample_rate as usize * 2 {
            return Err(Error::InvalidConfig("audio chunks may contain at most two seconds".into()));
        }
        Ok(Self { samples, sample_rate })
    }

    /// Construct a chunk already in the realtime wire format.
    pub fn wire(samples: Vec<i16>) -> Result<Self> {
        Self::new(samples, AUDIO_SAMPLE_RATE)
    }

    /// Root-mean-square level normalized to `0.0..=1.0`.
    pub fn level(&self) -> f32 {
        rms(&self.samples)
    }
}

/// Compute a normalized RMS level without allocating.
pub fn rms(samples: &[i16]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum = samples.iter().fold(0.0_f64, |sum, &sample| {
        let normalized = f64::from(sample) / 32_768.0;
        sum + normalized * normalized
    });
    (sum / samples.len() as f64).sqrt() as f32
}

/// Linearly resample mono PCM16 to the 24 kHz realtime wire format.
///
/// This small converter is intended for voice, not music. `input` and `output` may be the same
/// rate, in which case samples are copied without conversion.
pub fn pcm16_24khz(input: &[i16], input_rate: u32, output: &mut Vec<i16>) -> Result<()> {
    resample_pcm16(input, input_rate, AUDIO_SAMPLE_RATE, output)
}

/// Resample mono PCM16 between two rates, reusing the output allocation.
pub(crate) fn resample_pcm16(
    input: &[i16],
    input_rate: u32,
    output_rate: u32,
    output: &mut Vec<i16>,
) -> Result<()> {
    if input_rate == 0 || output_rate == 0 {
        return Err(Error::InvalidConfig("audio sample rates must be non-zero".into()));
    }
    output.clear();
    if input.is_empty() {
        return Ok(());
    }
    if input_rate == output_rate {
        output.extend_from_slice(input);
        return Ok(());
    }
    let scaled_len = (input.len() as u128 * u128::from(output_rate) / u128::from(input_rate)).max(1);
    let output_len = usize::try_from(scaled_len)
        .map_err(|_| Error::InvalidConfig("resampled audio is too large for this platform".into()))?;
    output
        .try_reserve(output_len)
        .map_err(|_| Error::InvalidConfig("resampled audio exceeds available memory".into()))?;
    for index in 0..output_len {
        let source = index as f64 * input_rate as f64 / output_rate as f64;
        let left = source.floor() as usize;
        let right = (left + 1).min(input.len() - 1);
        let fraction = source - left as f64;
        let a = input[left.min(input.len() - 1)] as f64;
        let b = input[right] as f64;
        output.push((a + (b - a) * fraction).round().clamp(-32_768.0, 32_767.0) as i16);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silence_and_full_scale_levels() {
        assert_eq!(rms(&[]), 0.0);
        assert_eq!(rms(&[0, 0]), 0.0);
        assert!(rms(&[i16::MAX, i16::MAX]) > 0.99);
    }

    #[test]
    fn resampling_preserves_duration_and_endpoints() {
        let input = [0, 1000, 2000, 3000, 4000, 5000, 6000, 7000, 8000, 9000, 10_000, 11_000];
        let mut output = Vec::new();
        pcm16_24khz(&input, 48_000, &mut output).unwrap();
        assert_eq!(output.len(), 6);
        assert_eq!(output[0], 0);
        pcm16_24khz(&input, AUDIO_SAMPLE_RATE, &mut output).unwrap();
        assert_eq!(output, input);
    }

    #[test]
    fn playback_rate_conversion_targets_the_requested_rate() {
        let mut output = Vec::new();
        resample_pcm16(&[0, 10_000], 24_000, 48_000, &mut output).unwrap();
        assert_eq!(output, [0, 5_000, 10_000, 10_000]);
        assert!(resample_pcm16(&[1], 24_000, 0, &mut output).is_err());
    }

    #[test]
    fn rejects_unbounded_chunks() {
        assert!(AudioChunk::new(vec![0; 48_001], AUDIO_SAMPLE_RATE).is_err());
        assert!(AudioChunk::new(vec![0], 0).is_err());
    }
}
