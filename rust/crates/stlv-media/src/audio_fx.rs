//! Audio channel selection for video playback: a minimal in-place Media Foundation transform
//! inserted into the Media Engine's audio path. In "left" or "right" mode it copies that
//! channel to both speakers (for videos with a different language or the vocals on each
//! side); "both" passes the audio through untouched. The mode is shared with the UI through
//! an atomic, so switching takes effect on the next audio buffer without reopening the video.

use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Mutex, PoisonError};

use windows::Win32::Foundation::{E_INVALIDARG, E_NOTIMPL, E_POINTER};
use windows::Win32::Media::MediaFoundation::*;
use windows_core::{GUID, Ref};

/// Which audio channel(s) play.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Channels {
    /// Normal stereo.
    #[default]
    Both,
    /// The left channel on both speakers.
    Left,
    /// The right channel on both speakers.
    Right,
}

impl Channels {
    pub(crate) fn to_u8(self) -> u8 {
        match self {
            Channels::Both => 0,
            Channels::Left => 1,
            Channels::Right => 2,
        }
    }

    pub(crate) fn from_u8(v: u8) -> Self {
        match v {
            1 => Channels::Left,
            2 => Channels::Right,
            _ => Channels::Both,
        }
    }
}

/// Sample layouts the transform can rewrite; anything else passes through.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Layout {
    F32,
    I16,
    I32,
    Other,
}

struct State {
    input: Option<IMFMediaType>,
    output: Option<IMFMediaType>,
    held: Option<IMFSample>,
    layout: Layout,
    channels: usize,
}

#[windows_core::implement(IMFTransform)]
pub(crate) struct ChannelFx {
    mode: Arc<AtomicU8>,
    state: Mutex<State>,
    /// Transform attributes (the topology loader asks for them).
    attrs: Option<IMFAttributes>,
}

impl ChannelFx {
    pub(crate) fn new(mode: Arc<AtomicU8>) -> Self {
        let mut attrs = None;
        // SAFETY: plain MF call with a valid out pointer.
        let _ = unsafe { MFCreateAttributes(&mut attrs, 1) };
        Self {
            mode,
            attrs,
            state: Mutex::new(State {
                input: None,
                output: None,
                held: None,
                layout: Layout::Other,
                channels: 0,
            }),
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// Whether the transform accepts `t`: uncompressed audio (float or integer PCM).
fn describe(t: &IMFMediaType) -> Option<(Layout, usize)> {
    // SAFETY: attribute getters on a valid media type.
    unsafe {
        if t.GetGUID(&MF_MT_MAJOR_TYPE).ok()? != MFMediaType_Audio {
            return None;
        }
        let sub = t.GetGUID(&MF_MT_SUBTYPE).ok()?;
        let bits = t.GetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE).unwrap_or(0);
        let channels = t.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS).unwrap_or(0) as usize;
        let layout = match (sub, bits) {
            (s, 32) if s == MFAudioFormat_Float => Layout::F32,
            (s, 16) if s == MFAudioFormat_PCM => Layout::I16,
            (s, 32) if s == MFAudioFormat_PCM => Layout::I32,
            (s, _) if s == MFAudioFormat_Float || s == MFAudioFormat_PCM => Layout::Other,
            _ => return None,
        };
        Some((layout, channels))
    }
}

/// Copy one channel over the other in interleaved frames of `channels` samples
/// (front left / right are the first two). Mono or `Both` leaves the audio unchanged.
pub(crate) fn mix<T: Copy>(samples: &mut [T], channels: usize, mode: Channels) {
    if channels < 2 {
        return;
    }
    let (from, to) = match mode {
        Channels::Both => return,
        Channels::Left => (0, 1),
        Channels::Right => (1, 0),
    };
    for frame in samples.chunks_exact_mut(channels) {
        frame[to] = frame[from];
    }
}

/// Rewrite the sample's audio in place.
fn process(sample: &IMFSample, layout: Layout, channels: usize, mode: Channels) {
    if mode == Channels::Both || layout == Layout::Other || channels < 2 {
        return;
    }
    // SAFETY: the buffer is locked while its bytes are accessed, within its current length,
    // and the element type matches the negotiated sample format; MF buffers are aligned for
    // their sample size.
    unsafe {
        let Ok(buf) = sample.ConvertToContiguousBuffer() else {
            return;
        };
        let mut ptr = std::ptr::null_mut();
        let mut len = 0u32;
        if buf.Lock(&mut ptr, None, Some(&mut len)).is_err() || ptr.is_null() {
            return;
        }
        let len = len as usize;
        match layout {
            Layout::F32 if (ptr as usize).is_multiple_of(4) => mix(
                std::slice::from_raw_parts_mut(ptr.cast::<f32>(), len / 4),
                channels,
                mode,
            ),
            Layout::I32 if (ptr as usize).is_multiple_of(4) => mix(
                std::slice::from_raw_parts_mut(ptr.cast::<i32>(), len / 4),
                channels,
                mode,
            ),
            Layout::I16 if (ptr as usize).is_multiple_of(2) => mix(
                std::slice::from_raw_parts_mut(ptr.cast::<i16>(), len / 2),
                channels,
                mode,
            ),
            _ => {}
        }
        let _ = buf.Unlock();
    }
}

impl IMFTransform_Impl for ChannelFx_Impl {
    fn GetStreamLimits(
        &self,
        inmin: *mut u32,
        inmax: *mut u32,
        outmin: *mut u32,
        outmax: *mut u32,
    ) -> windows_core::Result<()> {
        if inmin.is_null() || inmax.is_null() || outmin.is_null() || outmax.is_null() {
            return Err(E_POINTER.into());
        }
        // SAFETY: checked non-null out pointers from the caller.
        unsafe {
            *inmin = 1;
            *inmax = 1;
            *outmin = 1;
            *outmax = 1;
        }
        Ok(())
    }

