//! User-friendly input-error message formatting and zero-dependency crisp Retina toast text
//! rasterization for `mgo-desktop`.
//!
//! - On macOS: rasterizes UTF-8 (Chinese PingFang SC + English SF Pro) text directly via
//!   Apple CoreText + CoreGraphics (`CTFontCreateUIFontForLanguage`, `CTLineCreateWithAttributedString`,
//!   `CTLineCreateTruncatedLine`, `CGBitmapContextCreate`) with zero third-party Cargo dependencies
//!   and strict RAII `CFRelease` ownership.
//! - On Linux / Windows (and as an internal fallback): maps known Chinese error notices to crisp
//!   actionable English text and rasterizes with a clean embedded 5x7 ASCII bitmap font.

use crate::client::InputErrorNotice;

/// Canonical user-friendly error message when Xcode provisioning / Apple ID signing is missing.
pub const MSG_XCODE_PROVISIONING: &str = "iPhone 需先在 Xcode 登录 Apple ID 注册该设备";
/// Canonical user-friendly error message when iOS UI Automation / Automation Mode is disabled.
pub const MSG_IOS_UI_AUTOMATION: &str = "请在 iPhone 设置→开发者中开启「启用 UI 自动化」";
/// Canonical user-friendly error message while the iOS XCUITest control runner is starting up.
pub const MSG_IOS_RUNNER_STARTING: &str = "iPhone 控制通道正在启动，请稍候几秒";
/// Canonical user-friendly error message when Android `INJECT_EVENTS` / Security USB debugging is off.
pub const MSG_ANDROID_INJECT_EVENTS: &str = "请在安卓开发者选项开启「USB调试(安全设置)」";
/// Canonical user-friendly error message when the phone has not trusted / authorized this host.
pub const MSG_DEVICE_UNAUTHORIZED: &str = "请在手机上点击「信任此电脑 / 允许 USB 调试」";
/// Canonical user-friendly error message when the device or mirror control channel is disconnected.
pub const MSG_DEVICE_DISCONNECTED: &str = "设备已断开连接，请检查数据线";
/// Fallback message when an error arrives with empty / whitespace-only content.
pub const MSG_GENERIC_FALLBACK: &str = "控制指令发送失败";

/// Logical font size (pt) used for Retina toast text on macOS.
pub const TOAST_FONT_SIZE_PT: f32 = 12.0;

/// Maximum character count for cleaned generic fallback messages before appending an ellipsis.
const GENERIC_FALLBACK_MAX_CHARS: usize = 48;

/// Rasterized RGBA8 toast label texture (straight-alpha white glyphs on transparent background)
/// ready for 1:1 upload to a dedicated `wgpu::Texture`.
#[derive(Debug, Clone)]
pub struct RasterizedToastText {
    pub width_px: u32,
    pub height_px: u32,
    pub logical_width: f32,
    pub logical_height: f32,
    pub rgba: Vec<u8>,
}

fn match_known_error_category(raw: &str) -> Option<&'static str> {
    let lower = raw.to_ascii_lowercase();

    // 1. Xcode signing / provisioning / Apple ID account errors (check before generic runner/XCUITest).
    if lower.contains("no accounts")
        || lower.contains("provisioning profile")
        || lower.contains("signing")
        || lower.contains("stale, expired")
        || lower.contains("codesign")
        || lower.contains("development team")
    {
        return Some(MSG_XCODE_PROVISIONING);
    }

    // 2. iOS Automation Mode / Enable UI Automation disabled.
    if lower.contains("automation mode")
        || lower.contains("ui automation")
        || lower.contains("automationmode")
    {
        return Some(MSG_IOS_UI_AUTOMATION);
    }

    // 3. Android INJECT_EVENTS / USB debugging (Security settings) disabled.
    if lower.contains("inject_events")
        || lower.contains("usb debugging (security")
        || lower.contains("usb debugging(security")
    {
        return Some(MSG_ANDROID_INJECT_EVENTS);
    }

    // 4. Device unauthorized / untrusted host.
    if lower.contains("unauthorized") || lower.contains("not trusted") {
        return Some(MSG_DEVICE_UNAUTHORIZED);
    }

    // 5. iOS XCUITest control runner starting / rebuilding.
    if lower.contains("xcuitest")
        || lower.contains("runner")
        || lower.contains("starting")
        || lower.contains("rebuilding")
    {
        return Some(MSG_IOS_RUNNER_STARTING);
    }

    // 6. Device offline / disconnected / mirror control stream not ready.
    if lower.contains("offline")
        || lower.contains("disconnected")
        || lower.contains("not ready for input")
        || lower.contains("not ready for touch")
    {
        return Some(MSG_DEVICE_DISCONNECTED);
    }

    None
}

fn clean_generic_summary(raw: &str) -> Option<String> {
    let first_line = raw.lines().map(str::trim).find(|line| !line.is_empty())?;
    let collapsed = first_line.split_whitespace().collect::<Vec<_>>().join(" ");
    if collapsed.is_empty() {
        return None;
    }
    let char_count = collapsed.chars().count();
    if char_count <= GENERIC_FALLBACK_MAX_CHARS {
        Some(collapsed)
    } else {
        let truncated: String = collapsed
            .chars()
            .take(GENERIC_FALLBACK_MAX_CHARS.saturating_sub(1))
            .collect();
        Some(format!("{}…", truncated.trim_end()))
    }
}

