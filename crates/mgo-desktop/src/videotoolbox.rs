//! Minimal Apple VideoToolbox hardware H.264 decoder (macOS only).
//!
//! Uses direct FFI to CoreFoundation, CoreVideo, CoreMedia, and VideoToolbox with
//! zero third-party crate dependencies. Decodes AVCC H.264 frames synchronously
//! into `kCVPixelFormatType_32BGRA` and hands packed BGRA directly to Metal/wgpu
//! (`Bgra8UnormSrgb`) with zero CPU pixel swizzling and zero full-frame zero-fill.

#![cfg(target_os = "macos")]

use crate::decoder::{FramePixels, PixelBufferPool};
use std::ffi::c_void;
use std::ptr;
use std::sync::Arc;

type OSStatus = i32;
type CFTypeRef = *const c_void;
type CFAllocatorRef = *const c_void;
type CFDictionaryRef = *const c_void;
type CFNumberRef = *const c_void;
type CFStringRef = *const c_void;
type CMFormatDescriptionRef = *const c_void;
type CMBlockBufferRef = *mut c_void;
type CMSampleBufferRef = *mut c_void;
type VTDecompressionSessionRef = *mut c_void;
type CVImageBufferRef = *mut c_void;
type CVPixelBufferRef = *mut c_void;

const K_CF_NUMBER_SINT32_TYPE: isize = 3;
const K_CV_PIXEL_FORMAT_TYPE_32BGRA: i32 = 0x4247_5241; // 'BGRA'
const K_CV_PIXEL_BUFFER_LOCK_READ_ONLY: u64 = 1;
/// `kVTDecodeFrame_DoNotOutputFrame` (`1 << 1` in macOS SDK `VTErrors.h`): decode reference frames
/// into DPB without emitting pixels.
const K_VT_DECODE_FRAME_DO_NOT_OUTPUT_FRAME: u32 = 1 << 1;

#[repr(C)]
#[derive(Clone, Copy)]
struct CMTime {
    value: i64,
    timescale: i32,
    flags: u32,
    epoch: i64,
}

#[repr(C)]
struct VTDecompressionOutputCallbackRecord {
    decompression_output_callback: extern "C" fn(
        decompression_output_ref_con: *mut c_void,
        source_frame_ref_con: *mut c_void,
        status: OSStatus,
        info_flags: u32,
        image_buffer: CVImageBufferRef,
        presentation_time_stamp: CMTime,
        presentation_duration: CMTime,
    ),
    decompression_output_ref_con: *mut c_void,
}

#[link(name = "CoreFoundation", kind = "framework")]
unsafe extern "C" {
    static kCFBooleanTrue: CFTypeRef;
    static kCFTypeDictionaryKeyCallBacks: c_void;
    static kCFTypeDictionaryValueCallBacks: c_void;

    fn CFRelease(cf: CFTypeRef);
    fn CFNumberCreate(
        allocator: CFAllocatorRef,
        the_type: isize,
        value_ptr: *const c_void,
    ) -> CFNumberRef;
    fn CFDictionaryCreate(
        allocator: CFAllocatorRef,
        keys: *const *const c_void,
        values: *const *const c_void,
        num_values: isize,
        key_callbacks: *const c_void,
        value_callbacks: *const c_void,
    ) -> CFDictionaryRef;
}

#[link(name = "CoreVideo", kind = "framework")]
unsafe extern "C" {
    static kCVPixelBufferPixelFormatTypeKey: CFStringRef;

    fn CVPixelBufferLockBaseAddress(pixel_buffer: CVPixelBufferRef, lock_flags: u64) -> OSStatus;
    fn CVPixelBufferUnlockBaseAddress(
        pixel_buffer: CVPixelBufferRef,
        unlock_flags: u64,
    ) -> OSStatus;
    fn CVPixelBufferGetWidth(pixel_buffer: CVPixelBufferRef) -> usize;
    fn CVPixelBufferGetHeight(pixel_buffer: CVPixelBufferRef) -> usize;
    fn CVPixelBufferGetBytesPerRow(pixel_buffer: CVPixelBufferRef) -> usize;
    fn CVPixelBufferGetBaseAddress(pixel_buffer: CVPixelBufferRef) -> *mut c_void;
}