    fn GetStreamCount(&self, inputs: *mut u32, outputs: *mut u32) -> windows_core::Result<()> {
        if inputs.is_null() || outputs.is_null() {
            return Err(E_POINTER.into());
        }
        // SAFETY: checked non-null out pointers.
        unsafe {
            *inputs = 1;
            *outputs = 1;
        }
        Ok(())
    }

    fn GetStreamIDs(&self, _: u32, _: *mut u32, _: u32, _: *mut u32) -> windows_core::Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn GetInputStreamInfo(
        &self,
        id: u32,
        info: *mut MFT_INPUT_STREAM_INFO,
    ) -> windows_core::Result<()> {
        if id != 0 {
            return Err(MF_E_INVALIDSTREAMNUMBER.into());
        }
        if info.is_null() {
            return Err(E_POINTER.into());
        }
        // SAFETY: checked non-null out pointer.
        unsafe {
            *info = MFT_INPUT_STREAM_INFO {
                dwFlags: (MFT_INPUT_STREAM_WHOLE_SAMPLES.0
                    | MFT_INPUT_STREAM_SINGLE_SAMPLE_PER_BUFFER.0) as u32,
                ..Default::default()
            };
        }
        Ok(())
    }

    fn GetOutputStreamInfo(&self, id: u32) -> windows_core::Result<MFT_OUTPUT_STREAM_INFO> {
        if id != 0 {
            return Err(MF_E_INVALIDSTREAMNUMBER.into());
        }
        Ok(MFT_OUTPUT_STREAM_INFO {
            // The input sample is handed on, rewritten in place.
            dwFlags: (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0
                | MFT_OUTPUT_STREAM_WHOLE_SAMPLES.0
                | MFT_OUTPUT_STREAM_SINGLE_SAMPLE_PER_BUFFER.0) as u32,
            ..Default::default()
        })
    }

    fn GetAttributes(&self) -> windows_core::Result<IMFAttributes> {
        self.attrs.clone().ok_or_else(|| E_NOTIMPL.into())
    }

    fn GetInputStreamAttributes(&self, _: u32) -> windows_core::Result<IMFAttributes> {
        Err(E_NOTIMPL.into())
    }

    fn GetOutputStreamAttributes(&self, _: u32) -> windows_core::Result<IMFAttributes> {
        Err(E_NOTIMPL.into())
    }

    fn DeleteInputStream(&self, _: u32) -> windows_core::Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn AddInputStreams(&self, _: u32, _: *const u32) -> windows_core::Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn GetInputAvailableType(&self, id: u32, index: u32) -> windows_core::Result<IMFMediaType> {
        if id != 0 {
            return Err(MF_E_INVALIDSTREAMNUMBER.into());
        }
        // The output type once it is set, so the two match; before that, float or integer
        // PCM audio of any rate and channel count.
        if let Some(t) = &self.state().output {
            return if index == 0 {
                clone_type(t)
            } else {
                Err(MF_E_NO_MORE_TYPES.into())
            };
        }
        let sub = match index {
            0 => MFAudioFormat_Float,
            1 => MFAudioFormat_PCM,
            _ => return Err(MF_E_NO_MORE_TYPES.into()),
        };
        // SAFETY: plain MF calls building a new media type.
        unsafe {
            let t = MFCreateMediaType()?;
            t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
            t.SetGUID(&MF_MT_SUBTYPE, &sub)?;
            Ok(t)
        }
    }

