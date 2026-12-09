// SPDX-License-Identifier: GPL-3.0-only
//! Offline tools that write video files: `file` (every source frame plus one
//! generated midpoint) and `clip` (synthetic 1080p30 clip with a beep every
//! second, for A/V sync checks).

use std::ffi::c_void;
use std::ptr::NonNull;
use std::sync::mpsc::channel;

use block2::RcBlock;
use objc2::Message;
use objc2::rc::Retained;
use objc2::runtime::AnyObject;
use objc2_av_foundation::*;
use objc2_avf_audio::{AVEncoderBitRateKey, AVFormatIDKey, AVNumberOfChannelsKey, AVSampleRateKey};
use objc2_core_audio_types::{AudioStreamBasicDescription, kAudioFormatLinearPCM, kAudioFormatMPEG4AAC};
use objc2_core_foundation::CFRetained;
use objc2_core_media::{
    CMAudioFormatDescriptionCreate, CMAudioSampleBufferCreateReadyWithPacketDescriptions, CMBlockBuffer, CMFormatDescription,
    CMSampleBuffer, CMTime,
};
use objc2_core_video::{kCVPixelBufferIOSurfacePropertiesKey, kCVPixelBufferMetalCompatibilityKey, kCVPixelBufferPixelFormatTypeKey};
use objc2_foundation::{NSDictionary, NSNumber, NSString, NSURL};
use objc2_metal::{MTLCommandBuffer, MTLCommandQueue};
use pixel_core::{RollingStats, SyntheticScene, fourcc};
use pixel_gpu::metalfx::MetalFxFrameGenerator;
use pixel_gpu::pixbuf::{PixelBuffer, render_scene};
use pixel_gpu::{FrameInterpolator, FrameSlot, MetalContext, QualityMode, Texture};

use crate::option;

fn obj<T: objc2::Message>(r: Retained<T>) -> Retained<AnyObject> {
    unsafe { Retained::cast_unchecked(r) }
}

fn num(v: i64) -> Retained<AnyObject> {
    obj(NSNumber::new_i64(v))
}

fn dict(entries: &[(&NSString, Retained<AnyObject>)]) -> Retained<NSDictionary<NSString, AnyObject>> {
    let keys: Vec<&NSString> = entries.iter().map(|e| e.0).collect();
    let values: Vec<&AnyObject> = entries.iter().map(|e| &*e.1).collect();
    NSDictionary::from_slices(&keys, &values)
}

fn ns(s: &objc2_core_foundation::CFString) -> &NSString {
    unsafe { &*(s as *const objc2_core_foundation::CFString as *const NSString) }
}

fn finish(writer: &AVAssetWriter) -> Result<(), String> {
    let (tx, rx) = channel();
    let block = RcBlock::new(move || {
        let _ = tx.send(());
    });
    unsafe { writer.finishWritingWithCompletionHandler(&block) };
    let _ = rx.recv();
    if unsafe { writer.status() } != AVAssetWriterStatus::Completed {
        return Err(format!("write failed: {}", unsafe { writer.error() }.map(|e| e.localizedDescription().to_string()).unwrap_or("?".into())));
    }
    Ok(())
}

fn rgba_to_pixel_buffer(ctx: &MetalContext, tex: &Texture) -> Result<PixelBuffer, String> {
    use objc2_metal::MTLTexture;
    let (w, h) = (tex.width(), tex.height());
    let bgra = ctx.readback_bgra(tex).map_err(|e| e.to_string())?;
    let pb = PixelBuffer::new(w, h, fourcc::BGRA).map_err(|e| e.to_string())?;
    pb.with_locked(false, |planes| {
        let (base, row) = planes[0];
        for y in 0..h {
            unsafe { std::ptr::copy_nonoverlapping(bgra.as_ptr().add(y * w * 4), base.add(y * row), w * 4) };
        }
    });
    Ok(pb)
}