#[link(name = "CoreMedia", kind = "framework")]
unsafe extern "C" {
    fn CMVideoFormatDescriptionCreateFromH264ParameterSets(
        allocator: CFAllocatorRef,
        parameter_set_count: usize,
        parameter_set_pointers: *const *const u8,
        parameter_set_sizes: *const usize,
        nal_unit_header_length: i32,
        format_description_out: *mut CMFormatDescriptionRef,
    ) -> OSStatus;

    fn CMBlockBufferCreateWithMemoryBlock(
        structure_allocator: CFAllocatorRef,
        memory_block: *mut c_void,
        block_length: usize,
        block_allocator: CFAllocatorRef,
        custom_block_source: *const c_void,
        offset_to_data: usize,
        data_length: usize,
        flags: u32,
        block_buffer_out: *mut CMBlockBufferRef,
    ) -> OSStatus;

    fn CMBlockBufferReplaceDataBytes(
        source_bytes: *const c_void,
        destination_buffer: CMBlockBufferRef,
        offset_into_destination: usize,
        data_length: usize,
    ) -> OSStatus;

    fn CMSampleBufferCreateReady(
        allocator: CFAllocatorRef,
        data_buffer: CMBlockBufferRef,
        format_description: CMFormatDescriptionRef,
        num_samples: isize,
        num_sample_timing_entries: isize,
        sample_timing_array: *const c_void,
        num_sample_size_entries: isize,
        sample_size_array: *const usize,
        sample_buffer_out: *mut CMSampleBufferRef,
    ) -> OSStatus;
}

#[link(name = "VideoToolbox", kind = "framework")]
unsafe extern "C" {
    static kVTVideoDecoderSpecification_EnableHardwareAcceleratedVideoDecoder: CFStringRef;
    static kVTDecompressionPropertyKey_RealTime: CFStringRef;

    fn VTSessionSetProperty(
        session: CFTypeRef,
        property_key: CFStringRef,
        property_value: CFTypeRef,
    ) -> OSStatus;

    fn VTDecompressionSessionCreate(
        allocator: CFAllocatorRef,
        video_format_description: CMFormatDescriptionRef,
        video_decoder_specification: CFDictionaryRef,
        destination_image_buffer_attributes: CFDictionaryRef,
        output_callback: *const VTDecompressionOutputCallbackRecord,
        decompression_session_out: *mut VTDecompressionSessionRef,
    ) -> OSStatus;

    fn VTDecompressionSessionDecodeFrame(
        session: VTDecompressionSessionRef,
        sample_buffer: CMSampleBufferRef,
        decode_flags: u32,
        source_frame_ref_con: *mut c_void,
        info_flags_out: *mut u32,
    ) -> OSStatus;

    fn VTDecompressionSessionWaitForAsynchronousFrames(
        session: VTDecompressionSessionRef,
    ) -> OSStatus;

    fn VTDecompressionSessionInvalidate(session: VTDecompressionSessionRef);
}

struct OutputSlot {
    status: OSStatus,
    skip_copy: bool,
    pool: Option<Arc<PixelBufferPool>>,
    frame: Option<(u32, u32, FramePixels)>,
}

