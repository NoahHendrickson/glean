//! Clip writing: AV1, HEVC or H.264 video plus AAC audio into MP4.
//!
//! Packets are converted to MP4 samples once, as they are encoded
//! (`SampleConverter`). `write_mp4` writes a finished clip, streaming its
//! payloads from memory or from the SSD buffer; `Mp4Recorder` streams a
//! recording of any length to disk, with a journal that lets
//! `recover_recording` make one cut short by a crash playable. Both build
//! their tracks with `movie`.

pub mod aac;
pub mod av1;
pub mod bits;
mod duration;
pub mod h264;
pub mod hevc;
mod journal;
mod movie;
pub mod mp4;
mod sample;
pub mod stream;

pub use duration::{mp4_duration, read_duration};
pub use journal::{Recovered, recover_recording};
pub use movie::MovieTimes;
pub use mp4::{Clip, presented_video_end, write_mp4, write_mp4_from};
pub use sample::{CodecConfig, SampleConverter};
pub use stream::Mp4Recorder;
