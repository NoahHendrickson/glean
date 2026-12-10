//! Clip writing: HEVC or AV1 video plus AAC audio into MP4.
//!
//! `write_mp4` writes a finished clip held in memory; `Mp4Recorder` streams
//! a recording of any length to disk. Both build their tracks with `movie`.

pub mod aac;
pub mod av1;
pub mod bits;
mod duration;
pub mod hevc;
mod movie;
pub mod mp4;
pub mod stream;

pub use duration::{mp4_duration, read_duration};
pub use mp4::{Clip, write_mp4};
pub use stream::Mp4Recorder;