extern "C" fn decompression_callback(
    _decompression_output_ref_con: *mut c_void,
    source_frame_ref_con: *mut c_void,
    status: OSStatus,
    _info_flags: u32,
    image_buffer: CVImageBufferRef,
    _pts: CMTime,
    _duration: CMTime,
) {
    if source_frame_ref_con.is_null() {
        return;
    }
    // SAFETY: `source_frame_ref_con` points to the stack-local `OutputSlot` created inside
    // `decode_avcc_pooled`, which invokes VideoToolbox synchronously (`decode_flags`
    // omits `kVTDecodeFrame_EnableAsynchronousDecompression`).
    let slot = unsafe { &mut *(source_frame_ref_con as *mut OutputSlot) };
    slot.status = status;
    if status != 0 || image_buffer.is_null() || slot.skip_copy {
        return;
    }
    // SAFETY: CoreVideo guarantees `image_buffer` is a valid CVPixelBuffer for the callback duration.
    unsafe {
        if CVPixelBufferLockBaseAddress(image_buffer, K_CV_PIXEL_BUFFER_LOCK_READ_ONLY) != 0 {
            return;
        }
        let w = CVPixelBufferGetWidth(image_buffer);
        let h = CVPixelBufferGetHeight(image_buffer);
        let stride = CVPixelBufferGetBytesPerRow(image_buffer);
        let base = CVPixelBufferGetBaseAddress(image_buffer) as *const u8;
        let row_bytes = w.saturating_mul(4);
        if !base.is_null() && w > 0 && h > 0 && stride >= row_bytes {
            let total_bytes = row_bytes.saturating_mul(h);
            // Acquire a pre-mapped buffer from the 3-slot pool (zero `__bzero`, zero `madvise`!)
            // and copy packed 32BGRA directly via SIMD memcpy (zero CPU R/B swizzle; Metal samples
            // `wgpu::TextureFormat::Bgra8UnormSrgb` natively in hardware!).
            let mut bgra = match slot.pool.as_ref() {
                Some(pool) => pool.acquire(total_bytes),
                None => Vec::with_capacity(total_bytes),
            };
            if stride == row_bytes {
                let src = std::slice::from_raw_parts(base, total_bytes);
                bgra.extend_from_slice(src);
            } else {
                for y in 0..h {
                    let src_row = std::slice::from_raw_parts(base.add(y * stride), row_bytes);
                    bgra.extend_from_slice(src_row);
                }
            }
            let pixels = match slot.pool.as_ref() {
                Some(pool) => FramePixels::from_pooled(bgra, Arc::clone(pool)),
                None => FramePixels::from_vec(bgra),
            };
            slot.frame = Some((w as u32, h as u32, pixels));
        }
        CVPixelBufferUnlockBaseAddress(image_buffer, K_CV_PIXEL_BUFFER_LOCK_READ_ONLY);
    }
}

pub struct VideoToolboxDecoder {
    param_sets: Vec<Vec<u8>>,
    format_desc: CMFormatDescriptionRef,
    session: VTDecompressionSessionRef,
}

// SAFETY: `VideoToolboxDecoder` is owned exclusively by a single decode worker and all
// CoreMedia/VideoToolbox calls require `&mut self`.
unsafe impl Send for VideoToolboxDecoder {}

impl Default for VideoToolboxDecoder {
    fn default() -> Self {
        Self::new()
    }
}

impl VideoToolboxDecoder {
    pub fn new() -> Self {
        Self {
            param_sets: Vec::new(),
            format_desc: ptr::null(),
            session: ptr::null_mut(),
        }
    }

    /// Invalidates any active VideoToolbox session so the next `configure` call rebuilds it cleanly.
    pub fn invalidate(&mut self) {
        self.teardown();
        self.param_sets.clear();
    }

    /// Configures VideoToolbox with a single SPS and PPS pair.
    pub fn configure(&mut self, sps: &[u8], pps: &[u8]) -> Result<(), String> {
        self.configure_parameter_sets(&[sps, pps])
    }

