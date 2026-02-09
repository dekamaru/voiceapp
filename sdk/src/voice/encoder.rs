use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;
use opus::{Bitrate, Channels};
use crate::error::SdkError;
use crate::voice::opus_consts::{OPUS_ENCODING_BITRATE, OPUS_FRAME_SIZE, OPUS_SAMPLE_RATE, LOSS_REPORT_INTERVAL};
use crate::voice::models::VoiceData;

/// Manages Opus encoding of voice packets
pub(crate) struct Encoder {
    encoder: opus::Encoder,
    sequence: u32,
    timestamp: u32,
    loss_percent_source: Option<Arc<AtomicU8>>,
    last_applied_loss: u8,
    frames_since_loss_update: u32,
}

impl Encoder {
    pub fn new() -> Result<Self, SdkError> {
        let mut encoder = opus::Encoder::new(OPUS_SAMPLE_RATE, Channels::Mono, opus::Application::Voip)
            .map_err(|e| SdkError::EncoderError(format!("opus error: {}", e)))?;

        encoder
            .set_bitrate(Bitrate::Bits(OPUS_ENCODING_BITRATE))
            .map_err(|e| SdkError::EncoderError(e.to_string()))?;

        encoder
            .set_inband_fec(true)
            .map_err(|e| SdkError::EncoderError(e.to_string()))?;

        encoder
            .set_packet_loss_perc(0)
            .map_err(|e| SdkError::EncoderError(e.to_string()))?;

        Ok(Encoder {
            encoder,
            sequence: 0,
            timestamp: 0,
            loss_percent_source: None,
            last_applied_loss: 0,
            frames_since_loss_update: 0,
        })
    }

    /// Set the source for loss percentage feedback from the decoder side
    pub fn set_loss_percent_source(&mut self, source: Arc<AtomicU8>) {
        self.loss_percent_source = Some(source);
    }

    /// Encode audio samples to Opus format
    pub fn encode(&mut self, samples: &[f32]) -> Result<VoiceData, SdkError> {
        if samples.len() > OPUS_FRAME_SIZE as usize {
            return Err(SdkError::InvalidInput(
                format!("samples ({}) exceed frame size ({})", samples.len(), OPUS_FRAME_SIZE)
            ));
        }

        // Periodically update encoder's packet loss percentage from decoder feedback
        self.frames_since_loss_update += 1;
        if self.frames_since_loss_update >= LOSS_REPORT_INTERVAL {
            self.frames_since_loss_update = 0;
            if let Some(ref source) = self.loss_percent_source {
                let loss = source.load(Ordering::Relaxed);
                if loss != self.last_applied_loss {
                    self.last_applied_loss = loss;
                    let _ = self.encoder.set_packet_loss_perc(loss as i32);
                }
            }
        }

        // Pad with zeros to reach frame size
        let mut padded_samples = samples.to_vec();
        while padded_samples.len() < OPUS_FRAME_SIZE as usize {
            padded_samples.push(0.0);
        }

        let mut opus_frame = vec![0u8; 4000]; // Max Opus frame size
        let encoded_size = self
            .encoder
            .encode_float(&padded_samples, &mut opus_frame)
            .map_err(|e| SdkError::EncoderError(format!("Failed to encode Opus frame: {:?}", e)))?;
        opus_frame.truncate(encoded_size);

        let packet = VoiceData {
            sequence: self.sequence,
            user_id: 0,
            timestamp: self.timestamp,
            opus_frame,
        };

        self.sequence = self.sequence.wrapping_add(1);
        self.timestamp = self.timestamp.wrapping_add(OPUS_FRAME_SIZE);

        Ok(packet)
    }
}
