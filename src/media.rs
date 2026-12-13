//! Shared types for encoded media flowing from the encoders into the replay
//! ring and out to the muxer.

use std::ops::RangeInclusive;
use std::sync::Arc;

use serde::{Deserialize, Serialize};

/// Timestamps are in 100-nanosecond units ("HNS"). This is the unit of
/// Windows' QPC-derived timestamps on both Windows.Graphics.Capture frames
/// and WASAPI buffers, so every stream shares one clock.
pub const HNS_PER_SECOND: i64 = 10_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum StreamId {
    Video,
    /// An audio stream, by `AudioStream::index`.
    Audio(u8),
}

/// The audio streams the audio thread can produce. The clip layout's are
/// encoded all the time and go to the replay buffer; the recording
/// layout's go to a recording, and those only it uses are encoded only
/// while it runs. Each writer picks its own, in its layout's order.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum AudioStream {
    /// Everything the output plays (system loopback) plus the mic.
    Mix,
    /// The foreground game's process tree (process loopback, include mode).
    Game,
    /// The mic alone.
    Mic,
    /// Everything the output plays, without the mic (system loopback).
    PcSound,
    /// Everything except the game's process tree (process loopback,
    /// exclude mode).
    PcSounds,
}

impl AudioStream {
    pub const ALL: [AudioStream; 5] =
        [AudioStream::Mix, AudioStream::Game, AudioStream::Mic, AudioStream::PcSound, AudioStream::PcSounds];

    /// The `n` in `StreamId::Audio(n)`.
    pub fn index(self) -> u8 {
        match self {
            AudioStream::Mix => 0,
            AudioStream::Game => 1,
            AudioStream::Mic => 2,
            AudioStream::PcSound => 3,
            AudioStream::PcSounds => 4,
        }
    }

    pub fn id(self) -> StreamId {
        StreamId::Audio(self.index())
    }

    /// The track name written into the file. Clipster looks for "Mix" and,
    /// when it is there, plays only that track.
    pub fn name(self) -> &'static str {
        match self {
            AudioStream::Mix => "Mix",
            AudioStream::Game => "Game",
            AudioStream::Mic => "Mic",
            AudioStream::PcSound => "PC sound",
            AudioStream::PcSounds => "PC sounds",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum VideoCodec {
    Hevc,
    Av1,
    H264,
}

impl VideoCodec {
    /// The value `video.codec` takes in glean.toml.
    pub fn config_name(self) -> &'static str {
        match self {
            VideoCodec::Hevc => "hevc",
            VideoCodec::Av1 => "av1",
            VideoCodec::H264 => "h264",
        }
    }

    /// The name shown to the user, e.g. in the overlay's capture label.
    pub fn label(self) -> &'static str {
        match self {
            VideoCodec::Hevc => "HEVC",
            VideoCodec::Av1 => "AV1",
            VideoCodec::H264 => "H.264",
        }
    }

    /// NVENC's constant-quality scale (`video.quality`), finest first.
    /// H.264 shares HEVC's QP scale; settings refuse H.264, so its arms
    /// are never used and are spelled out only to keep the match complete.
    pub fn quality_range(self) -> RangeInclusive<u32> {
        match self {
            VideoCodec::Av1 => 1..=63,
            VideoCodec::Hevc | VideoCodec::H264 => 1..=51,
        }
    }

    /// The quality level used when `video.quality` is unset. Provisional,
    /// until a benchmark on real games settles it: on an RTX 5090, a
    /// full-screen moving zone plate at 1440p120 (harder than games; flat
    /// mode needs all of 300 Mbps for it) came to about 140 Mbps with
    /// either. The scales differ: HEVC 20 spends about what AV1 25 does.
    pub fn default_quality(self) -> u32 {
        match self {
            VideoCodec::Av1 => 25,
            VideoCodec::Hevc | VideoCodec::H264 => 20,
        }
    }

    /// A quality level moved from this codec's scale to `to`'s, rounded:
    /// stretched in proportion, which in the same measurement spends about
    /// the same bits (AV1 25 and HEVC 20). A level outside this codec's
    /// range (an unchecked one, while another mode is in use) is first
    /// taken as its nearest end.
    pub fn rescale_quality(self, level: u32, to: VideoCodec) -> u32 {
        let (from, to) = (self.quality_range(), to.quality_range());
        let (a, b) = (*from.end(), *to.end());
        ((level.clamp(*from.start(), a) * b + a / 2) / a).clamp(*to.start(), b)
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
    /// Video: one MP4 sample, converted from NVENC's output as it was
    /// encoded (`mux::SampleConverter`). HEVC: one access unit as 4-byte
    /// length-prefixed NAL units, without parameter sets (they are in
    /// `VideoParams::config`) or delimiters. AV1: one temporal unit (one
    /// shown frame) as sized OBUs, without the temporal delimiter.
    /// Audio: one raw AAC frame (no ADTS header).
    /// Either way a sample's size in the file is `data.len()`.
    /// Shared so that taking a clip snapshot never copies payloads.
    pub data: Arc<[u8]>,
}

impl Packet {
    pub fn size(&self) -> usize {
        self.data.len()
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VideoParams {
    pub codec: VideoCodec,
    pub width: u32,
    pub height: u32,
    /// Nominal frame rate, used for metadata only; timing comes from pts.
    pub fps: u32,
    /// What the sample entry needs, from the stream's first key frame.
    pub config: crate::mux::CodecConfig,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct AudioParams {
    pub sample_rate: u32,
    pub channels: u16,
    /// Human-readable track name written into the file ("Game", "Mic", ...).
    pub name: String,
}