    fn GetOutputAvailableType(&self, id: u32, index: u32) -> windows_core::Result<IMFMediaType> {
        if id != 0 {
            return Err(MF_E_INVALIDSTREAMNUMBER.into());
        }
        let s = self.state();
        match (&s.input, index) {
            (Some(t), 0) => clone_type(t),
            (Some(_), _) => Err(MF_E_NO_MORE_TYPES.into()),
            (None, _) => Err(MF_E_TRANSFORM_TYPE_NOT_SET.into()),
        }
    }

    fn SetInputType(&self, id: u32, t: Ref<IMFMediaType>, flags: u32) -> windows_core::Result<()> {
        if id != 0 {
            return Err(MF_E_INVALIDSTREAMNUMBER.into());
        }
        let mut s = self.state();
        if s.held.is_some() {
            return Err(MF_E_TRANSFORM_CANNOT_CHANGE_MEDIATYPE_WHILE_PROCESSING.into());
        }
        let test = flags & MFT_SET_TYPE_TEST_ONLY.0 as u32 != 0;
        let Some(t) = t.as_ref() else {
            if !test {
                s.input = None;
            }
            return Ok(());
        };
        let (layout, channels) = describe(t).ok_or(MF_E_INVALIDMEDIATYPE)?;
        if let Some(out) = &s.output
            && !same_type(t, out)
        {
            return Err(MF_E_INVALIDMEDIATYPE.into());
        }
        if !test {
            s.input = Some(t.clone());
            s.layout = layout;
            s.channels = channels;
        }
        Ok(())
    }

    fn SetOutputType(&self, id: u32, t: Ref<IMFMediaType>, flags: u32) -> windows_core::Result<()> {
        if id != 0 {
            return Err(MF_E_INVALIDSTREAMNUMBER.into());
        }
        let mut s = self.state();
        if s.held.is_some() {
            return Err(MF_E_TRANSFORM_CANNOT_CHANGE_MEDIATYPE_WHILE_PROCESSING.into());
        }
        let test = flags & MFT_SET_TYPE_TEST_ONLY.0 as u32 != 0;
        let Some(t) = t.as_ref() else {
            if !test {
                s.output = None;
            }
            return Ok(());
        };
        describe(t).ok_or(MF_E_INVALIDMEDIATYPE)?;
        if let Some(inp) = &s.input
            && !same_type(t, inp)
        {
            return Err(MF_E_INVALIDMEDIATYPE.into());
        }
        if !test {
            s.output = Some(t.clone());
        }
        Ok(())
    }

    fn GetInputCurrentType(&self, id: u32) -> windows_core::Result<IMFMediaType> {
        if id != 0 {
            return Err(MF_E_INVALIDSTREAMNUMBER.into());
        }
        match &self.state().input {
            Some(t) => clone_type(t),
            None => Err(MF_E_TRANSFORM_TYPE_NOT_SET.into()),
        }
    }

    fn GetOutputCurrentType(&self, id: u32) -> windows_core::Result<IMFMediaType> {
        if id != 0 {
            return Err(MF_E_INVALIDSTREAMNUMBER.into());
        }
        match &self.state().output {
            Some(t) => clone_type(t),
            None => Err(MF_E_TRANSFORM_TYPE_NOT_SET.into()),
        }
    }

    fn GetInputStatus(&self, id: u32) -> windows_core::Result<u32> {
        if id != 0 {
            return Err(MF_E_INVALIDSTREAMNUMBER.into());
        }
        Ok(if self.state().held.is_some() {
            0
        } else {
            MFT_INPUT_STATUS_ACCEPT_DATA.0 as u32
        })
    }

    fn GetOutputStatus(&self) -> windows_core::Result<u32> {
        Ok(if self.state().held.is_some() {
            MFT_OUTPUT_STATUS_SAMPLE_READY.0 as u32
        } else {
            0
        })
    }

