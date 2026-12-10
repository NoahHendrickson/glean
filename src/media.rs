//! Shared types for encoded media flowing from the encoders into the replay
//! ring and out to the muxer.

use std::sync::Arc;

/// Timestamps are in 100-nanosecond units ("HNS"). This is the unit of
/// Windows' QPC-derived timestamps on both Windows.Graphics.Capture frames
/// and WASAPI buffers, so every stream shares one clock.
pub const HNS_PER_SECOND: i64 = 10_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum StreamId {
    Video,
    /// Audio track index: 0 = full mix, 1 = game only, 2 = mic only.
    Audio(u8),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VideoCodec {
    Hevc,
    Av1,
    H264,
}

impl VideoCodec {
    /// The name shown to the user, e.g. in the overlay's capture label.
    pub fn label(self) -> &'static str {
        match self {
            VideoCodec::Hevc => "HEVC",
            VideoCodec::Av1 => "AV1",
            VideoCodec::H264 => "H.264",
        }
    }
}

/// One encoded access unit (video) or audio frame.
#[derive(Clone, Debug)]
pub struct Packet {
    pub stream: StreamId,
    /// Presentation time, HNS.
    pub pts: i64,
    /// Duration, HNS. For video this is the nominal frame duration.
    pub duration: i64,
    /// Video: random access point (IDR / key frame). Audio: always true.
    pub keyframe: bool,
    /// Video: as produced by NVENC. HEVC: one access unit as an Annex B
    /// byte stream (start codes). AV1: one temporal unit of low-overhead
    /// OBUs (one shown frame), temporal delimiter included.
    /// Audio: one raw AAC frame (no ADTS header).
    /// Shared so that taking a clip snapshot never copies payloads.
    pub data: Arc<[u8]>,
}

impl Packet {
    pub fn size(&self) -> usize {
        self.data.len()
    }
}

#[derive(Clone, Debug)]
pub struct VideoParams {
    pub codec: VideoCodec,
    pub width: u32,
    pub height: u32,
    /// Nominal frame rate, used for metadata only; timing comes from pts.
    pub fps: u32,
}

#[derive(Clone, Debug)]
pub struct AudioParams {
    pub sample_rate: u32,
    pub channels: u16,
    /// Human-readable track name written into the file ("Game", "Mic", ...).
    pub name: String,
}
