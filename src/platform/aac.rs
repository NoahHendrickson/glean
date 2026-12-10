//! AAC-LC encoding with the Media Foundation AAC encoder that ships with
//! Windows. Input: 48 kHz 16-bit stereo PCM in 1024-sample frames. Output:
//! raw AAC frames (no ADTS), one per input frame after the encoder's
//! start-up delay.

use anyhow::{Context, Result, bail};
use windows::Win32::Media::MediaFoundation::{
    IMFActivate, IMFMediaType, MFT_CATEGORY_AUDIO_ENCODER, MFT_ENUM_FLAG_LOCALMFT, MFT_ENUM_FLAG_SORTANDFILTER,
    MFT_ENUM_FLAG_SYNCMFT, MFT_REGISTER_TYPE_INFO, MFTEnumEx, IMFSample, IMFTransform, MF_E_TRANSFORM_NEED_MORE_INPUT,
    MF_MT_AAC_PAYLOAD_TYPE, MF_MT_AUDIO_AVG_BYTES_PER_SECOND, MF_MT_AUDIO_BITS_PER_SAMPLE,
    MF_MT_AUDIO_BLOCK_ALIGNMENT, MF_MT_AUDIO_NUM_CHANNELS, MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_MT_MAJOR_TYPE,
    MF_MT_SUBTYPE, MFAudioFormat_AAC, MFAudioFormat_PCM, MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample,
    MFMediaType_Audio, MFSTARTUP_LITE, MFStartup, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MF_VERSION,
};
use windows::Win32::System::Com::CoTaskMemFree;

pub const SAMPLE_RATE: u32 = 48_000;
pub const CHANNELS: u16 = 2;
/// 192 kbps per track. The MS encoder accepts 96/128/160/192 kbps.
const BYTES_PER_SECOND: u32 = 24_000;

pub struct AacFrame {
    pub data: Vec<u8>,
    /// HNS.
    pub pts: i64,
}

pub struct AacEncoder {
    mft: IMFTransform,
    out_size: u32,
}

pub fn startup() -> Result<()> {
    unsafe { MFStartup(MF_VERSION, MFSTARTUP_LITE) }.context("starting Media Foundation")
}

/// The system AAC encoder MFT (enumerated rather than created by CLSID).
unsafe fn find_encoder() -> Result<IMFTransform> {
    unsafe {
        let output = MFT_REGISTER_TYPE_INFO { guidMajorType: MFMediaType_Audio, guidSubtype: MFAudioFormat_AAC };
        let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
        let mut count = 0u32;
        MFTEnumEx(
            MFT_CATEGORY_AUDIO_ENCODER,
            MFT_ENUM_FLAG_SYNCMFT | MFT_ENUM_FLAG_LOCALMFT | MFT_ENUM_FLAG_SORTANDFILTER,
            None,
            Some(&output),
            &mut list,
            &mut count,
        )?;
        if list.is_null() || count == 0 {
            bail!("no AAC encoder installed");
        }
        let acts = std::slice::from_raw_parts_mut(list, count as usize);
        let result = acts[0].as_ref().context("null activate")?.ActivateObject::<IMFTransform>();
        for a in acts.iter_mut() {
            drop(a.take());
        }
        CoTaskMemFree(Some(list as *const _));
        Ok(result?)
    }
}

impl AacEncoder {
    pub fn new() -> Result<Self> {
        unsafe {
            let mft = find_encoder().context("finding the Windows AAC encoder")?;

            // The AAC encoder needs its output type set before its input type.
            let out: IMFMediaType = MFCreateMediaType()?;
            out.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
            out.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_AAC)?;
            out.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
            out.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, SAMPLE_RATE)?;
            out.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, CHANNELS as u32)?;
            out.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, BYTES_PER_SECOND)?;
            out.SetUINT32(&MF_MT_AAC_PAYLOAD_TYPE, 0)?; // raw AAC
            mft.SetOutputType(0, &out, 0).context("AAC output type")?;

            let input: IMFMediaType = MFCreateMediaType()?;
            input.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
            input.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
            input.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
            input.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, SAMPLE_RATE)?;
            input.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, CHANNELS as u32)?;
            input.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, CHANNELS as u32 * 2)?;
            input.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, SAMPLE_RATE * CHANNELS as u32 * 2)?;
            mft.SetInputType(0, &input, 0).context("AAC input type")?;

            let info = mft.GetOutputStreamInfo(0)?;
            if info.dwFlags & MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32 != 0 {
                bail!("unexpected: AAC encoder allocates its own output samples");
            }
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)?;
            mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)?;
            Ok(Self { mft, out_size: info.cbSize.max(4096) })
        }
    }

    /// Encode one frame of interleaved PCM stamped `pts` (HNS). Returns any
    /// AAC frames that are ready.
    pub fn encode(&mut self, pcm: &[i16], pts: i64, duration: i64) -> Result<Vec<AacFrame>> {
        unsafe {
            let bytes = std::slice::from_raw_parts(pcm.as_ptr() as *const u8, pcm.len() * 2);
            let buffer = MFCreateMemoryBuffer(bytes.len() as u32)?;
            let mut ptr = std::ptr::null_mut();
            buffer.Lock(&mut ptr, None, None)?;
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), ptr, bytes.len());
            buffer.Unlock()?;
            buffer.SetCurrentLength(bytes.len() as u32)?;
            let sample: IMFSample = MFCreateSample()?;
            sample.AddBuffer(&buffer)?;
            sample.SetSampleTime(pts)?;
            sample.SetSampleDuration(duration)?;
            self.mft.ProcessInput(0, &sample, 0)?;
        }
        self.drain()
    }

    fn drain(&mut self) -> Result<Vec<AacFrame>> {
        let mut out = Vec::new();
        loop {
            unsafe {
                let buffer = MFCreateMemoryBuffer(self.out_size)?;
                let sample: IMFSample = MFCreateSample()?;
                sample.AddBuffer(&buffer)?;
                let mut data = [MFT_OUTPUT_DATA_BUFFER {
                    dwStreamID: 0,
                    pSample: std::mem::ManuallyDrop::new(Some(sample.clone())),
                    dwStatus: 0,
                    pEvents: std::mem::ManuallyDrop::new(None),
                }];
                let mut status = 0u32;
                let r = self.mft.ProcessOutput(0, &mut data, &mut status);
                // Release what ProcessOutput may have filled in.
                std::mem::ManuallyDrop::drop(&mut data[0].pSample);
                std::mem::ManuallyDrop::drop(&mut data[0].pEvents);
                match r {
                    Ok(()) => {}
                    Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => break,
                    Err(e) => return Err(e).context("AAC encode"),
                }
                let pts = sample.GetSampleTime().unwrap_or(0);
                let buf = sample.ConvertToContiguousBuffer()?;
                let mut ptr = std::ptr::null_mut();
                let mut len = 0u32;
                buf.Lock(&mut ptr, None, Some(&mut len))?;
                let bytes = std::slice::from_raw_parts(ptr, len as usize).to_vec();
                buf.Unlock()?;
                if !bytes.is_empty() {
                    out.push(AacFrame { data: bytes, pts });
                }
            }
        }
        Ok(out)
    }
}
