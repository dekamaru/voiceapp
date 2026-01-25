use neteq::{AudioPacket, NetEq, NetEqConfig, RtpHeader};
use neteq::codec::OpusDecoder;
use std::sync::Mutex;
use crate::error::SdkError;
use crate::voice::opus_consts::{OPUS_CHANNELS, OPUS_DECODER_PACKET_ID, OPUS_SAMPLE_RATE, OPUS_FRAME_LENGTH_MS};
pub(crate) use crate::voice::models::VoiceData;
use crate::voice::resampler::AudioResampler;

/// NetEq outputs 10ms frames (480 samples at 48kHz)
const NETEQ_OUTPUT_FRAME_SIZE: u32 = OPUS_SAMPLE_RATE / 1000 * 10;

/// Opus audio decoder with jitter buffer
pub struct Decoder {
    neteq: Mutex<NetEq>,
    resampler: Mutex<Option<AudioResampler>>,
}

impl Decoder {
    /// Create a new voice decoder with the specified target sample rate
    pub fn new(target_sample_rate: u32) -> Result<Self, SdkError> {
        let neteq_config = NetEqConfig {
            sample_rate: OPUS_SAMPLE_RATE,
            channels: OPUS_CHANNELS,
            ..Default::default()
        };

        let mut neteq = NetEq::new(neteq_config)
            .map_err(|e| SdkError::DecoderError(e.to_string()))?;

        let opus_decoder = OpusDecoder::new(OPUS_SAMPLE_RATE, OPUS_CHANNELS)
            .map_err(|e| SdkError::DecoderError(e.to_string()))?;

        neteq.register_decoder(OPUS_DECODER_PACKET_ID, Box::new(opus_decoder));

        let resampler = if target_sample_rate != OPUS_SAMPLE_RATE {
            Some(AudioResampler::new(OPUS_SAMPLE_RATE, target_sample_rate, NETEQ_OUTPUT_FRAME_SIZE)?)
        } else {
            None
        };

        Ok(Decoder {
            neteq: Mutex::new(neteq),
            resampler: Mutex::new(resampler),
        })
    }

    pub(crate) fn consume_voice_data(&self, packet: VoiceData) -> Result<(), SdkError> {
        let mut neteq = self.neteq.lock().map_err(|_| SdkError::LockError)?;

        neteq
            .insert_packet(self.create_neteq_packet(packet))
            .map_err(|e| SdkError::DecoderError(e.to_string()))
    }

    pub fn get_decoded_audio(&self) -> Result<Vec<f32>, SdkError> {
        let mut neteq = self.neteq.lock().map_err(|_| SdkError::LockError)?;

        let samples = neteq
            .get_audio()
            .map(|frame| frame.samples)
            .map_err(|e| SdkError::DecoderError(e.to_string()))?;

        // Apply resampling if needed (when target sample rate differs from 48kHz)
        let mut resampler = self.resampler.lock().map_err(|_| SdkError::LockError)?;
        match resampler.as_mut() {
            Some(resampler) => resampler.resample(samples),
            None => Ok(samples),
        }
    }

    fn create_neteq_packet(&self, packet: VoiceData) -> AudioPacket {
        let decoder_header = RtpHeader::new(
            packet.sequence as u16,
            packet.timestamp,
            0,
            OPUS_DECODER_PACKET_ID,
            false,
        );

        AudioPacket::new(
            decoder_header,
            packet.opus_frame,
            OPUS_SAMPLE_RATE,
            OPUS_CHANNELS,
            OPUS_FRAME_LENGTH_MS,
        )
    }
}
