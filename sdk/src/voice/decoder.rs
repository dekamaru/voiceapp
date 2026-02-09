use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use opus::Channels;
use tracing::debug;
use crate::error::SdkError;
use crate::voice::opus_consts::{
    OPUS_FRAME_LENGTH_MS, OPUS_FRAME_SIZE, OPUS_SAMPLE_RATE,
    JITTER_BUFFER_MIN_PACKETS, JITTER_BUFFER_MAX_PACKETS, JITTER_BUFFER_HARD_CAP,
    JITTER_EMA_ALPHA, JITTER_TARGET_MULTIPLIER, LOSS_REPORT_INTERVAL,
};
pub(crate) use crate::voice::models::VoiceData;

struct JitterStats {
    jitter_ema_ms: f64,
    last_arrival: Option<Instant>,
    last_timestamp: Option<u32>,
    target_depth: usize,
    packets_expected: u32,
    packets_received: u32,
    report_counter: u32,
}

impl JitterStats {
    fn new() -> Self {
        JitterStats {
            jitter_ema_ms: 0.0,
            last_arrival: None,
            last_timestamp: None,
            target_depth: JITTER_BUFFER_MIN_PACKETS,
            packets_expected: 0,
            packets_received: 0,
            report_counter: 0,
        }
    }
}

struct DecoderInner {
    opus_decoder: opus::Decoder,
    jitter_buffer: BTreeMap<u32, Vec<u8>>,
    next_sequence: Option<u32>,
    buffering: bool,
    stats: JitterStats,
}

/// SAFETY: `opus::Decoder` contains raw pointers that are not `Send` by default,
/// but the underlying libopus state is only accessed through our `Mutex`, ensuring
/// single-threaded access at any given time.
unsafe impl Send for DecoderInner {}

/// Opus audio decoder with adaptive jitter buffer and FEC support
pub struct Decoder {
    inner: Mutex<DecoderInner>,
    loss_percent: Arc<AtomicU8>,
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
                stats: JitterStats::new(),
            }),
            loss_percent: Arc::new(AtomicU8::new(0)),
        })
    }

    /// Returns a handle to the shared loss percentage atomic.
    /// Can be read without locking the decoder.
    pub fn loss_percent_handle(&self) -> Arc<AtomicU8> {
        Arc::clone(&self.loss_percent)
    }

    pub(crate) fn consume_voice_data(&self, packet: VoiceData) -> Result<(), SdkError> {
        let mut inner = self.inner.lock().map_err(|_| SdkError::LockError)?;

        // Drop packets that arrived too late
        if let Some(next_seq) = inner.next_sequence {
            if packet.sequence < next_seq {
                return Ok(());
            }
        }

        // Update jitter statistics
        let now = Instant::now();
        if let (Some(last_arrival), Some(last_ts)) = (inner.stats.last_arrival, inner.stats.last_timestamp) {
            let wall_delta_ms = now.duration_since(last_arrival).as_secs_f64() * 1000.0;
            let expected_delta_ms = (packet.timestamp.wrapping_sub(last_ts) as f64)
                / (OPUS_SAMPLE_RATE as f64 / 1000.0);
            let jitter_sample = (wall_delta_ms - expected_delta_ms).abs();

            inner.stats.jitter_ema_ms = inner.stats.jitter_ema_ms * (1.0 - JITTER_EMA_ALPHA)
                + jitter_sample * JITTER_EMA_ALPHA;

            // Convert jitter from ms to packets
            let jitter_packets = inner.stats.jitter_ema_ms / OPUS_FRAME_LENGTH_MS as f64;
            let new_target = (jitter_packets * JITTER_TARGET_MULTIPLIER).ceil() as usize;
            let new_target = new_target.clamp(JITTER_BUFFER_MIN_PACKETS, JITTER_BUFFER_MAX_PACKETS);

            // Grow immediately on jitter spike (shrink handled in report interval)
            if new_target > inner.stats.target_depth {
                inner.stats.target_depth = new_target;
            }
        }
        inner.stats.last_arrival = Some(now);
        inner.stats.last_timestamp = Some(packet.timestamp);
        inner.stats.packets_received += 1;

        inner.jitter_buffer.insert(packet.sequence, packet.opus_frame);

        // Cap buffer size by removing oldest packets
        while inner.jitter_buffer.len() > JITTER_BUFFER_HARD_CAP {
            inner.jitter_buffer.pop_first();
        }

        Ok(())
    }

    pub fn get_decoded_audio(&self) -> Result<Vec<f32>, SdkError> {
        let mut inner = self.inner.lock().map_err(|_| SdkError::LockError)?;
        let frame_size = OPUS_FRAME_SIZE as usize;
        let silence = || vec![0.0f32; frame_size];

        // Buffering phase: wait for target_depth packets
        if inner.buffering {
            if inner.jitter_buffer.len() < inner.stats.target_depth {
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

        // Track expected packets for loss estimation
        inner.stats.packets_expected += 1;

        let mut pcm = vec![0.0f32; frame_size];

        if let Some(opus_frame) = inner.jitter_buffer.remove(&seq) {
            // Normal decode
            inner.opus_decoder
                .decode_float(&opus_frame, &mut pcm, false)
                .map_err(|e| SdkError::DecoderError(e.to_string()))?;
        } else {
            // Packet missing — try FEC or PLC
            let next_seq = seq.wrapping_add(1);
            let next_frame_clone = inner.jitter_buffer.get(&next_seq).cloned();
            if let Some(next_frame) = next_frame_clone {
                // FEC: decode the lost frame's data from the next packet
                inner.opus_decoder
                    .decode_float(&next_frame, &mut pcm, true)
                    .map_err(|e| SdkError::DecoderError(e.to_string()))?;
                // next_frame stays in buffer for normal decode on next call
            } else {
                // PLC: let Opus generate concealment audio
                inner.opus_decoder
                    .decode_float(&[], &mut pcm, false)
                    .map_err(|e| SdkError::DecoderError(e.to_string()))?;
            }
        }

        inner.next_sequence = Some(seq.wrapping_add(1));

        // Periodic loss reporting and slow depth shrink
        inner.stats.report_counter += 1;
        if inner.stats.report_counter >= LOSS_REPORT_INTERVAL {
            let expected = inner.stats.packets_expected;
            let received = inner.stats.packets_received;
            let loss_pct = if expected > 0 {
                ((expected.saturating_sub(received)) as f64 / expected as f64 * 100.0) as u8
            } else {
                0
            };

            self.loss_percent.store(loss_pct, Ordering::Relaxed);

            debug!(
                loss_pct,
                target_depth = inner.stats.target_depth,
                jitter_ema_ms = format!("{:.2}", inner.stats.jitter_ema_ms),
                "jitter buffer stats"
            );

            // Slowly shrink target_depth toward MIN
            if inner.stats.target_depth > JITTER_BUFFER_MIN_PACKETS {
                inner.stats.target_depth -= 1;
            }

            inner.stats.packets_expected = 0;
            inner.stats.packets_received = 0;
            inner.stats.report_counter = 0;
        }

        Ok(pcm)
    }
}
