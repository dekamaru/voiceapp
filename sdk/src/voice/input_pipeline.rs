use std::sync::atomic::AtomicU8;
use std::sync::Arc;
use async_channel::{Receiver, Sender};
use tracing::{error, info};
use voiceapp_protocol::Packet;
use crate::error::SdkError;
use crate::voice::encoder::Encoder;
use crate::voice::opus_consts::OPUS_FRAME_SIZE;

/// Voice input pipeline: buffers and encodes audio to Opus
pub(crate) struct InputPipeline;

impl InputPipeline {
    /// Create a new VoiceInputPipeline with external channels
    pub fn new(
        voice_input_rx: Receiver<Vec<f32>>,
        udp_send_tx: Sender<Vec<u8>>,
        loss_percent_source: Option<Arc<AtomicU8>>,
    ) -> Result<Self, SdkError> {
        let mut encoder = Encoder::new()?;

        if let Some(source) = loss_percent_source {
            encoder.set_loss_percent_source(source);
        }

        // Spawn the pipeline processing task
        tokio::spawn(Self::pipeline_task(encoder, voice_input_rx, udp_send_tx));

        Ok(InputPipeline {})
    }

    /// Encode frames from buffer and send to UDP
    async fn encode_and_send(
        encoder: &mut Encoder,
        encode_buffer: &mut Vec<f32>,
        udp_send_tx: &Sender<Vec<u8>>,
    ) -> bool {
        while encode_buffer.len() >= OPUS_FRAME_SIZE as usize {
            let frame: Vec<f32> = encode_buffer.drain(0..OPUS_FRAME_SIZE as usize).collect();

            match encoder.encode(&frame) {
                Ok(voice_data) => {
                    // Encode VoiceData to Packet and send to UDP
                    let packet = Packet::VoiceData {
                        user_id: voice_data.user_id,
                        sequence: voice_data.sequence,
                        timestamp: voice_data.timestamp,
                        data: voice_data.opus_frame,
                    };

                    if udp_send_tx.send(packet.encode()).await.is_err() {
                        error!("UDP send channel closed, stopping pipeline");
                        return false;
                    }
                }
                Err(e) => {
                    error!("Encoding error: {}", e);
                    return false;
                }
            }
        }
        true
    }

    /// Internal pipeline task: processes audio from input_rx and sends encoded data to UDP
    async fn pipeline_task(
        mut encoder: Encoder,
        input_rx: Receiver<Vec<f32>>,
        udp_send_tx: Sender<Vec<u8>>,
    ) {
        let mut encode_buffer = Vec::with_capacity(OPUS_FRAME_SIZE as usize * 2);

        while let Ok(frame) = input_rx.recv().await {
            encode_buffer.extend_from_slice(&frame);
            if !Self::encode_and_send(&mut encoder, &mut encode_buffer, &udp_send_tx).await {
                return;
            }
        }

        info!("Voice input pipeline stopped");
    }
}
