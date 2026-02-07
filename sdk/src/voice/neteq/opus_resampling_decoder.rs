use neteq::codec::{AudioDecoder, OpusDecoder};
use crate::error::SdkError;
use crate::voice::opus_consts::OPUS_SAMPLE_RATE;

/// Custom decoder that wraps Opus decoding
pub(crate) struct OpusResamplingDecoder {
    opus_decoder: OpusDecoder,
}

impl OpusResamplingDecoder {
    pub fn new(
        sample_rate: u32,
        channels: u8,
    ) -> Result<Self, SdkError> {
        let opus_decoder = OpusDecoder::new(sample_rate, channels)
            .map_err(|e| SdkError::DecoderError(e.to_string()))?;

        Ok(Self { opus_decoder })
    }
}

impl AudioDecoder for OpusResamplingDecoder {
    fn sample_rate(&self) -> u32 { OPUS_SAMPLE_RATE }

    fn channels(&self) -> u8 { 1 }

    fn decode(&mut self, encoded: &[u8]) -> neteq::Result<Vec<f32>> {
        self.opus_decoder.decode(encoded)
    }
}

// SAFETY: OpusResamplingDecoder is only accessed through a Mutex,
// ensuring exclusive access. Internal types are Send-safe.
unsafe impl Send for OpusResamplingDecoder {}
