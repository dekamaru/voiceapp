use cpal::Stream;
use std::sync::{Arc};
use std::sync::atomic::{AtomicBool, Ordering};
use arc_swap::ArcSwap;
use tokio::task::JoinHandle;
use tracing::{debug, error, info};
use voiceapp_sdk::Client;

use crate::audio::audio_source::{VoiceDecoderSource, VolumeAdjustedSource};
use crate::audio::input::create_input_stream;
use crate::audio::notification_player::NotificationPlayer;
use crate::audio::output::{create_output_stream};
use crate::audio::{adjust_volume, calculate_dbfs};
use crate::config::AppConfig;

/// Audio manager that handles recording and playback lifecycle
pub struct AudioManager {
    app_config: Arc<ArcSwap<AppConfig>>,
    voice_client: Arc<Client>,
    input_stream: Option<Stream>,
    input_receiver_task: Option<JoinHandle<()>>,
    output_streams: std::collections::HashMap<u64, Stream>,
    is_input_muted: Arc<AtomicBool>,
    notification_player: Option<Arc<NotificationPlayer>>,
    notification_stream: Option<Stream>,
}

impl AudioManager {
    /// Create a new AudioManager with UDP send channel and decoder manager
    pub fn new(app_config: Arc<ArcSwap<AppConfig>>, voice_client: Arc<Client>) -> Self {
        Self {
            app_config,
            voice_client,
            input_stream: None,
            input_receiver_task: None,
            output_streams: std::collections::HashMap::new(),
            is_input_muted: Arc::new(AtomicBool::new(false)),
            notification_player: None,
            notification_stream: None,
        }
    }

    /// Start recording: create audio stream, pipeline, and forward frames
    pub fn start_recording(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        let config = self.app_config.load();

        info!("Starting audio recording, config {:?}", config.audio.input_device);

        // Create the input stream and get actual sample rate
        let (stream, mut receiver) = create_input_stream(config.audio.input_device.clone())?;
        let voice_input_tx = self.voice_client.get_voice_input_sender(config.audio.input_device.sample_rate)?;
        let is_muted = Arc::clone(&self.is_input_muted);
        let app_config = Arc::clone(&self.app_config);

        // Spawn task to read from CPAL receiver and forward to voice input
        let task = tokio::spawn(async move {
            while let Some(mut frame) = receiver.recv().await {
                // Skip sending if muted (lock-free check)
                if !is_muted.load(Ordering::Relaxed) {
                    // Load current config to get latest volume and sensitivity settings
                    let config = app_config.load();
                    let input_volume = config.audio.input_device.volume as f32 / 100.0;
                    let input_sensitivity = config.audio.input_sensitivity as f32 / 100.0;

                    // Apply volume adjustment
                    adjust_volume(&mut frame, input_volume);

                    let dbfs = calculate_dbfs(&frame);
                    if dbfs >= input_sensitivity {
                        if let Err(e) = voice_input_tx.send(frame).await {
                            error!("Failed to send audio frame to pipeline: {}", e);
                            break;
                        }
                    }
                }
            }
            info!("Audio recording thread stopped");
        });

        // Store the stream and tasks
        self.input_stream = Some(stream);
        self.input_receiver_task = Some(task);

        info!("Audio recording started");
        Ok(())
    }

    pub fn test_input_device(&self) -> Result<(), Box<dyn std::error::Error>> {
        let config = self.app_config.load();
        create_input_stream(config.audio.input_device.clone()).map(|_| {})
    }

    /// Stop recording: close stream and stop sending voice data
    pub fn stop_recording(&mut self) {
        info!("Stopping audio recording");

        // Drop the input stream (this stops the stream and closes the receiver)
        self.input_stream = None;

        // Abort the input receiver task
        if let Some(task) = self.input_receiver_task.take() {
            task.abort();
        }

        info!("Audio recording stopped");
    }

    /// Create an output stream for a specific user
    pub fn create_output_stream_for_user(&mut self, user_id: u64) -> Result<(), Box<dyn std::error::Error>> {
        let config = self.app_config.load();

        info!("Creating output stream for user {}, config {:?}", user_id, config.audio.output_device);

        let decoder = self.voice_client.get_or_create_voice_output(user_id, config.audio.output_device.sample_rate)?;

        // Wrap decoder in AudioSource trait adapter
        let decoder_source = Arc::new(VoiceDecoderSource::new(decoder));

        // Wrap with volume adjustment that reads from config dynamically
        let audio_source = Arc::new(VolumeAdjustedSource::new(
            decoder_source,
            Arc::clone(&self.app_config),
            user_id
        ));

        let output_handle = create_output_stream(config.audio.output_device.clone(), audio_source)?;

        // Store the output handle
        self.output_streams.insert(user_id, output_handle);

        info!("Created output stream for user {}", user_id);

        Ok(())
    }

    /// Remove output stream for a specific user
    pub fn remove_output_stream_for_user(&mut self, user_id: u64) {
        info!("Removing output stream for user {}", user_id);

        if self.output_streams.remove(&user_id).is_some() {
            info!("Removed output stream for user {}", user_id);
        }

        if self.voice_client.remove_voice_output_for(user_id).is_ok() {
            info!("Removed voice decoder for user {}", user_id);
        }
    }

    pub fn remove_all_output_streams(&mut self) {
        self.output_streams.clear();
        let _ = self.voice_client.remove_all_voice_outputs();
        info!("Destroyed all output streams");
    }

    /// Initialize (or reinitialize) notification player with current output device sample rate
    /// Can be called multiple times to recreate the player when output device changes
    pub fn init_notification_player(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        let config = self.app_config.load();
        let sample_rate = config.audio.output_device.sample_rate;

        // Create new notification player
        let notification_player = Arc::new(NotificationPlayer::new(sample_rate));

        // Create dedicated output stream for notifications
        let notification_stream = create_output_stream(
            config.audio.output_device.clone(),
            notification_player.clone()
        )?;

        // Replace existing player and stream (if any)
        self.notification_player = Some(notification_player);
        self.notification_stream = Some(notification_stream);

        info!("Notification player initialized");
        Ok(())
    }

    /// Play a notification sound (if notification player is initialized)
    pub fn play_notification(&self, sound_id: &str) {
        if let Some(player) = &self.notification_player {
            let config = self.app_config.load();
            let master_volume = config.audio.output_device.volume as f32 / 100.0;
            let notification_volume = config.audio.notification_volume as f32 / 100.0;
            let effective_volume = (master_volume * notification_volume * 100.0) as u8;
            player.play(sound_id, effective_volume);
        } else {
            error!("Trying to play notification {} while notification player is not initialized", sound_id);
        }
    }

    pub fn mute_input(&self) {
        self.is_input_muted.store(true, Ordering::Relaxed);
        info!("Input muted");
    }

    pub fn unmute_input(&self) {
        self.is_input_muted.store(false, Ordering::Relaxed);
        info!("Input unmuted");
    }
}
