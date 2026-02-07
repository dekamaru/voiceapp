use std::collections::BTreeMap;
use std::sync::Mutex;
use opus::Channels;
use crate::error::SdkError;
use crate::voice::opus_consts::{OPUS_FRAME_SIZE, OPUS_SAMPLE_RATE};
pub(crate) use crate::voice::models::VoiceData;

const BUFFER_START_THRESHOLD: usize = 2;
const BUFFER_MAX_PACKETS: usize = 50;

struct DecoderInner {
    opus_decoder: opus::Decoder,
    jitter_buffer: BTreeMap<u32, Vec<u8>>,
    next_sequence: Option<u32>,
    buffering: bool,
}

/// SAFETY: `opus::Decoder` contains raw pointers that are not `Send` by default,
/// but the underlying libopus state is only accessed through our `Mutex`, ensuring
/// single-threaded access at any given time.
unsafe impl Send for DecoderInner {}

/// Opus audio decoder with jitter buffer
pub struct Decoder {
    inner: Mutex<DecoderInner>,
}

impl Decoder {
    /// Create a new voice decoder
    pub fn new() -> Result<Self, SdkError> {
        let opus_decoder = opus::Decoder::new(OPUS_SAMPLE_RATE, Channels::Mono)
            .map_err(|e| SdkError::DecoderError(e.to_string()))?;

        Ok(Decoder {
            inner: Mutex::new(DecoderInner {
                opus_decoder,
                jitter_buffer: BTreeMap::new(),
                next_sequence: None,
                buffering: true,
            }),
        })
    }

    pub(crate) fn consume_voice_data(&self, packet: VoiceData) -> Result<(), SdkError> {
        let mut inner = self.inner.lock().map_err(|_| SdkError::LockError)?;

        // Drop packets that arrived too late
        if let Some(next_seq) = inner.next_sequence {
            if packet.sequence < next_seq {
                return Ok(());
            }
        }

        inner.jitter_buffer.insert(packet.sequence, packet.opus_frame);

        // Cap buffer size by removing oldest packets
        while inner.jitter_buffer.len() > BUFFER_MAX_PACKETS {
            inner.jitter_buffer.pop_first();
        }

        Ok(())
    }

    pub fn get_decoded_audio(&self) -> Result<Vec<f32>, SdkError> {
        let mut inner = self.inner.lock().map_err(|_| SdkError::LockError)?;
        let silence = || vec![0.0f32; OPUS_FRAME_SIZE as usize];

        if inner.buffering {
            if inner.jitter_buffer.len() < BUFFER_START_THRESHOLD {
                return Ok(silence());
            }
            // Start playback from the earliest packet
            inner.next_sequence = inner.jitter_buffer.keys().next().copied();
            inner.buffering = false;
        }

        let seq = match inner.next_sequence {
            Some(s) => s,
            None => return Ok(silence()),
        };

        let output = if let Some(opus_frame) = inner.jitter_buffer.remove(&seq) {
            let mut pcm = vec![0.0f32; OPUS_FRAME_SIZE as usize];
            inner.opus_decoder
                .decode_float(&opus_frame, &mut pcm, false)
                .map_err(|e| SdkError::DecoderError(e.to_string()))?;
            pcm
        } else {
            // Packet missing — output silence
            silence()
        };

        inner.next_sequence = Some(seq + 1);
        Ok(output)
    }
}
