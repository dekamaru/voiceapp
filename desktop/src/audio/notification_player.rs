use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::io::Cursor;
use std::time::Instant;
use tracing::{error, info, warn};
use crate::audio::adjust_volume;
use crate::audio::audio_source::AudioSource;

/// Stores a preloaded notification sound
struct NotificationSound {
    samples: Vec<f32>,  // Mono f32 samples
}

/// Current notification being played
struct CurrentNotification {
    samples: Vec<f32>,
    position: usize,
}

/// Internal playback state (protected by mutex)
struct PlaybackState {
    current: Option<CurrentNotification>,       // Currently playing sound
}

/// Plays notification sounds through a dedicated output stream
/// Uses "last wins" behavior: calling play() cancels current sound and starts new one
pub struct NotificationPlayer {
    sounds: HashMap<String, NotificationSound>,  // Preloaded WAVs
    state: Arc<Mutex<PlaybackState>>,           // Current playback position
    chunk_size: usize,                          // Samples per get_audio() call
}

impl NotificationPlayer {
    /// Create a new notification player with given target sample rate
    /// Loads all WAV files embedded at compile time
    pub fn new(target_sample_rate: u32) -> Self {
        let chunk_size = (target_sample_rate as f32 * 0.01) as usize; // 10ms chunks

        // Define embedded sound files (compile-time inclusion)
        // Add your WAV files to frontend/resources/sounds/ directory
        let embedded_sounds: Vec<(&str, &[u8])> = vec![
            ("join_voice", include_bytes!("../../resources/sounds/join_voice.wav")),
            ("leave_voice", include_bytes!("../../resources/sounds/leave_voice.wav")),
            ("mute", include_bytes!("../../resources/sounds/mute.wav")),
            ("unmute", include_bytes!("../../resources/sounds/unmute.wav")),
        ];

        let mut sounds = HashMap::new();

        let start = Instant::now();
        for (name, wav_bytes) in embedded_sounds {
            match Self::load_wav(wav_bytes) {
                Ok(samples) => {
                    sounds.insert(name.to_string(), NotificationSound { samples });
                }
                Err(e) => {
                    error!("Failed to load notification sound '{}': {}", name, e);
                }
            }
        }
        let elapsed_ms = start.elapsed().as_millis();

        if !sounds.is_empty() {
            info!("Loaded {} notification sounds in {} ms", sounds.len(), elapsed_ms);
        }

        Self {
            sounds,
            state: Arc::new(Mutex::new(PlaybackState {
                current: None,
            })),
            chunk_size,
        }
    }

    /// Load WAV from bytes
    fn load_wav(wav_bytes: &[u8]) -> Result<Vec<f32>, Box<dyn std::error::Error>> {
        // Decode WAV file
        let cursor = Cursor::new(wav_bytes);
        let mut reader = hound::WavReader::new(cursor)?;

        let spec = reader.spec();

        // Read all samples and convert to mono f32
        let samples: Vec<f32> = match spec.sample_format {
            hound::SampleFormat::Int => {
                match spec.bits_per_sample {
                    16 => {
                        reader.samples::<i16>()
                            .map(|s| s.unwrap() as f32 / i16::MAX as f32)
                            .collect()
                    }
                    24 => {
                        reader.samples::<i32>()
                            .map(|s| s.unwrap() as f32 / 8388608.0)  // 2^23
                            .collect()
                    }
                    32 => {
                        reader.samples::<i32>()
                            .map(|s| s.unwrap() as f32 / i32::MAX as f32)
                            .collect()
                    }
                    _ => return Err(format!("Unsupported bit depth: {}", spec.bits_per_sample).into()),
                }
            }
            hound::SampleFormat::Float => {
                reader.samples::<f32>()
                    .map(|s| s.unwrap())
                    .collect()
            }
        };

        // Convert stereo to mono if needed
        let mono_samples: Vec<f32> = if spec.channels == 1 {
            samples
        } else if spec.channels == 2 {
            samples.chunks_exact(2)
                .map(|chunk| (chunk[0] + chunk[1]) / 2.0)
                .collect()
        } else {
            return Err(format!("Unsupported channel count: {}", spec.channels).into());
        };

        Ok(mono_samples)
    }

    /// Play a notification sound (cancels any currently playing sound)
    /// If sound_id not found, logs warning and does nothing
    pub fn play(&self, sound_id: &str, volume: u8) {
        if let Some(sound) = self.sounds.get(sound_id) {
            let mut samples = sound.samples.clone();
            adjust_volume(&mut samples, volume as f32 / 100.0);

            let mut state = self.state.lock().unwrap();
            state.current = Some(CurrentNotification {
                samples,
                position: 0,
            });
        } else {
            warn!("Notification sound '{}' not found", sound_id);
        }
    }
}

impl AudioSource for NotificationPlayer {
    fn get_audio(&self) -> Result<Vec<f32>, Box<dyn std::error::Error>> {
        let mut state = self.state.lock().unwrap();

        if let Some(current) = &mut state.current {
            let remaining = current.samples.len() - current.position;
            if remaining > 0 {
                let to_copy = remaining.min(self.chunk_size);
                let chunk = current.samples[current.position..current.position + to_copy].to_vec();
                current.position += to_copy;

                // If finished, clear current
                if current.position >= current.samples.len() {
                    state.current = None;
                }

                return Ok(chunk);
            }
        }

        // No notification playing - return silence
        Ok(vec![0.0; self.chunk_size])
    }
}