/// Offline conversion: every source frame plus one generated midpoint.
pub fn file_convert(args: &[String]) -> Result<(), String> {
    let quality = match option(args, "--quality").as_deref() {
        Some("Performance") => QualityMode::Performance,
        Some("Quality") => QualityMode::Quality,
        _ => QualityMode::Balanced,
    };
    let paths: Vec<&String> = args.iter().skip(1).filter(|a| !a.starts_with("--")).collect();
    if paths.len() < 2 {
        return Err("usage: pixel-bench file <input> <output.mov>".into());
    }
    let (input_path, output_path) = (paths[0].as_str(), paths[1].as_str());
    let _ = std::fs::remove_file(output_path);
    let ctx = MetalContext::shared().map_err(|e| e.to_string())?;
    let t0 = std::time::Instant::now();
    unsafe {
        let asset = AVURLAsset::URLAssetWithURL_options(&NSURL::fileURLWithPath(&NSString::from_str(input_path)), None);
        let track = asset.tracksWithMediaType(AVMediaTypeVideo.unwrap()).firstObject().ok_or("no video track")?;
        let reader = AVAssetReader::assetReaderWithAsset_error(&asset).map_err(|e| e.localizedDescription().to_string())?;
        let settings = dict(&[
            (ns(kCVPixelBufferPixelFormatTypeKey), num(fourcc::NV12_VIDEO as i64)),
            (ns(kCVPixelBufferIOSurfacePropertiesKey), obj(NSDictionary::<NSString, AnyObject>::new())),
            (ns(kCVPixelBufferMetalCompatibilityKey), obj(NSNumber::new_bool(true))),
        ]);
        let ro = AVAssetReaderTrackOutput::assetReaderTrackOutputWithTrack_outputSettings(&track, Some(&settings));
        reader.addOutput(&ro);
        reader.startReading();
        let metalfx = args.iter().any(|a| a == "--metalfx");
        let mut interp: Option<FrameInterpolator> = None;
        let mut out: Option<Retained<Texture>> = None;
        let mut mfx: Option<MetalFxFrameGenerator> = None;
        let mut writer: Option<(Retained<AVAssetWriter>, Retained<AVAssetWriterInput>, Retained<AVAssetWriterInputPixelBufferAdaptor>)> = None;
        let mut prev: Option<(std::sync::Arc<FrameSlot>, CMTime)> = None;
        let mut prev_prev: Option<std::sync::Arc<FrameSlot>> = None;
        let (mut n, mut generated, mut fallbacks, mut mfx_made) = (0usize, 0usize, 0usize, 0usize);
        let (mut motion_ms, mut synth_ms) = (RollingStats::new(100000), RollingStats::new(100000));
        let append = |w: &(Retained<AVAssetWriter>, Retained<AVAssetWriterInput>, Retained<AVAssetWriterInputPixelBufferAdaptor>),
                      pb: &PixelBuffer,
                      t: CMTime| {
            while !w.1.isReadyForMoreMediaData() {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
            w.2.appendPixelBuffer_withPresentationTime(pb, t);
        };
        let ro_out: &AVAssetReaderOutput = &ro;
        while let Some(sb) = ro_out.copyNextSampleBuffer() {
            let Some(img) = sb.image_buffer() else { continue };
            let pb = PixelBuffer(img);
            let pts = sb.presentation_time_stamp();
            let (w, h) = (pb.width(), pb.height());
            if interp.is_none() {
                let i = FrameInterpolator::new(ctx.clone(), w, h, quality, 3).map_err(|e| e.to_string())?;
                out = Some(i.make_output_texture("file.out").map_err(|e| e.to_string())?);
                interp = Some(i);
                if metalfx {
                    mfx = Some(MetalFxFrameGenerator::new(&ctx, w, h).map_err(|e| e.to_string())?);
                }
                let wr = AVAssetWriter::assetWriterWithURL_fileType_error(
                    &NSURL::fileURLWithPath(&NSString::from_str(output_path)),
                    AVFileTypeQuickTimeMovie.unwrap(),
                )
                .map_err(|e| e.localizedDescription().to_string())?;
                let vs = dict(&[
                    (AVVideoCodecKey.unwrap(), obj(AVVideoCodecTypeHEVC.unwrap().retain())),
                    (AVVideoWidthKey.unwrap(), num(w as i64)),
                    (AVVideoHeightKey.unwrap(), num(h as i64)),
                ]);
                let input = AVAssetWriterInput::assetWriterInputWithMediaType_outputSettings(AVMediaTypeVideo.unwrap(), Some(&vs));
                input.setExpectsMediaDataInRealTime(false);
                let adaptor =
                    AVAssetWriterInputPixelBufferAdaptor::assetWriterInputPixelBufferAdaptorWithAssetWriterInput_sourcePixelBufferAttributes(&input, None);
                wr.addInput(&input);
                wr.startWriting();
                wr.startSessionAtSourceTime(pts);
                writer = Some((wr, input, adaptor));
            }
            let ip = interp.as_ref().unwrap();
            let wr = writer.as_ref().unwrap();
            let slot = ip.ingest_sync(&pb, n % 3, n as u64 + 1).map_err(|e| e.to_string())?;
            if let Some((a, ta)) = &prev {
                let st = ip.motion_sync(a, &slot, prev_prev.as_deref()).map_err(|e| e.to_string())?;
                motion_ms.add(st.gpu_seconds * 1000.0);
                let mid = CMTime::new((ta.value * pts.timescale as i64 + pts.value * ta.timescale as i64) / 2, ta.timescale * pts.timescale);
                if st.is_discontinuity() {
                    fallbacks += 1; // scene cut: repeat A rather than cross-fade
                    append(wr, &rgba_to_pixel_buffer(&ctx, &a.rgba)?, mid);
                } else {
                    let mut picture = out.clone().unwrap();
                    let mut used_mfx = false;
                    if let Some(fx) = mfx.as_mut() {
                        let cb = ctx.present_queue.commandBuffer().unwrap();
                        let dt = (pts.value as f64 / pts.timescale as f64) - (ta.value as f64 / ta.timescale as f64);
                        let (tex, warm) = fx.encode_midpoint(&cb, a, &slot, dt).map_err(|e| e.to_string())?;
                        cb.commit();
                        cb.waitUntilCompleted();
                        if warm {
                            picture = tex;
                            mfx_made += 1;
                            used_mfx = true;
                            synth_ms.add((cb.GPUEndTime() - cb.GPUStartTime()) * 1000.0);
                        }
                    }
                    if !used_mfx {
                        synth_ms.add(ip.synthesize_sync(a, &slot, 0.5, out.as_ref().unwrap()).map_err(|e| e.to_string())? * 1000.0);
                    }
                    append(wr, &rgba_to_pixel_buffer(&ctx, &picture)?, mid);
                    generated += 1;
                }
            }
            append(wr, &rgba_to_pixel_buffer(&ctx, &slot.rgba)?, pts);
            prev_prev = prev.take().map(|p| p.0);
            prev = Some((slot, pts));
            n += 1;
            if n % 60 == 0 {
                println!("  {n} source frames…");
            }
        }
        if let Some((wr, input, _)) = &writer {
            input.markAsFinished();
            finish(wr)?;
        }
        println!(
            "Wrote {output_path}: {n} source + {generated} generated frames ({fallbacks} scene-cut fallbacks{}) in {:.1} s",
            if metalfx { format!(", {mfx_made} by MetalFX") } else { String::new() },
            t0.elapsed().as_secs_f64()
        );
        println!(
            "Motion GPU p50 {:.2} ms, synthesis GPU p50 {:.2} ms (offline path includes CPU readback for encoding)",
            motion_ms.percentile(0.5),
            synth_ms.percentile(0.5)
        );
    }
    Ok(())
}

/// Test clip: SyntheticScene at 1080p30 (H.264) plus a 48 kHz stereo track
/// with a 50 ms beep on every whole second (the beep coincides with the
/// picture at t = n s).
pub fn write_clip(args: &[String]) -> Result<(), String> {
    let seconds: f64 = option(args, "--seconds").and_then(|s| s.parse().ok()).unwrap_or(10.0);
    let path = args.iter().skip(1).find(|a| !a.starts_with("--")).ok_or("usage: pixel-bench clip <out.mp4> [--seconds 10]")?;
    let _ = std::fs::remove_file(path);
    let (w, h, fps) = (1920usize, 1080usize, 30i64);
    let scene = SyntheticScene::new(w, h, (24, -6), (-30, 12), 300, 7);
    unsafe {
        let writer = AVAssetWriter::assetWriterWithURL_fileType_error(&NSURL::fileURLWithPath(&NSString::from_str(path)), AVFileTypeMPEG4.unwrap())
            .map_err(|e| e.localizedDescription().to_string())?;
        let vs = dict(&[
            (AVVideoCodecKey.unwrap(), obj(AVVideoCodecTypeH264.unwrap().retain())),
            (AVVideoWidthKey.unwrap(), num(w as i64)),
            (AVVideoHeightKey.unwrap(), num(h as i64)),
        ]);
        let v_in = AVAssetWriterInput::assetWriterInputWithMediaType_outputSettings(AVMediaTypeVideo.unwrap(), Some(&vs));
        let adaptor = AVAssetWriterInputPixelBufferAdaptor::assetWriterInputPixelBufferAdaptorWithAssetWriterInput_sourcePixelBufferAttributes(&v_in, None);
        let as_ = dict(&[
            (AVFormatIDKey.unwrap(), num(kAudioFormatMPEG4AAC as i64)),
            (AVSampleRateKey.unwrap(), num(48_000)),
            (AVNumberOfChannelsKey.unwrap(), num(2)),
            (AVEncoderBitRateKey.unwrap(), num(128_000)),
        ]);
        let a_in = AVAssetWriterInput::assetWriterInputWithMediaType_outputSettings(AVMediaTypeAudio.unwrap(), Some(&as_));
        v_in.setExpectsMediaDataInRealTime(false);
        a_in.setExpectsMediaDataInRealTime(false);
        writer.addInput(&v_in);
        writer.addInput(&a_in);
        writer.startWriting();
        writer.startSessionAtSourceTime(CMTime::new(0, 1));
        let asbd = AudioStreamBasicDescription {
            mSampleRate: 48_000.0,
            mFormatID: kAudioFormatLinearPCM,
            mFormatFlags: 4 | 8, // signed integer | packed
            mBytesPerPacket: 4,
            mFramesPerPacket: 1,
            mBytesPerFrame: 4,
            mChannelsPerFrame: 2,
            mBitsPerChannel: 16,
            mReserved: 0,
        };
        let mut afmt: *const CMFormatDescription = std::ptr::null();
        CMAudioFormatDescriptionCreate(None, NonNull::from(&asbd), 0, std::ptr::null(), 0, std::ptr::null(), None, NonNull::from(&mut afmt));
        let afmt = CFRetained::from_raw(NonNull::new(afmt as *mut CMFormatDescription).ok_or("audio format")?);
        let frames = (seconds as i64) * fps;
        let (mut v, mut a_chunk) = (0i64, 0usize);
        let chunk = 4800usize; // 100 ms of audio per sample buffer
        let total_audio = (seconds * 48_000.0) as usize;
        // Interleave both inputs; AVAssetWriter needs them to progress together.
        while v < frames || a_chunk * chunk < total_audio {
            let mut progressed = false;
            if v < frames && v_in.isReadyForMoreMediaData() {
                let pb = render_scene(&scene, v as f64).map_err(|e| e.to_string())?;
                adaptor.appendPixelBuffer_withPresentationTime(&pb, CMTime::new(v, fps as i32));
                v += 1;
                progressed = true;
            }
            if a_chunk * chunk < total_audio && a_in.isReadyForMoreMediaData() {
                let start = a_chunk * chunk;
                let mut pcm = vec![0i16; chunk * 2];
                for i in 0..chunk {
                    let n = start + i;
                    let beep = if n % 48_000 < 2_400 { ((n as f64) * 2.0 * std::f64::consts::PI * 880.0 / 48_000.0).sin() * 12_000.0 } else { 0.0 } as i16;
                    pcm[2 * i] = beep;
                    pcm[2 * i + 1] = beep;
                }
                let len = pcm.len() * 2;
                let mut block: *mut CMBlockBuffer = std::ptr::null_mut();
                CMBlockBuffer::create_with_memory_block(None, std::ptr::null_mut(), len, None, std::ptr::null(), 0, len, 0, NonNull::from(&mut block));
                let block = CFRetained::from_raw(NonNull::new(block).ok_or("block buffer")?);
                CMBlockBuffer::replace_data_bytes(NonNull::new(pcm.as_mut_ptr() as *mut c_void).unwrap(), &block, 0, len);
                let mut sb: *mut CMSampleBuffer = std::ptr::null_mut();
                CMAudioSampleBufferCreateReadyWithPacketDescriptions(
                    None,
                    &block,
                    &afmt,
                    chunk as isize,
                    CMTime::new(start as i64, 48_000),
                    std::ptr::null(),
                    NonNull::from(&mut sb),
                );
                let sb = CFRetained::from_raw(NonNull::new(sb).ok_or("sample buffer")?);
                a_in.appendSampleBuffer(&sb);
                a_chunk += 1;
                progressed = true;
            }
            if !progressed {
                std::thread::sleep(std::time::Duration::from_millis(1));
            }
        }
        v_in.markAsFinished();
        a_in.markAsFinished();
        finish(&writer)?;
    }
    println!("Wrote {path}: {} frames 1920x1080 @ 30 fps + 48 kHz stereo beep track, {seconds:.0} s", seconds as i64 * fps);
    Ok(())
}