/// Maps a raw technical daemon/backend input error string into a short, plain, actionable
/// user-facing message (never returns an empty string).
pub fn format_user_friendly_input_error(raw: &str) -> String {
    if let Some(mapped) = match_known_error_category(raw) {
        return mapped.to_string();
    }
    clean_generic_summary(raw).unwrap_or_else(|| MSG_GENERIC_FALLBACK.to_string())
}

/// Formats an [`InputErrorNotice`] into a concise, actionable toast label, inspecting `message`,
/// `hint`, and `code` for known actionable categories before falling back to a cleaned summary.
pub fn format_input_error_notice(notice: &InputErrorNotice) -> String {
    if let Some(mapped) = match_known_error_category(&notice.message) {
        return mapped.to_string();
    }
    if let Some(hint) = notice.hint.as_deref()
        && let Some(mapped) = match_known_error_category(hint)
    {
        return mapped.to_string();
    }
    if let Some(mapped) = match_known_error_category(&notice.code) {
        return mapped.to_string();
    }
    clean_generic_summary(&notice.message)
        .or_else(|| notice.hint.as_deref().and_then(clean_generic_summary))
        .or_else(|| clean_generic_summary(&notice.code))
        .unwrap_or_else(|| MSG_GENERIC_FALLBACK.to_string())
}

/// Rasterizes a toast message into an RGBA8 texture scaled for `scale_factor` and cleanly capped
/// to `max_logical_width` logical points (truncating with an ellipsis if needed).
pub fn rasterize_toast_text(
    text: &str,
    max_logical_width: f32,
    scale_factor: f32,
) -> Option<RasterizedToastText> {
    #[cfg(target_os = "macos")]
    {
        if let Some(img) = macos_coretext::rasterize(text, max_logical_width, scale_factor) {
            return Some(img);
        }
        ascii_bitmap::rasterize(text, max_logical_width, scale_factor)
    }

    #[cfg(not(target_os = "macos"))]
    {
        ascii_bitmap::rasterize(text, max_logical_width, scale_factor)
    }
}

#[cfg(target_os = "macos")]
mod macos_coretext {
    use super::{RasterizedToastText, TOAST_FONT_SIZE_PT};
    use std::ffi::c_void;
    use std::ptr;

    type CFTypeRef = *const c_void;
    type CFAllocatorRef = *const c_void;
    type CFStringRef = *const c_void;
    type CFDictionaryRef = *const c_void;
    type CFAttributedStringRef = *const c_void;
    type CTFontRef = *const c_void;
    type CTLineRef = *const c_void;
    type CGColorSpaceRef = *const c_void;
    type CGContextRef = *mut c_void;
    type CGFloat = f64;

    const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;
    const K_CT_FONT_UI_FONT_SYSTEM: u32 = 2;
    const K_CT_LINE_TRUNCATION_END: u32 = 1;
    const K_CG_IMAGE_ALPHA_PREMULTIPLIED_LAST: u32 = 1;
    const K_CG_IMAGE_BYTE_ORDER_32_BIG: u32 = 4 << 12;

    const TOAST_PAD_X_PT: f32 = 2.0;
    const TOAST_PAD_Y_PT: f32 = 2.0;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct CGAffineTransform {
        a: CGFloat,
        b: CGFloat,
        c: CGFloat,
        d: CGFloat,
        tx: CGFloat,
        ty: CGFloat,
    }

    impl CGAffineTransform {
        const IDENTITY: Self = Self {
            a: 1.0,
            b: 0.0,
            c: 0.0,
            d: 1.0,
            tx: 0.0,
            ty: 0.0,
        };
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        static kCFBooleanTrue: CFTypeRef;
        static kCFTypeDictionaryKeyCallBacks: c_void;
        static kCFTypeDictionaryValueCallBacks: c_void;

        fn CFRelease(cf: CFTypeRef);
        fn CFStringCreateWithBytes(
            alloc: CFAllocatorRef,
            bytes: *const u8,
            num_bytes: isize,
            encoding: u32,
            is_external_representation: u8,
        ) -> CFStringRef;
        fn CFDictionaryCreate(
            allocator: CFAllocatorRef,
            keys: *const *const c_void,
            values: *const *const c_void,
            num_values: isize,
            key_callbacks: *const c_void,
            value_callbacks: *const c_void,
        ) -> CFDictionaryRef;
        fn CFAttributedStringCreate(
            alloc: CFAllocatorRef,
            str: CFStringRef,
            attributes: CFDictionaryRef,
        ) -> CFAttributedStringRef;
    }

