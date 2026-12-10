//! Minimal Apple VideoToolbox hardware H.264 decoder (macOS only).
//!
//! Uses direct FFI to CoreFoundation, CoreVideo, CoreMedia, and VideoToolbox with
//! zero third-party crate dependencies. Decodes AVCC/Annex-B H.264 frames synchronously
//! into `kCVPixelFormatType_32BGRA` and converts to packed RGBA for GPU texture upload.

#![cfg(target_os = "macos")]

use std::ffi::c_void;
use std::ptr;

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

#[derive(Default)]
struct OutputSlot {
    status: OSStatus,
    frame: Option<(u32, u32, Vec<u8>)>,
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
    // `decode_avcc`, which blocks synchronously until this callback finishes.
    let slot = unsafe { &mut *(source_frame_ref_con as *mut OutputSlot) };
    slot.status = status;
    if status != 0 || image_buffer.is_null() {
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
        if !base.is_null() && w > 0 && h > 0 && stride >= w * 4 {
            let mut rgba = vec![0u8; w * h * 4];
            for y in 0..h {
                let src_row = std::slice::from_raw_parts(base.add(y * stride), w * 4);
                let dst_row = &mut rgba[y * w * 4..(y + 1) * w * 4];
                for (src_px, dst_px) in src_row
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(dst_row.as_chunks_mut::<4>().0)
                {
                    // BGRA -> RGBA (H.264 frames are opaque; force alpha = 255)
                    dst_px[0] = src_px[2];
                    dst_px[1] = src_px[1];
                    dst_px[2] = src_px[0];
                    dst_px[3] = 255;
                }
            }
            slot.frame = Some((w as u32, h as u32, rgba));
        }
        CVPixelBufferUnlockBaseAddress(image_buffer, K_CV_PIXEL_BUFFER_LOCK_READ_ONLY);
    }
}

pub struct VideoToolboxDecoder {
    sps: Vec<u8>,
    pps: Vec<u8>,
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
            sps: Vec::new(),
            pps: Vec::new(),
            format_desc: ptr::null(),
            session: ptr::null_mut(),
        }
    }

    pub fn configure(&mut self, sps: &[u8], pps: &[u8]) -> Result<(), String> {
        if self.sps == sps && self.pps == pps && !self.session.is_null() {
            return Ok(());
        }
        self.teardown();

        let param_ptrs = [sps.as_ptr(), pps.as_ptr()];
        let param_sizes = [sps.len(), pps.len()];
        let mut format_desc: CMFormatDescriptionRef = ptr::null();

        // SAFETY: Valid parameter set pointers and lengths for H.264 format description.
        let st = unsafe {
            CMVideoFormatDescriptionCreateFromH264ParameterSets(
                ptr::null(),
                2,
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

        // SAFETY: Create destination pixel buffer attributes specifying 32BGRA and create VT session.
        let create_status = unsafe {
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
                ptr::null(),
                attrs,
                &cb,
                &mut session,
            );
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

        self.sps = sps.to_vec();
        self.pps = pps.to_vec();
        self.format_desc = format_desc;
        self.session = session;
        Ok(())
    }

    /// Decodes an AVCC-formatted H.264 access unit (4-byte big-endian NAL lengths) into RGBA.
    pub fn decode_avcc(&mut self, avcc: &[u8]) -> Result<Option<(u32, u32, Vec<u8>)>, String> {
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

        let mut slot = OutputSlot::default();
        let mut info_flags: u32 = 0;
        let dec_st = unsafe {
            let s = VTDecompressionSessionDecodeFrame(
                self.session,
                sample_buf,
                0, // synchronous decode
                (&mut slot as *mut OutputSlot).cast::<c_void>(),
                &mut info_flags,
            );
            let _ = VTDecompressionSessionWaitForAsynchronousFrames(self.session);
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