    /// Configures VideoToolbox with all active H.264 parameter sets (1+ SPS and 1+ PPS),
    /// supporting multi-PPS Android OEM encoders (Qualcomm/MediaTek/OPPO/Samsung).
    pub fn configure_parameter_sets(&mut self, param_sets: &[&[u8]]) -> Result<(), String> {
        if param_sets.len() < 2 {
            return Err("VideoToolbox requires at least SPS and PPS parameter sets".to_string());
        }
        if !self.session.is_null()
            && self.param_sets.len() == param_sets.len()
            && self
                .param_sets
                .iter()
                .zip(param_sets.iter())
                .all(|(a, b)| a.as_slice() == *b)
        {
            return Ok(());
        }
        self.teardown();

        let param_ptrs: Vec<*const u8> = param_sets.iter().map(|p| p.as_ptr()).collect();
        let param_sizes: Vec<usize> = param_sets.iter().map(|p| p.len()).collect();
        let mut format_desc: CMFormatDescriptionRef = ptr::null();

        // SAFETY: Valid parameter set pointers and lengths for H.264 format description.
        let st = unsafe {
            CMVideoFormatDescriptionCreateFromH264ParameterSets(
                ptr::null(),
                param_sets.len(),
                param_ptrs.as_ptr(),
                param_sizes.as_ptr(),
                4,
                &mut format_desc,
            )
        };
        if st != 0 || format_desc.is_null() {
            return Err(format!("CMVideoFormatDescriptionCreate failed: {st}"));
        }

        let mut session: VTDecompressionSessionRef = ptr::null_mut();
        let cb = VTDecompressionOutputCallbackRecord {
            decompression_output_callback: decompression_callback,
            decompression_output_ref_con: ptr::null_mut(),
        };

        // SAFETY: Request hardware-accelerated H.264 decoder + native 32BGRA destination buffers.
        let create_status = unsafe {
            let spec_keys = [
                kVTVideoDecoderSpecification_EnableHardwareAcceleratedVideoDecoder.cast::<c_void>(),
            ];
            let spec_vals = [kCFBooleanTrue];
            let decoder_spec = CFDictionaryCreate(
                ptr::null(),
                spec_keys.as_ptr(),
                spec_vals.as_ptr(),
                1,
                &raw const kCFTypeDictionaryKeyCallBacks,
                &raw const kCFTypeDictionaryValueCallBacks,
            );

            let fmt_val = K_CV_PIXEL_FORMAT_TYPE_32BGRA;
            let cf_num = CFNumberCreate(
                ptr::null(),
                K_CF_NUMBER_SINT32_TYPE,
                (&fmt_val as *const i32).cast::<c_void>(),
            );
            let keys = [kCVPixelBufferPixelFormatTypeKey.cast::<c_void>()];
            let vals = [cf_num.cast::<c_void>()];
            let attrs = CFDictionaryCreate(
                ptr::null(),
                keys.as_ptr(),
                vals.as_ptr(),
                1,
                &raw const kCFTypeDictionaryKeyCallBacks,
                &raw const kCFTypeDictionaryValueCallBacks,
            );
            let status = VTDecompressionSessionCreate(
                ptr::null(),
                format_desc,
                decoder_spec,
                attrs,
                &cb,
                &mut session,
            );
            if status == 0 && !session.is_null() {
                let _ = VTSessionSetProperty(
                    session.cast::<c_void>(),
                    kVTDecompressionPropertyKey_RealTime,
                    kCFBooleanTrue,
                );
            }
            if !decoder_spec.is_null() {
                CFRelease(decoder_spec);
            }
            if !attrs.is_null() {
                CFRelease(attrs);
            }
            if !cf_num.is_null() {
                CFRelease(cf_num);
            }
            status
        };

        if create_status != 0 || session.is_null() {
            // SAFETY: format_desc was created successfully above.
            unsafe { CFRelease(format_desc) };
            return Err(format!(
                "VTDecompressionSessionCreate failed: {create_status}"
            ));
        }

        self.param_sets = param_sets.iter().map(|p| p.to_vec()).collect();
        self.format_desc = format_desc;
        self.session = session;
        Ok(())
    }

    /// Decodes an AVCC-formatted H.264 access unit (4-byte big-endian NAL lengths) into packed BGRA.
    pub fn decode_avcc(&mut self, avcc: &[u8]) -> Result<Option<(u32, u32, FramePixels)>, String> {
        self.decode_avcc_internal(avcc, None, false)
    }

    /// Decodes an AVCC-formatted H.264 access unit into a pooled packed BGRA buffer, or updates
    /// H.264 reference frames without copying pixel bytes when `skip_output` is `true`.
    pub fn decode_avcc_pooled(
        &mut self,
        avcc: &[u8],
        pool: &Arc<PixelBufferPool>,
        skip_output: bool,
    ) -> Result<Option<(u32, u32, FramePixels)>, String> {
        self.decode_avcc_internal(avcc, Some(Arc::clone(pool)), skip_output)
    }