    #[link(name = "CoreText", kind = "framework")]
    unsafe extern "C" {
        static kCTFontAttributeName: CFStringRef;
        static kCTForegroundColorFromContextAttributeName: CFStringRef;

        fn CTFontCreateUIFontForLanguage(
            ui_type: u32,
            size: CGFloat,
            language: CFStringRef,
        ) -> CTFontRef;
        fn CTLineCreateWithAttributedString(attr_string: CFAttributedStringRef) -> CTLineRef;
        fn CTLineCreateTruncatedLine(
            line: CTLineRef,
            width: f64,
            truncation_type: u32,
            truncation_token: CTLineRef,
        ) -> CTLineRef;
        fn CTLineGetTypographicBounds(
            line: CTLineRef,
            ascent: *mut CGFloat,
            descent: *mut CGFloat,
            leading: *mut CGFloat,
        ) -> f64;
        fn CTLineDraw(line: CTLineRef, context: CGContextRef);
    }

    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGColorSpaceCreateDeviceRGB() -> CGColorSpaceRef;
        fn CGBitmapContextCreate(
            data: *mut c_void,
            width: usize,
            height: usize,
            bits_per_component: usize,
            bytes_per_row: usize,
            space: CGColorSpaceRef,
            bitmap_info: u32,
        ) -> CGContextRef;
        fn CGContextSetShouldAntialias(c: CGContextRef, should_antialias: bool);
        fn CGContextSetAllowsAntialiasing(c: CGContextRef, allows_antialiasing: bool);
        fn CGContextSetShouldSmoothFonts(c: CGContextRef, should_smooth_fonts: bool);
        fn CGContextSetAllowsFontSmoothing(c: CGContextRef, allows_font_smoothing: bool);
        fn CGContextSetShouldSubpixelPositionFonts(c: CGContextRef, should_subpixel: bool);
        fn CGContextSetAllowsFontSubpixelPositioning(c: CGContextRef, allows_subpixel: bool);
        fn CGContextSetTextMatrix(c: CGContextRef, t: CGAffineTransform);
        fn CGContextSetRGBFillColor(
            c: CGContextRef,
            red: CGFloat,
            green: CGFloat,
            blue: CGFloat,
            alpha: CGFloat,
        );
        fn CGContextSetTextPosition(c: CGContextRef, x: CGFloat, y: CGFloat);
    }

    /// Strict RAII wrapper guaranteeing `CFRelease` on every early return or unwind path.
    struct CfGuard(CFTypeRef);

    impl CfGuard {
        fn new(ptr: CFTypeRef) -> Option<Self> {
            if ptr.is_null() { None } else { Some(Self(ptr)) }
        }
    }

    impl Drop for CfGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` is a valid non-null CoreFoundation object owned by this guard.
                unsafe { CFRelease(self.0) };
            }
        }
    }

    fn make_ct_line(text: &str, attrs: CFDictionaryRef) -> Option<CfGuard> {
        // SAFETY: `text` is valid UTF-8 for `text.len()` bytes; `attrs` is a valid CFDictionaryRef.
        let cf_str = CfGuard::new(unsafe {
            CFStringCreateWithBytes(
                ptr::null(),
                text.as_ptr(),
                text.len() as isize,
                K_CF_STRING_ENCODING_UTF8,
                0,
            )
        })?;
        // SAFETY: `cf_str.0` and `attrs` are valid non-null CoreFoundation references.
        let attr_str =
            CfGuard::new(unsafe { CFAttributedStringCreate(ptr::null(), cf_str.0, attrs) })?;
        // SAFETY: `attr_str.0` is a valid non-null CFAttributedStringRef.
        CfGuard::new(unsafe { CTLineCreateWithAttributedString(attr_str.0) })
    }

    pub(super) fn rasterize(
        text: &str,
        max_logical_width: f32,
        scale_factor: f32,
    ) -> Option<RasterizedToastText> {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return None;
        }

        let sf = if scale_factor.is_finite() {
            scale_factor.clamp(1.0, 4.0)
        } else {
            1.0
        };
        let max_w_pt = if max_logical_width.is_finite() {
            max_logical_width.clamp(16.0, 2048.0)
        } else {
            320.0
        };

        let font_px = f64::from(TOAST_FONT_SIZE_PT * sf);
        let max_content_w_px = f64::from((max_w_pt - TOAST_PAD_X_PT * 2.0).max(8.0) * sf);

        // SAFETY: CoreText returns a retained system UI font (SF Pro + PingFang SC cascade).
        let font = CfGuard::new(unsafe {
            CTFontCreateUIFontForLanguage(K_CT_FONT_UI_FONT_SYSTEM, font_px, ptr::null())
        })?;

        // SAFETY: `kCTFontAttributeName`, `kCTForegroundColorFromContextAttributeName`, and
        // `kCFBooleanTrue` are immutable CoreText / CoreFoundation framework globals.
        let attrs = unsafe {
            let keys = [
                kCTFontAttributeName,
                kCTForegroundColorFromContextAttributeName,
            ];
            let values = [font.0, kCFBooleanTrue];
            CfGuard::new(CFDictionaryCreate(
                ptr::null(),
                keys.as_ptr(),
                values.as_ptr(),
                keys.len() as isize,
                &kCFTypeDictionaryKeyCallBacks as *const c_void,
                &kCFTypeDictionaryValueCallBacks as *const c_void,
            ))?
        };

        let mut line = make_ct_line(trimmed, attrs.0)?;
        let mut ascent: CGFloat = 0.0;
        let mut descent: CGFloat = 0.0;
        let mut leading: CGFloat = 0.0;
        // SAFETY: `line.0` is a valid non-null CTLineRef and output pointers are valid stack refs.
        let mut line_w =
            unsafe { CTLineGetTypographicBounds(line.0, &mut ascent, &mut descent, &mut leading) };

        if line_w > max_content_w_px {
            let ellipsis = make_ct_line("…", attrs.0);
            let token_ptr = ellipsis.as_ref().map_or(ptr::null(), |g| g.0);
            // SAFETY: `line.0` is a valid CTLineRef; `token_ptr` is null or a valid CTLineRef.
            if let Some(truncated) = CfGuard::new(unsafe {
                CTLineCreateTruncatedLine(
                    line.0,
                    max_content_w_px,
                    K_CT_LINE_TRUNCATION_END,
                    token_ptr,
                )
            }) {
                line = truncated;
                // SAFETY: `line.0` is the newly created valid CTLineRef.
                line_w = unsafe {
                    CTLineGetTypographicBounds(line.0, &mut ascent, &mut descent, &mut leading)
                };
            }
        }

        if !line_w.is_finite() || line_w <= 0.0 {
            return None;
        }
        let ascent = if ascent.is_finite() && ascent > 0.0 {
            ascent
        } else {
            font_px * 0.80
        };
        let descent = if descent.is_finite() && descent >= 0.0 {
            descent
        } else {
            font_px * 0.22
        };

        let pad_x_px = (TOAST_PAD_X_PT * sf).ceil() as usize;
        let pad_y_px = (TOAST_PAD_Y_PT * sf).ceil() as usize;
        let max_total_w_px = (max_w_pt * sf).ceil().max(16.0) as usize;
        let width_px = (line_w.ceil() as usize + pad_x_px * 2)
            .min(max_total_w_px)
            .clamp(1, 4096);
        let height_px = ((ascent + descent).ceil() as usize + pad_y_px * 2).clamp(1, 256);

        let mut rgba = vec![0u8; width_px * height_px * 4];
        // SAFETY: `CGColorSpaceCreateDeviceRGB` returns a newly created CGColorSpaceRef.
        let color_space = CfGuard::new(unsafe { CGColorSpaceCreateDeviceRGB() })?;
        let bitmap_info = K_CG_IMAGE_ALPHA_PREMULTIPLIED_LAST | K_CG_IMAGE_BYTE_ORDER_32_BIG;
        // SAFETY: `rgba` has exact capacity `width_px * height_px * 4` bytes and outlives `ctx`.
        let ctx_raw = unsafe {
            CGBitmapContextCreate(
                rgba.as_mut_ptr().cast::<c_void>(),
                width_px,
                height_px,
                8,
                width_px * 4,
                color_space.0,
                bitmap_info,
            )
        };
        let ctx = CfGuard::new(ctx_raw as CFTypeRef)?;

        let baseline_y = ((height_px as f64) - (ascent + descent)) * 0.5 + descent;

        // SAFETY: `ctx_raw` is a valid CGBitmapContext backing `rgba`; `line.0` is a valid CTLineRef.
        unsafe {
            CGContextSetAllowsAntialiasing(ctx_raw, true);
            CGContextSetShouldAntialias(ctx_raw, true);
            // Disable LCD subpixel font smoothing on transparent bitmap layers to prevent color fringe.
            CGContextSetAllowsFontSmoothing(ctx_raw, false);
            CGContextSetShouldSmoothFonts(ctx_raw, false);
            CGContextSetAllowsFontSubpixelPositioning(ctx_raw, true);
            CGContextSetShouldSubpixelPositionFonts(ctx_raw, true);
            CGContextSetTextMatrix(ctx_raw, CGAffineTransform::IDENTITY);
            CGContextSetRGBFillColor(ctx_raw, 1.0, 1.0, 1.0, 1.0);
            CGContextSetTextPosition(ctx_raw, pad_x_px as CGFloat, baseline_y);
            CTLineDraw(line.0, ctx_raw);
        }

        // Release CGContext BEFORE reading `rgba` so all rasterized pixels are guaranteed flushed.
        drop(ctx);

        // Normalize premultiplied white pixels to straight-alpha white `(255, 255, 255, a)` when
        // non-empty so callers inspecting RGBA or sampling `.a` see crisp coverage without halos.
        for px in rgba.as_chunks_mut::<4>().0 {
            if px[3] > 0 {
                px[0] = 255;
                px[1] = 255;
                px[2] = 255;
            } else {
                px[0] = 0;
                px[1] = 0;
                px[2] = 0;
            }
        }

        Some(RasterizedToastText {
            width_px: width_px as u32,
            height_px: height_px as u32,
            logical_width: width_px as f32 / sf,
            logical_height: height_px as f32 / sf,
            rgba,
        })
    }
}

/// Cross-platform zero-dependency 5x7 ASCII bitmap font rasterizer used on Linux & Windows
/// (and tested on all OSes).
pub(crate) mod ascii_bitmap {
    use super::{
        MSG_ANDROID_INJECT_EVENTS, MSG_DEVICE_DISCONNECTED, MSG_DEVICE_UNAUTHORIZED,
        MSG_GENERIC_FALLBACK, MSG_IOS_RUNNER_STARTING, MSG_IOS_UI_AUTOMATION,
        MSG_XCODE_PROVISIONING, RasterizedToastText,
    };

    const GLYPH_W: usize = 5;
    const GLYPH_H: usize = 7;
    const GLYPH_ADVANCE: usize = 6; // 5px glyph + 1px inter-char gap
    const PAD_DOTS_X: usize = 2;
    const PAD_DOTS_Y: usize = 2;

    /// Translates the canonical Chinese error notices into concise readable English for the
    /// ASCII-only bitmap fallback on Linux/Windows, and transliterates common CJK punctuation.
    fn to_ascii_display_text(text: &str) -> String {
        let trimmed = text.trim();
        let mapped = match trimmed {
            MSG_XCODE_PROVISIONING => "Sign into Xcode Apple ID for this iPhone",
            MSG_IOS_UI_AUTOMATION => "Enable UI Automation in iPhone Settings",
            MSG_IOS_RUNNER_STARTING => "iPhone control channel starting...",
            MSG_ANDROID_INJECT_EVENTS => "Enable USB Debugging (Security) on Android",
            MSG_DEVICE_UNAUTHORIZED => "Tap Trust / Allow USB Debugging on phone",
            MSG_DEVICE_DISCONNECTED => "Device disconnected - check USB cable",
            MSG_GENERIC_FALLBACK => "Input command failed",
            other => other,
        };
        let mut out = String::with_capacity(mapped.len());
        for ch in mapped.chars() {
            match ch {
                ' '..='~' => out.push(ch),
                '→' => out.push_str("->"),
                '…' => out.push_str("..."),
                '「' | '」' | '“' | '”' => out.push('\''),
                '（' => out.push('('),
                '）' => out.push(')'),
                '，' => out.push(','),
                '。' => out.push('.'),
                c if c.is_whitespace() => out.push(' '),
                _ => out.push('?'),
            }
        }
        out
    }

    /// Standard 5x7 bitmap glyphs for printable ASCII `0x20..=0x7E`.
    /// Each row uses bits 4..=0 (MSB on the left, LSB on the right).
    fn glyph_rows(ch: char) -> [u8; GLYPH_H] {
        match ch {
            ' ' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00],
            '!' => [0x04, 0x04, 0x04, 0x04, 0x04, 0x00, 0x04],
            '"' => [0x0A, 0x0A, 0x00, 0x00, 0x00, 0x00, 0x00],
            '#' => [0x0A, 0x1F, 0x0A, 0x0A, 0x1F, 0x0A, 0x00],
            '$' => [0x04, 0x0F, 0x14, 0x0E, 0x05, 0x1E, 0x04],
            '%' => [0x18, 0x19, 0x02, 0x04, 0x08, 0x13, 0x03],
            '&' => [0x0C, 0x12, 0x14, 0x08, 0x15, 0x12, 0x0D],
            '\'' => [0x04, 0x04, 0x00, 0x00, 0x00, 0x00, 0x00],
            '(' => [0x02, 0x04, 0x08, 0x08, 0x08, 0x04, 0x02],
            ')' => [0x08, 0x04, 0x02, 0x02, 0x02, 0x04, 0x08],
            '*' => [0x00, 0x0A, 0x04, 0x1F, 0x04, 0x0A, 0x00],
            '+' => [0x00, 0x04, 0x04, 0x1F, 0x04, 0x04, 0x00],
            ',' => [0x00, 0x00, 0x00, 0x00, 0x04, 0x04, 0x08],
            '-' => [0x00, 0x00, 0x00, 0x1F, 0x00, 0x00, 0x00],
            '.' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x06, 0x06],
            '/' => [0x01, 0x01, 0x02, 0x04, 0x08, 0x10, 0x10],
            '0' => [0x0E, 0x11, 0x13, 0x15, 0x19, 0x11, 0x0E],
            '1' => [0x04, 0x0C, 0x04, 0x04, 0x04, 0x04, 0x0E],
            '2' => [0x0E, 0x11, 0x01, 0x02, 0x04, 0x08, 0x1F],
            '3' => [0x1F, 0x02, 0x04, 0x02, 0x01, 0x11, 0x0E],
            '4' => [0x02, 0x06, 0x0A, 0x12, 0x1F, 0x02, 0x02],
            '5' => [0x1F, 0x10, 0x1E, 0x01, 0x01, 0x11, 0x0E],
            '6' => [0x06, 0x08, 0x10, 0x1E, 0x11, 0x11, 0x0E],
            '7' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x08, 0x08],
            '8' => [0x0E, 0x11, 0x11, 0x0E, 0x11, 0x11, 0x0E],
            '9' => [0x0E, 0x11, 0x11, 0x0F, 0x01, 0x02, 0x0C],
            ':' => [0x00, 0x06, 0x06, 0x00, 0x06, 0x06, 0x00],
            ';' => [0x00, 0x06, 0x06, 0x00, 0x06, 0x04, 0x08],
            '<' => [0x02, 0x04, 0x08, 0x10, 0x08, 0x04, 0x02],
            '=' => [0x00, 0x00, 0x1F, 0x00, 0x1F, 0x00, 0x00],
            '>' => [0x08, 0x04, 0x02, 0x01, 0x02, 0x04, 0x08],
            '?' => [0x0E, 0x11, 0x01, 0x02, 0x04, 0x00, 0x04],
            '@' => [0x0E, 0x11, 0x17, 0x15, 0x17, 0x10, 0x0E],
            'A' => [0x0E, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
            'B' => [0x1E, 0x11, 0x11, 0x1E, 0x11, 0x11, 0x1E],
            'C' => [0x0E, 0x11, 0x10, 0x10, 0x10, 0x11, 0x0E],
            'D' => [0x1E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x1E],
            'E' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x1F],
            'F' => [0x1F, 0x10, 0x10, 0x1E, 0x10, 0x10, 0x10],
            'G' => [0x0E, 0x11, 0x10, 0x17, 0x11, 0x11, 0x0F],
            'H' => [0x11, 0x11, 0x11, 0x1F, 0x11, 0x11, 0x11],
            'I' => [0x0E, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
            'J' => [0x07, 0x02, 0x02, 0x02, 0x12, 0x12, 0x0C],
            'K' => [0x11, 0x12, 0x14, 0x18, 0x14, 0x12, 0x11],
            'L' => [0x10, 0x10, 0x10, 0x10, 0x10, 0x10, 0x1F],
            'M' => [0x11, 0x1B, 0x15, 0x15, 0x11, 0x11, 0x11],
            'N' => [0x11, 0x19, 0x15, 0x13, 0x11, 0x11, 0x11],
            'O' => [0x0E, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
            'P' => [0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10, 0x10],
            'Q' => [0x0E, 0x11, 0x11, 0x11, 0x15, 0x12, 0x0D],
            'R' => [0x1E, 0x11, 0x11, 0x1E, 0x14, 0x12, 0x11],
            'S' => [0x0F, 0x10, 0x10, 0x0E, 0x01, 0x01, 0x1E],
            'T' => [0x1F, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
            'U' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x11, 0x0E],
            'V' => [0x11, 0x11, 0x11, 0x11, 0x11, 0x0A, 0x04],
            'W' => [0x11, 0x11, 0x11, 0x15, 0x15, 0x1B, 0x11],
            'X' => [0x11, 0x11, 0x0A, 0x04, 0x0A, 0x11, 0x11],
            'Y' => [0x11, 0x11, 0x0A, 0x04, 0x04, 0x04, 0x04],
            'Z' => [0x1F, 0x01, 0x02, 0x04, 0x08, 0x10, 0x1F],
            '[' => [0x0E, 0x08, 0x08, 0x08, 0x08, 0x08, 0x0E],
            '\\' => [0x10, 0x10, 0x08, 0x04, 0x02, 0x01, 0x01],
            ']' => [0x0E, 0x02, 0x02, 0x02, 0x02, 0x02, 0x0E],
            '^' => [0x04, 0x0A, 0x11, 0x00, 0x00, 0x00, 0x00],
            '_' => [0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x1F],
            '`' => [0x08, 0x04, 0x00, 0x00, 0x00, 0x00, 0x00],
            'a' => [0x00, 0x00, 0x0E, 0x01, 0x0F, 0x11, 0x0F],
            'b' => [0x10, 0x10, 0x1E, 0x11, 0x11, 0x11, 0x1E],
            'c' => [0x00, 0x00, 0x0E, 0x10, 0x10, 0x11, 0x0E],
            'd' => [0x01, 0x01, 0x0F, 0x11, 0x11, 0x11, 0x0F],
            'e' => [0x00, 0x00, 0x0E, 0x11, 0x1F, 0x10, 0x0E],
            'f' => [0x06, 0x08, 0x1E, 0x08, 0x08, 0x08, 0x08],
            'g' => [0x00, 0x0F, 0x11, 0x11, 0x0F, 0x01, 0x0E],
            'h' => [0x10, 0x10, 0x1E, 0x11, 0x11, 0x11, 0x11],
            'i' => [0x04, 0x00, 0x0C, 0x04, 0x04, 0x04, 0x0E],
            'j' => [0x02, 0x00, 0x06, 0x02, 0x02, 0x12, 0x0C],
            'k' => [0x10, 0x10, 0x12, 0x14, 0x18, 0x14, 0x12],
            'l' => [0x0C, 0x04, 0x04, 0x04, 0x04, 0x04, 0x0E],
            'm' => [0x00, 0x00, 0x1A, 0x15, 0x15, 0x15, 0x11],
            'n' => [0x00, 0x00, 0x1E, 0x11, 0x11, 0x11, 0x11],
            'o' => [0x00, 0x00, 0x0E, 0x11, 0x11, 0x11, 0x0E],
            'p' => [0x00, 0x1E, 0x11, 0x11, 0x1E, 0x10, 0x10],
            'q' => [0x00, 0x0F, 0x11, 0x11, 0x0F, 0x01, 0x01],
            'r' => [0x00, 0x00, 0x16, 0x19, 0x10, 0x10, 0x10],
            's' => [0x00, 0x00, 0x0F, 0x10, 0x0E, 0x01, 0x1E],
            't' => [0x08, 0x08, 0x1E, 0x08, 0x08, 0x09, 0x06],
            'u' => [0x00, 0x00, 0x11, 0x11, 0x11, 0x13, 0x0D],
            'v' => [0x00, 0x00, 0x11, 0x11, 0x11, 0x0A, 0x04],
            'w' => [0x00, 0x00, 0x11, 0x11, 0x15, 0x15, 0x0A],
            'x' => [0x00, 0x00, 0x11, 0x0A, 0x04, 0x0A, 0x11],
            'y' => [0x00, 0x11, 0x11, 0x11, 0x0F, 0x01, 0x0E],
            'z' => [0x00, 0x00, 0x1F, 0x02, 0x04, 0x08, 0x1F],
            '{' => [0x02, 0x04, 0x04, 0x08, 0x04, 0x04, 0x02],
            '|' => [0x04, 0x04, 0x04, 0x04, 0x04, 0x04, 0x04],
            '}' => [0x08, 0x04, 0x04, 0x02, 0x04, 0x04, 0x08],
            '~' => [0x00, 0x08, 0x15, 0x02, 0x00, 0x00, 0x00],
            _ => [0x0E, 0x11, 0x01, 0x02, 0x04, 0x00, 0x04],
        }
    }

    pub(crate) fn rasterize(
        text: &str,
        max_logical_width: f32,
        scale_factor: f32,
    ) -> Option<RasterizedToastText> {
        let ascii = to_ascii_display_text(text);
        let trimmed = ascii.trim();
        if trimmed.is_empty() {
            return None;
        }

        let sf = if scale_factor.is_finite() {
            scale_factor.clamp(1.0, 4.0)
        } else {
            1.0
        };
        let max_w_pt = if max_logical_width.is_finite() {
            max_logical_width.clamp(16.0, 2048.0)
        } else {
            320.0
        };

        // Render each bitmap dot at `dot_px` physical pixels (~10.5pt logical height at 2x,
        // 7pt at 1x) with crisp integer-pixel alignment and clean `...` truncation to `max_w_pt`.
        let dot_px = (sf * 1.4).round().clamp(1.0, 6.0) as usize;
        let max_dots_w = ((max_w_pt * sf).floor() as usize / dot_px).max(GLYPH_W + PAD_DOTS_X * 2);
        let avail_glyph_dots = max_dots_w.saturating_sub(PAD_DOTS_X * 2);
        let max_chars = ((avail_glyph_dots + 1) / GLYPH_ADVANCE).max(1);

        let mut chars: Vec<char> = trimmed.chars().collect();
        if chars.len() > max_chars {
            if max_chars > 3 {
                chars.truncate(max_chars - 3);
                chars.extend(['.', '.', '.']);
            } else {
                chars.truncate(max_chars);
            }
        }

        let text_dots_w = chars.len() * GLYPH_ADVANCE - 1;
        let width_px = (text_dots_w + PAD_DOTS_X * 2) * dot_px;
        let height_px = (GLYPH_H + PAD_DOTS_Y * 2) * dot_px;
        let mut rgba = vec![0u8; width_px * height_px * 4];

        for (ci, &ch) in chars.iter().enumerate() {
            let rows = glyph_rows(ch);
            let origin_dot_x = PAD_DOTS_X + ci * GLYPH_ADVANCE;
            for (ry, &bits) in rows.iter().enumerate() {
                for rx in 0..GLYPH_W {
                    if (bits & (1 << (GLYPH_W - 1 - rx))) != 0 {
                        let px_x0 = (origin_dot_x + rx) * dot_px;
                        let px_y0 = (PAD_DOTS_Y + ry) * dot_px;
                        for dy in 0..dot_px {
                            for dx in 0..dot_px {
                                let idx = ((px_y0 + dy) * width_px + (px_x0 + dx)) * 4;
                                rgba[idx] = 255;
                                rgba[idx + 1] = 255;
                                rgba[idx + 2] = 255;
                                rgba[idx + 3] = 255;
                            }
                        }
                    }
                }
            }
        }

        Some(RasterizedToastText {
            width_px: width_px as u32,
            height_px: height_px as u32,
            logical_width: width_px as f32 / sf,
            logical_height: height_px as f32 / sf,
            rgba,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::{
        MSG_ANDROID_INJECT_EVENTS, MSG_DEVICE_DISCONNECTED, MSG_DEVICE_UNAUTHORIZED,
        MSG_GENERIC_FALLBACK, MSG_IOS_RUNNER_STARTING, MSG_IOS_UI_AUTOMATION,
        MSG_XCODE_PROVISIONING, ascii_bitmap, format_input_error_notice,
        format_user_friendly_input_error, rasterize_toast_text,
    };
    use crate::client::InputErrorNotice;

    #[test]
    fn format_user_friendly_input_error_maps_all_six_categories_and_generic_fallback() {
        // 1. Xcode provisioning / signing / No Accounts / stale expired
        assert_eq!(
            format_user_friendly_input_error(
                "xcodebuild failed: No Accounts with App Store Connect access"
            ),
            MSG_XCODE_PROVISIONING
        );
        assert_eq!(
            format_user_friendly_input_error(
                "No profiles for 'dev.mgo.runner' were found: provisioning profile missing"
            ),
            MSG_XCODE_PROVISIONING
        );
        assert_eq!(
            format_user_friendly_input_error("Signing for MgoRunner requires a development team"),
            MSG_XCODE_PROVISIONING
        );
        assert_eq!(
            format_user_friendly_input_error("XCUITest runner profile is stale, expired"),
            MSG_XCODE_PROVISIONING
        );

        // 2. iOS Automation Mode / UI Automation
        assert_eq!(
            format_user_friendly_input_error(
                "XCUITest failed: Automation Mode requires user authorization"
            ),
            MSG_IOS_UI_AUTOMATION
        );
        assert_eq!(
            format_user_friendly_input_error("Please enable UI Automation in Developer Settings"),
            MSG_IOS_UI_AUTOMATION
        );
        assert_eq!(
            format_user_friendly_input_error("com.apple.dt.automationmode.writer denied"),
            MSG_IOS_UI_AUTOMATION
        );

        // 3. iOS XCUITest control runner starting / rebuilding
        assert_eq!(
            format_user_friendly_input_error("XCUITest channel not ready yet"),
            MSG_IOS_RUNNER_STARTING
        );
        assert_eq!(
            format_user_friendly_input_error("iOS control runner is starting"),
            MSG_IOS_RUNNER_STARTING
        );
        assert_eq!(
            format_user_friendly_input_error("rebuilding test bundle for iOS 17"),
            MSG_IOS_RUNNER_STARTING
        );

        // 4. Android INJECT_EVENTS / USB debugging (Security settings)
        assert_eq!(
            format_user_friendly_input_error(
                "java.lang.SecurityException: Injecting to another application requires INJECT_EVENTS permission"
            ),
            MSG_ANDROID_INJECT_EVENTS
        );
        assert_eq!(
            format_user_friendly_input_error(
                "Enable USB debugging (Security settings) in Developer Options"
            ),
            MSG_ANDROID_INJECT_EVENTS
        );

        // 5. Device unauthorized
        assert_eq!(
            format_user_friendly_input_error("adb: error: device unauthorized"),
            MSG_DEVICE_UNAUTHORIZED
        );

        // 6. Offline / disconnected
        assert_eq!(
            format_user_friendly_input_error("adb: error: device offline"),
            MSG_DEVICE_DISCONNECTED
        );
        assert_eq!(
            format_user_friendly_input_error("mirror transport disconnected by peer"),
            MSG_DEVICE_DISCONNECTED
        );

        // 7. Generic fallback (trimmed readable summary; never blank)
        assert_eq!(
            format_user_friendly_input_error("   Custom   backend   timeout \n second line  "),
            "Custom backend timeout"
        );
        let long_raw = "A".repeat(80);
        let formatted_long = format_user_friendly_input_error(&long_raw);
        assert!(formatted_long.ends_with('…'));
        assert!(formatted_long.chars().count() <= 48);
        assert_eq!(
            format_user_friendly_input_error("   \n\t  "),
            MSG_GENERIC_FALLBACK
        );
    }

    #[test]
    fn format_input_error_notice_checks_hint_and_code_when_message_is_generic() {
        let notice = InputErrorNotice {
            code: "STREAM_DISCONNECTED".to_string(),
            message: "failed".to_string(),
            hint: None,
            received_at_ms: 100,
            expires_at_ms: 4_100,
        };
        assert_eq!(format_input_error_notice(&notice), MSG_DEVICE_DISCONNECTED);

        let hint_notice = InputErrorNotice {
            code: "IOS_ERROR".to_string(),
            message: "tap failed".to_string(),
            hint: Some("Enable UI Automation in iPhone Settings".to_string()),
            received_at_ms: 100,
            expires_at_ms: 4_100,
        };
        assert_eq!(
            format_input_error_notice(&hint_notice),
            MSG_IOS_UI_AUTOMATION
        );
    }

    #[test]
    fn rasterizer_renders_chinese_and_ascii_with_nonzero_alpha_and_handles_edge_cases() {
        let zh = rasterize_toast_text(MSG_XCODE_PROVISIONING, 320.0, 2.0)
            .expect("Chinese error text must rasterize to a non-empty RGBA buffer");
        assert!(zh.width_px > 0 && zh.height_px > 0);
        assert_eq!(zh.rgba.len(), (zh.width_px * zh.height_px * 4) as usize);
        assert!(
            zh.logical_width <= 320.5,
            "logical_width {} exceeded max 320.0",
            zh.logical_width
        );
        let zh_lit_pixels = zh
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| px[3] > 0)
            .count();
        assert!(
            zh_lit_pixels > 20,
            "Chinese toast text must contain visible non-zero alpha pixels (got {zh_lit_pixels})"
        );

        let ascii = rasterize_toast_text("Enable USB Debugging", 280.0, 2.0)
            .expect("ASCII text must rasterize to a non-empty RGBA buffer");
        assert!(ascii.width_px > 0 && ascii.height_px > 0);
        assert_eq!(
            ascii.rgba.len(),
            (ascii.width_px * ascii.height_px * 4) as usize
        );
        let ascii_lit_pixels = ascii
            .rgba
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|px| px[3] > 0)
            .count();
        assert!(
            ascii_lit_pixels > 20,
            "ASCII toast text must contain visible non-zero alpha pixels (got {ascii_lit_pixels})"
        );

        // Empty / whitespace strings return None cleanly without crashing or leaking CF objects.
        assert!(rasterize_toast_text("", 240.0, 2.0).is_none());
        assert!(rasterize_toast_text("   \t\n ", 240.0, 2.0).is_none());

        // Very long string truncates cleanly within `max_logical_width` without crashing.
        let very_long = format!(
            "{} — {}",
            MSG_XCODE_PROVISIONING,
            "超长错误详情测试".repeat(12)
        );
        let capped = rasterize_toast_text(&very_long, 180.0, 2.0)
            .expect("long string must truncate cleanly");
        assert!(capped.width_px > 0 && capped.height_px > 0);
        assert!(
            capped.logical_width <= 181.0,
            "capped logical width {} exceeded max 180.0",
            capped.logical_width
        );
        assert!(capped.rgba.as_chunks::<4>().0.iter().any(|px| px[3] > 0));
    }

    #[test]
    fn ascii_fallback_rasterizer_produces_visible_pixels_and_respects_max_width() {
        let img = ascii_bitmap::rasterize(MSG_XCODE_PROVISIONING, 220.0, 2.0)
            .expect("ASCII fallback must rasterize canonical Chinese error notice");
        assert!(img.width_px > 0 && img.height_px > 0);
        assert_eq!(img.rgba.len(), (img.width_px * img.height_px * 4) as usize);
        assert!(img.logical_width <= 221.0);
        assert!(
            img.rgba
                .as_chunks::<4>()
                .0
                .iter()
                .filter(|px| px[3] > 0)
                .count()
                > 30
        );
        assert!(ascii_bitmap::rasterize("   ", 220.0, 2.0).is_none());
    }

    #[test]
    fn rasterizer_renders_glyphs_upright_top_to_bottom_for_wgpu_uv() {
        fn top_vs_bottom_alpha(img: &super::RasterizedToastText) -> (u64, u64) {
            let mid_y = (img.height_px / 2) as usize;
            let w = img.width_px as usize;
            let h = img.height_px as usize;
            let mut top_sum = 0u64;
            let mut bot_sum = 0u64;
            for y in 0..h {
                for x in 0..w {
                    let a = u64::from(img.rgba[(y * w + x) * 4 + 3]);
                    if y < mid_y {
                        top_sum += a;
                    } else {
                        bot_sum += a;
                    }
                }
            }
            (top_sum, bot_sum)
        }

        let t_img = rasterize_toast_text("TTTT", 200.0, 2.0).expect("rasterize TTTT");
        let (t_top, t_bot) = top_vs_bottom_alpha(&t_img);
        assert!(
            t_top > t_bot,
            "'TTTT' must be heavier in top rows (row 0 = top for wgpu UV): top={t_top}, bot={t_bot}"
        );

        let l_img = rasterize_toast_text("LLLL", 200.0, 2.0).expect("rasterize LLLL");
        let (l_top, l_bot) = top_vs_bottom_alpha(&l_img);
        assert!(
            l_bot > l_top,
            "'LLLL' must be heavier in bottom rows (row H-1 = bottom for wgpu UV): top={l_top}, bot={l_bot}"
        );
    }
}