    fn SetOutputBounds(&self, _: i64, _: i64) -> windows_core::Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn ProcessEvent(&self, _: u32, _: Ref<IMFMediaEvent>) -> windows_core::Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn ProcessMessage(&self, msg: MFT_MESSAGE_TYPE, _: usize) -> windows_core::Result<()> {
        if msg == MFT_MESSAGE_COMMAND_FLUSH {
            self.state().held = None;
        }
        Ok(())
    }

    fn ProcessInput(&self, id: u32, sample: Ref<IMFSample>, _: u32) -> windows_core::Result<()> {
        if id != 0 {
            return Err(MF_E_INVALIDSTREAMNUMBER.into());
        }
        let sample = sample.as_ref().ok_or(E_POINTER)?;
        let mut s = self.state();
        if s.input.is_none() || s.output.is_none() {
            return Err(MF_E_TRANSFORM_TYPE_NOT_SET.into());
        }
        if s.held.is_some() {
            return Err(MF_E_NOTACCEPTING.into());
        }
        s.held = Some(sample.clone());
        Ok(())
    }

    fn ProcessOutput(
        &self,
        _: u32,
        count: u32,
        out: *mut MFT_OUTPUT_DATA_BUFFER,
        status: *mut u32,
    ) -> windows_core::Result<()> {
        if count != 1 || out.is_null() {
            return Err(E_INVALIDARG.into());
        }
        let mut s = self.state();
        let Some(sample) = s.held.take() else {
            return Err(MF_E_TRANSFORM_NEED_MORE_INPUT.into());
        };
        let mode = Channels::from_u8(self.mode.load(Ordering::Relaxed));
        process(&sample, s.layout, s.channels, mode);
        // SAFETY: `out` points at one caller-owned MFT_OUTPUT_DATA_BUFFER; with
        // MFT_OUTPUT_STREAM_PROVIDES_SAMPLES its sample slot is empty and receives ours (the
        // reference passes to the caller).
        unsafe {
            let o = &mut *out;
            o.pSample = std::mem::ManuallyDrop::new(Some(sample));
            o.dwStatus = 0;
            if !status.is_null() {
                *status = 0;
            }
        }
        Ok(())
    }
}

fn clone_type(t: &IMFMediaType) -> windows_core::Result<IMFMediaType> {
    // SAFETY: plain MF calls on valid types.
    unsafe {
        let copy = MFCreateMediaType()?;
        t.CopyAllItems(&copy)?;
        Ok(copy)
    }
}

/// Same major type, subtype and audio layout.
fn same_type(a: &IMFMediaType, b: &IMFMediaType) -> bool {
    // SAFETY: attribute getters on valid media types.
    unsafe {
        let guid = |t: &IMFMediaType, k: &GUID| t.GetGUID(k).ok();
        let num = |t: &IMFMediaType, k: &GUID| t.GetUINT32(k).ok();
        [&MF_MT_MAJOR_TYPE, &MF_MT_SUBTYPE]
            .iter()
            .all(|k| guid(a, k) == guid(b, k))
            && [
                &MF_MT_AUDIO_NUM_CHANNELS,
                &MF_MT_AUDIO_SAMPLES_PER_SECOND,
                &MF_MT_AUDIO_BITS_PER_SAMPLE,
            ]
            .iter()
            .all(|k| num(a, k) == num(b, k))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixes_interleaved_channels() {
        let src = [1.0f32, 2.0, 3.0, 4.0, 5.0, 6.0]; // L R L R L R
        let mut s = src;
        mix(&mut s, 2, Channels::Both);
        assert_eq!(s, src);
        mix(&mut s, 2, Channels::Left);
        assert_eq!(s, [1.0, 1.0, 3.0, 3.0, 5.0, 5.0]);
        let mut s = src;
        mix(&mut s, 2, Channels::Right);
        assert_eq!(s, [2.0, 2.0, 4.0, 4.0, 6.0, 6.0]);
        // 5.1 (L R C LFE Ls Rs): only front left / right change.
        let mut s51: [i16; 6] = [1, 2, 3, 4, 5, 6];
        mix(&mut s51, 6, Channels::Right);
        assert_eq!(s51, [2, 2, 3, 4, 5, 6]);
        // Mono is left alone.
        let mut mono = [7i32, 8, 9];
        mix(&mut mono, 1, Channels::Left);
        assert_eq!(mono, [7, 8, 9]);
    }

    #[test]
    fn mode_round_trips() {
        for c in [Channels::Both, Channels::Left, Channels::Right] {
            assert_eq!(Channels::from_u8(c.to_u8()), c);
        }
    }
}
