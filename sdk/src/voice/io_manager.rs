use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::Arc;
use async_channel::{unbounded, Receiver, Sender};
use dashmap::DashMap;
use tracing::{error, info};
use voiceapp_protocol::Packet;
use crate::error::SdkError;
use crate::voice::input_pipeline::InputPipeline;
use crate::voice::decoder::VoiceData;
use crate::voice::decoder::Decoder;

/// Manages voice input and output with dynamic sample rate configuration
pub(crate) struct InputOutputManager {
    send_tx: Sender<Vec<u8>>,
    input_pipeline: Option<InputPipeline>,
    output_decoders: Arc<DashMap<u64, Arc<Decoder>>>,
    aggregated_loss: Arc<AtomicU8>,
}

impl InputOutputManager {
    pub fn new(send_tx: Sender<Vec<u8>>, receive_tx: Receiver<Packet>) -> Self {
        let output_decoders = Arc::new(DashMap::new());
        let aggregated_loss = Arc::new(AtomicU8::new(0));

        // Spawn async task to process incoming voice packets
        tokio::spawn(Self::process_incoming_packets(receive_tx, Arc::clone(&output_decoders)));

        // Spawn background task to aggregate loss from all decoders
        tokio::spawn(Self::aggregate_loss_task(
            Arc::clone(&output_decoders),
            Arc::clone(&aggregated_loss),
        ));

        InputOutputManager {
            send_tx,
            input_pipeline: None,
            output_decoders,
            aggregated_loss,
        }
    }

    /// Get the voice input sender for external audio sources
    /// External sources can change, but they all write to the same stream
    pub fn get_voice_input_sender(&mut self) -> Result<Sender<Vec<f32>>, SdkError> {
        // Drop the old pipeline
        self.input_pipeline = None;

        // Create a new channel for the new pipeline
        let (new_tx, new_rx) = unbounded();

        let pipeline = InputPipeline::new(
            new_rx,
            self.send_tx.clone(),
            Some(Arc::clone(&self.aggregated_loss)),
        )?;

        self.input_pipeline = Some(pipeline);

        info!("Voice input pipeline initialized");

        Ok(new_tx)
    }

    /// Get or create a voice output decoder for a specific user
    pub fn get_or_create_voice_output(&mut self, user_id: u64) -> Result<Arc<Decoder>, SdkError> {
        if let Some(entry) = self.output_decoders.get(&user_id) {
            return Ok(Arc::clone(entry.value()));
        }

        let decoder = Arc::new(Decoder::new()?);
        self.output_decoders.insert(user_id, Arc::clone(&decoder));

        info!("Created voice decoder for user {}", user_id);

        Ok(decoder)
    }

    pub fn remove_voice_output_for(&mut self, user_id: u64) {
        self.output_decoders.remove(&user_id);
    }

    pub fn remove_all_voice_outputs(&mut self) {
        self.output_decoders.clear();
    }

    /// Background task that aggregates loss percentages from all decoders
    async fn aggregate_loss_task(
        decoders: Arc<DashMap<u64, Arc<Decoder>>>,
        aggregated_loss: Arc<AtomicU8>,
    ) {
        let mut interval = tokio::time::interval(tokio::time::Duration::from_secs(1));
        loop {
            interval.tick().await;

            let max_loss = decoders.iter().fold(0u8, |max, entry| {
                let loss = entry.value().loss_percent_handle().load(Ordering::Relaxed);
                max.max(loss)
            });

            aggregated_loss.store(max_loss, Ordering::Relaxed);
        }
    }

    /// Background task that processes incoming voice packets
    /// Runs until receive_tx is closed
    async fn process_incoming_packets(
        receive_rx: Receiver<Packet>,
        output_decoders: Arc<DashMap<u64, Arc<Decoder>>>,
    ) {
        info!("Incoming voice packets processor started");
        loop {
            match receive_rx.recv().await {
                Ok(packet) => {
                    // Only process VoiceData packets
                    if let Packet::VoiceData { user_id, sequence, timestamp, data } = packet {
                        // Create VoiceData struct for decoder
                        let voice_data = VoiceData {
                            sequence,
                            timestamp,
                            user_id,
                            opus_frame: data,
                        };

                        // Look up decoder for this user
                        if let Some(entry) = output_decoders.get(&user_id) {
                            let decoder = entry.value();
                            // Insert packet into the decoder's jitter buffer
                            if let Err(e) = decoder.consume_voice_data(voice_data) {
                                error!("Failed to insert packet for user {}: {}", user_id, e);
                            }
                        }
                    }
                }
                Err(e) => {
                    error!("Voice packet processor stopped due to error {}", e);
                    break;
                }
            }
        }

        info!("Incoming voice packets processor stopped");
    }
}