    fn decode_avcc_internal(
        &mut self,
        avcc: &[u8],
        pool: Option<Arc<PixelBufferPool>>,
        skip_output: bool,
    ) -> Result<Option<(u32, u32, FramePixels)>, String> {
        if self.session.is_null() || self.format_desc.is_null() {
            return Err("VideoToolbox session not configured with SPS/PPS".to_string());
        }
        if avcc.is_empty() {
            return Ok(None);
        }

        let mut block_buf: CMBlockBufferRef = ptr::null_mut();
        // SAFETY: Allocate CoreMedia-owned block buffer and copy AVCC payload into it.
        let st = unsafe {
            CMBlockBufferCreateWithMemoryBlock(
                ptr::null(),
                ptr::null_mut(),
                avcc.len(),
                ptr::null(),
                ptr::null(),
                0,
                avcc.len(),
                0,
                &mut block_buf,
            )
        };
        if st != 0 || block_buf.is_null() {
            return Err(format!("CMBlockBufferCreateWithMemoryBlock failed: {st}"));
        }

        let copy_st = unsafe {
            CMBlockBufferReplaceDataBytes(avcc.as_ptr().cast::<c_void>(), block_buf, 0, avcc.len())
        };
        if copy_st != 0 {
            unsafe { CFRelease(block_buf) };
            return Err(format!("CMBlockBufferReplaceDataBytes failed: {copy_st}"));
        }

        let sample_size = avcc.len();
        let mut sample_buf: CMSampleBufferRef = ptr::null_mut();
        let sb_st = unsafe {
            CMSampleBufferCreateReady(
                ptr::null(),
                block_buf,
                self.format_desc,
                1,
                0,
                ptr::null(),
                1,
                &sample_size,
                &mut sample_buf,
            )
        };
        // CoreMedia retains block_buf inside sample_buf; release our reference either way.
        unsafe { CFRelease(block_buf) };
        if sb_st != 0 || sample_buf.is_null() {
            return Err(format!("CMSampleBufferCreateReady failed: {sb_st}"));
        }

        let mut slot = OutputSlot {
            status: 0,
            skip_copy: skip_output,
            pool,
            frame: None,
        };
        let mut info_flags: u32 = 0;
        let decode_flags = if skip_output {
            K_VT_DECODE_FRAME_DO_NOT_OUTPUT_FRAME
        } else {
            0 // synchronous decode: callback completes before DecodeFrame returns
        };
        let dec_st = unsafe {
            let s = VTDecompressionSessionDecodeFrame(
                self.session,
                sample_buf,
                decode_flags,
                (&mut slot as *mut OutputSlot).cast::<c_void>(),
                &mut info_flags,
            );
            CFRelease(sample_buf);
            s
        };

        if dec_st != 0 {
            return Err(format!(
                "VTDecompressionSessionDecodeFrame failed: {dec_st}"
            ));
        }
        if slot.status != 0 {
            return Err(format!(
                "VideoToolbox callback status error: {}",
                slot.status
            ));
        }
        Ok(slot.frame)
    }

    fn teardown(&mut self) {
        unsafe {
            if !self.session.is_null() {
                let _ = VTDecompressionSessionWaitForAsynchronousFrames(self.session);
                VTDecompressionSessionInvalidate(self.session);
                CFRelease(self.session);
                self.session = ptr::null_mut();
            }
            if !self.format_desc.is_null() {
                CFRelease(self.format_desc);
                self.format_desc = ptr::null();
            }
        }
    }
}

impl Drop for VideoToolboxDecoder {
    fn drop(&mut self) {
        self.teardown();
    }
}

#[cfg(test)]
mod tests {
    use super::K_VT_DECODE_FRAME_DO_NOT_OUTPUT_FRAME;

    #[test]
    fn do_not_output_frame_flag_matches_macos_sdk_bit() {
        // macOS SDK VideoToolbox/VTErrors.h:
        //   kVTDecodeFrame_EnableAsynchronousDecompression = 1 << 0
        //   kVTDecodeFrame_DoNotOutputFrame                = 1 << 1
        //   kVTDecodeFrame_1xRealTimePlayback              = 1 << 2
        assert_eq!(K_VT_DECODE_FRAME_DO_NOT_OUTPUT_FRAME, 1 << 1);
    }
}
