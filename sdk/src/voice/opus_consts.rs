pub const OPUS_SAMPLE_RATE: u32 = 48000;
pub const OPUS_FRAME_LENGTH_MS: u32 = 20;
pub const OPUS_FRAME_SIZE: u32 = OPUS_SAMPLE_RATE / 1000 * OPUS_FRAME_LENGTH_MS;
pub const OPUS_ENCODING_BITRATE: i32 = 96000; // 96 kbps

// Adaptive jitter buffer constants
pub const JITTER_BUFFER_MIN_PACKETS: usize = 2; // minimum depth; 1+ needed for FEC lookahead
pub const JITTER_BUFFER_MAX_PACKETS: usize = 10; // 200ms max adaptive depth
pub const JITTER_BUFFER_HARD_CAP: usize = 50; // memory safety cap
pub const JITTER_EMA_ALPHA: f64 = 0.05; // smoothing factor for jitter EMA
pub const JITTER_TARGET_MULTIPLIER: f64 = 2.5; // jitter-to-depth multiplier
pub const LOSS_REPORT_INTERVAL: u32 = 50; // ~1s at 20ms frames
