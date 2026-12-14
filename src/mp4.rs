use super::*;
use windows::{
    core::{Result, PCWSTR},
    Win32::Media::MediaFoundation::*,
};
unsafe fn audio_type(aac: bool) -> Result<IMFMediaType> {
    let t = MFCreateMediaType()?;
    t.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
    t.SetGUID(
        &MF_MT_SUBTYPE,
        if aac {
            &MFAudioFormat_AAC
        } else {
            &MFAudioFormat_PCM
        },
    )?;
    t.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
    t.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, 48000)?;
    t.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
    t.SetUINT32(
        &MF_MT_AUDIO_AVG_BYTES_PER_SECOND,
        if aac { 24000 } else { 192000 },
    )?;
    if !aac {
        t.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 4)?;
    }
    Ok(t)
}
unsafe fn write(clip: &Clip, path: &std::path::Path) -> Result<()> {
    use native::{sample, time};
    use std::os::windows::ffi::OsStrExt;
    let _runtime = native::Runtime::new()?;
    let mut attrs = None;
    MFCreateAttributes(&mut attrs, 2)?;
    let attrs = attrs.unwrap();
    attrs.SetUINT32(&MF_SINK_WRITER_DISABLE_THROTTLING, 1)?;
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let writer = MFCreateSinkWriterFromURL(PCWSTR(wide.as_ptr()), None, &attrs)?;
    let video = native::video_type(clip.fps, true, clip.format)?;
    let mut header = vec![];
    access_unit(&clip.frames[0].0, &mut header);
    if !header.is_empty() {
        video.SetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &header)?;
    }
    let v = writer.AddStream(&video)?;
    writer.SetInputMediaType(v, &video, None)?;
    let audio = if clip.frames.iter().any(|(_, a)| !a.is_empty()) {
        let i = writer.AddStream(&audio_type(true)?)?;
        writer.SetInputMediaType(i, &audio_type(false)?, None)?;
        Some(i)
    } else {
        None
    };
    writer.BeginWriting()?;
    let mut i = 0;
    while i < clip.frames.len() {
        let packet = &clip.frames[i].0;
        let mut end = i + 1;
        while end < clip.frames.len() && Arc::ptr_eq(packet, &clip.frames[end].0) {
            end += 1
        }
        let at = time(i as u64, clip.fps);
        let s = sample(packet, at, time(end as u64, clip.fps) - at)?;
        if idr(packet) {
            s.SetUINT32(&MFSampleExtension_CleanPoint, 1)?;
        }
        writer.WriteSample(v, &s)?;
        if let Some(a) = audio {
            for j in i..end {
                let data = &clip.frames[j].1;
                let start = time(j as u64, clip.fps);
                if !data.is_empty() {
                    writer.WriteSample(
                        a,
                        &sample(data, start, time((j + 1) as u64, clip.fps) - start)?,
                    )?;
                }
            }
        }
        i = end;
    }
    writer.Finalize()
}
pub fn export(clip: &Clip, path: &std::path::Path) -> io::Result<()> {
    if clip.frames.is_empty() {
        return Err(io::Error::other("No keyframe"));
    }
    let tmp = path.with_extension(format!("{}.partial.mp4", std::process::id()));
    if path.exists() || tmp.exists() {
        return Err(io::Error::other("File already exists"));
    }
    let result = unsafe { write(clip, &tmp) }
        .map_err(|e| io::Error::other(e.to_string()))
        .and_then(|_| fs::rename(&tmp, path));
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}
