//! Verified scrcpy 5.0.1 wire protocol constants, packet encoders/decoders,
//! `adb devices -l` parser, and `uiautomator dump` XML parser.
//!
//! Protocol constants verified directly against `/opt/homebrew/share/scrcpy/scrcpy-server` (5.0.1):
//! - Server version arg: `"5.0.1"`
//! - Server options: `tunnel_forward=true`, `audio=false`, `control=true`, `video_codec=h264`,
//!   `send_device_meta=true`, `send_stream_meta=true`, `send_frame_meta=true`, `send_dummy_byte=true`
//! - `DEVICE_NAME_FIELD_LENGTH = 64`
//! - `Streamer.writeVideoHeader`: 4-byte BE codec id (`0x68323634` = "h264")
//! - `Streamer.writeSessionMeta`: 12-byte header with top bit `PACKET_FLAG_SESSION (1 << 63)` set:
//!   `[flags: u32 BE (bit 31 set)][width: u32 BE][height: u32 BE]`
//! - `Streamer.writeFrameMeta`: 12-byte header `[pts_and_flags: u64 BE][size: u32 BE]`
//!   - `PACKET_FLAG_CONFIG = 1 << 62` (`0x4000_0000_0000_0000`)
//!   - `PACKET_FLAG_KEY_FRAME = 1 << 61` (`0x2000_0000_0000_0000`)

use mgo_core::{ConnectionState, UiNode};

pub const SCRCPY_VERSION: &str = "5.0.1";
pub const SCRCPY_REMOTE_JAR_PATH: &str = "/data/local/tmp/mgo-scrcpy-server.jar";
pub const DEVICE_NAME_FIELD_LENGTH: usize = 64;
pub const VIDEO_CODEC_ID_H264: u32 = 0x6832_3634; // "h264"

pub const PACKET_FLAG_SESSION: u64 = 1u64 << 63;
pub const PACKET_FLAG_CONFIG: u64 = 1u64 << 62;
pub const PACKET_FLAG_KEY_FRAME: u64 = 1u64 << 61;

// ControlMessage types (client -> server) verified from ControlMessage.java in scrcpy 5.0.1
// (`/opt/homebrew/share/scrcpy/scrcpy-server`, git rev dc8a55a24c27ae78ae202b5a3288da681d0f141a):
// - TYPE_INJECT_KEYCODE      (0): [type:u8][action:u8][keycode:i32 BE][repeat:i32 BE][metastate:i32 BE] (14B)
// - TYPE_INJECT_TEXT         (1): [type:u8][len:u32 BE][utf8:len B] (max 300B per INJECT_TEXT_MAX_LENGTH)
// - TYPE_INJECT_TOUCH_EVENT  (2): [type:u8][action:u8][pointer_id:i64 BE][x:i32 BE][y:i32 BE]
//                                 [w:u16 BE][h:u16 BE][pressure:u16 BE][action_btn:i32 BE][buttons:i32 BE] (32B)
// - TYPE_INJECT_SCROLL_EVENT (3): [type:u8][x:i32 BE][y:i32 BE][w:u16 BE][h:u16 BE]
//                                 [hscroll:i16 BE fp][vscroll:i16 BE fp][buttons:i32 BE] (21B)
// - TYPE_GET_CLIPBOARD       (8): [type:u8][copy_key:u8] (2B)
// - TYPE_SET_CLIPBOARD       (9): [type:u8][seq:u64 BE][paste:u8][len:u32 BE][utf8:len B]
//                                 (server max 262_130B per CLIPBOARD_TEXT_MAX_LENGTH)
// - TYPE_START_APP          (16): [type:u8][len:u8][utf8:len B]
pub const CTRL_TYPE_INJECT_KEYCODE: u8 = 0;
pub const CTRL_TYPE_INJECT_TEXT: u8 = 1;
pub const CTRL_TYPE_INJECT_TOUCH_EVENT: u8 = 2;
pub const CTRL_TYPE_INJECT_SCROLL_EVENT: u8 = 3;
pub const CTRL_TYPE_GET_CLIPBOARD: u8 = 8;
pub const CTRL_TYPE_SET_CLIPBOARD: u8 = 9;
pub const CTRL_TYPE_START_APP: u8 = 16;

/// Verified `ControlMessageReader.INJECT_TEXT_MAX_LENGTH` in scrcpy 5.0.1.
pub const INJECT_TEXT_MAX_LENGTH: usize = 300;
/// Verified `ControlMessageReader.CLIPBOARD_TEXT_MAX_LENGTH` in scrcpy 5.0.1 (`262144 - 14`).
pub const CLIPBOARD_TEXT_MAX_LENGTH: usize = 262_130;
/// Conservative mgo safety cap (64 KiB) for clipboard text injection.
pub const SAFE_CLIPBOARD_TEXT_MAX_BYTES: usize = 65_536;

// DeviceMessage types (server -> client) verified from DeviceMessage.java in scrcpy 5.0.1
pub const DEV_MSG_TYPE_CLIPBOARD: u8 = 0;
pub const DEV_MSG_TYPE_ACK_CLIPBOARD: u8 = 1;
pub const DEV_MSG_TYPE_UHID_OUTPUT: u8 = 2;

// Android MotionEvent / KeyEvent action constants
pub const AMOTION_EVENT_ACTION_DOWN: u8 = 0;
pub const AMOTION_EVENT_ACTION_UP: u8 = 1;
pub const AMOTION_EVENT_ACTION_MOVE: u8 = 2;
pub const AKEY_EVENT_ACTION_DOWN: u8 = 0;
pub const AKEY_EVENT_ACTION_UP: u8 = 1;
pub const POINTER_ID_GENERIC_FINGER: i64 = -2;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum VideoHeaderPacket {
    SessionMeta {
        width: u32,
        height: u32,
        flags: u32,
    },
    FrameMeta {
        pts: u64,
        is_config: bool,
        is_keyframe: bool,
        payload_size: u32,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum DeviceMessage {
    Clipboard(String),
    AckClipboard(u64),
    UhidOutput { id: u16, data: Vec<u8> },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedAdbDevice {
    pub serial: String,
    pub state: ConnectionState,
    pub model: String,
    pub raw_state: String,
}

pub fn build_scrcpy_server_args(scid: u32, max_size: u32, max_fps: u32) -> Vec<String> {
    vec![
        format!("CLASSPATH={SCRCPY_REMOTE_JAR_PATH}"),
        "app_process".to_string(),
        "/".to_string(),
        "com.genymobile.scrcpy.Server".to_string(),
        SCRCPY_VERSION.to_string(),
        format!("scid={scid:08x}"),
        "tunnel_forward=true".to_string(),
        "audio=false".to_string(),
        "control=true".to_string(),
        "video_codec=h264".to_string(),
        format!("max_size={max_size}"),
        format!("max_fps={max_fps}"),
        "video_codec_options=i-frame-interval:int=2,repeat-previous-frame-after:long=500000"
            .to_string(),
        "send_device_meta=true".to_string(),
        "send_stream_meta=true".to_string(),
        "send_frame_meta=true".to_string(),
        "send_dummy_byte=true".to_string(),
        "cleanup=true".to_string(),
    ]
}

pub fn parse_device_meta_name(buf: &[u8; DEVICE_NAME_FIELD_LENGTH]) -> String {
    let end = buf.iter().position(|&b| b == 0).unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[..end]).trim().to_string()
}

pub fn parse_video_packet_header(header: &[u8; 12]) -> VideoHeaderPacket {
    let first_u64 = u64::from_be_bytes([
        header[0], header[1], header[2], header[3], header[4], header[5], header[6], header[7],
    ]);
    if (first_u64 & PACKET_FLAG_SESSION) != 0 {
        let flags = u32::from_be_bytes([header[0], header[1], header[2], header[3]]);
        let width = u32::from_be_bytes([header[4], header[5], header[6], header[7]]);
        let height = u32::from_be_bytes([header[8], header[9], header[10], header[11]]);
        VideoHeaderPacket::SessionMeta {
            width,
            height,
            flags,
        }
    } else {
        let is_config = (first_u64 & PACKET_FLAG_CONFIG) != 0;
        let is_keyframe = (first_u64 & PACKET_FLAG_KEY_FRAME) != 0;
        let pts = first_u64 & !(PACKET_FLAG_SESSION | PACKET_FLAG_CONFIG | PACKET_FLAG_KEY_FRAME);
        let payload_size = u32::from_be_bytes([header[8], header[9], header[10], header[11]]);
        VideoHeaderPacket::FrameMeta {
            pts,
            is_config,
            is_keyframe,
            payload_size,
        }
    }
}

/// Encodes `TYPE_INJECT_TOUCH_EVENT` (32 bytes) per scrcpy 5.0.1 `ControlMessageReader`.
#[allow(clippy::too_many_arguments)]
pub fn encode_inject_touch(
    action: u8,
    pointer_id: i64,
    x: i32,
    y: i32,
    width: u16,
    height: u16,
    pressure_u16: u16,
    action_button: i32,
    buttons: i32,
) -> [u8; 32] {
    let mut buf = [0u8; 32];
    buf[0] = CTRL_TYPE_INJECT_TOUCH_EVENT;
    buf[1] = action;
    buf[2..10].copy_from_slice(&pointer_id.to_be_bytes());
    buf[10..14].copy_from_slice(&x.to_be_bytes());
    buf[14..18].copy_from_slice(&y.to_be_bytes());
    buf[18..20].copy_from_slice(&width.to_be_bytes());
    buf[20..22].copy_from_slice(&height.to_be_bytes());
    buf[22..24].copy_from_slice(&pressure_u16.to_be_bytes());
    buf[24..28].copy_from_slice(&action_button.to_be_bytes());
    buf[28..32].copy_from_slice(&buttons.to_be_bytes());
    buf
}

/// Converts a normalized scroll delta in `[-1.0, 1.0]` to scrcpy 5.0.1's signed
/// 16-bit fixed-point encoding (inverse of `Binary.i16FixedPointToFloat`):
/// - `NaN` -> `0`
/// - `<= -1.0` -> `i16::MIN` (`-32768`, `-0x8000`; server decodes `-1.0f * 16.0f`)
/// - `>= +1.0` -> `i16::MAX` (`+32767`, `0x7fff`; server decodes `+1.0f * 16.0f`)
/// - intermediate values -> `round(clamped * 32768.0)` clamped to `i16::MIN..=i16::MAX`
pub fn float_to_i16_fixed_point(value: f32) -> i16 {
    if value.is_nan() {
        return 0;
    }
    let clamped = value.clamp(-1.0, 1.0);
    let scaled = (clamped * 32768.0f32).round() as i32;
    scaled.clamp(i16::MIN as i32, i16::MAX as i32) as i16
}

/// Encodes `TYPE_INJECT_SCROLL_EVENT` (21 bytes) verified against scrcpy 5.0.1
/// `ControlMessageReader.parseInjectScrollEvent`:
/// - `[0]`      type = `3` (`CTRL_TYPE_INJECT_SCROLL_EVENT`)
/// - `[1..5]`   position.x (`i32 BE`)
/// - `[5..9]`   position.y (`i32 BE`)
/// - `[9..11]`  screen_width (`u16 BE`)
/// - `[11..13]` screen_height (`u16 BE`)
/// - `[13..15]` hscroll (`i16 BE` fixed-point in `[-1.0, 1.0]`; server multiplies by `16.0f`)
/// - `[15..17]` vscroll (`i16 BE` fixed-point in `[-1.0, 1.0]`; server multiplies by `16.0f`)
/// - `[17..21]` buttons (`i32 BE`)
pub fn encode_inject_scroll_event(
    x: i32,
    y: i32,
    screen_width: u16,
    screen_height: u16,
    hscroll: f32,
    vscroll: f32,
    buttons: i32,
) -> [u8; 21] {
    let mut buf = [0u8; 21];
    buf[0] = CTRL_TYPE_INJECT_SCROLL_EVENT;
    buf[1..5].copy_from_slice(&x.to_be_bytes());
    buf[5..9].copy_from_slice(&y.to_be_bytes());
    buf[9..11].copy_from_slice(&screen_width.to_be_bytes());
    buf[11..13].copy_from_slice(&screen_height.to_be_bytes());
    buf[13..15].copy_from_slice(&float_to_i16_fixed_point(hscroll).to_be_bytes());
    buf[15..17].copy_from_slice(&float_to_i16_fixed_point(vscroll).to_be_bytes());
    buf[17..21].copy_from_slice(&buttons.to_be_bytes());
    buf
}

/// Encodes `TYPE_INJECT_KEYCODE` (14 bytes) per scrcpy 5.0.1 `ControlMessageReader.parseInjectKeycode`:
/// `[type=0:u8][action:u8][keycode:i32 BE][repeat:i32 BE][metastate:i32 BE]`.
pub fn encode_inject_keycode(action: u8, keycode: u32, repeat: u32, metastate: u32) -> [u8; 14] {
    let mut buf = [0u8; 14];
    buf[0] = CTRL_TYPE_INJECT_KEYCODE;
    buf[1] = action;
    buf[2..6].copy_from_slice(&keycode.to_be_bytes());
    buf[6..10].copy_from_slice(&repeat.to_be_bytes());
    buf[10..14].copy_from_slice(&metastate.to_be_bytes());
    buf
}

/// Encodes `TYPE_INJECT_TEXT` (`1 + 4 + utf8.len()` bytes) per scrcpy 5.0.1.
pub fn encode_inject_text(text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    let mut buf = Vec::with_capacity(5 + bytes.len());
    buf.push(CTRL_TYPE_INJECT_TEXT);
    buf.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
    buf.extend_from_slice(bytes);
    buf
}

/// Encodes `TYPE_SET_CLIPBOARD` (`1 + 8 + 1 + 4 + utf8.len()` bytes) per scrcpy 5.0.1.
pub fn encode_set_clipboard(sequence: u64, paste: bool, text: &str) -> Vec<u8> {
    let bytes = text.as_bytes();
    let mut buf = Vec::with_capacity(14 + bytes.len());
    buf.push(CTRL_TYPE_SET_CLIPBOARD);
    buf.extend_from_slice(&sequence.to_be_bytes());
    buf.push(u8::from(paste));
    buf.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
    buf.extend_from_slice(bytes);
    buf
}

/// Encodes `TYPE_GET_CLIPBOARD` (2 bytes) per scrcpy 5.0.1.
pub fn encode_get_clipboard(copy_key: u8) -> [u8; 2] {
    [CTRL_TYPE_GET_CLIPBOARD, copy_key]
}

/// Encodes `TYPE_START_APP` (`1 + 1 + utf8.len()` bytes) per scrcpy 5.0.1.
pub fn encode_start_app(app_name: &str) -> Result<Vec<u8>, String> {
    let bytes = app_name.as_bytes();
    if bytes.len() > 255 {
        return Err("app name exceeds 255 bytes".to_string());
    }
    let mut buf = Vec::with_capacity(2 + bytes.len());
    buf.push(CTRL_TYPE_START_APP);
    buf.push(bytes.len() as u8);
    buf.extend_from_slice(bytes);
    Ok(buf)
}

/// Maps common key names (case-insensitive, optional `KEYCODE_` prefix) to
/// Android `KeyEvent.KEYCODE_*` integers. Returns `0` (`KEYCODE_UNKNOWN`) for
/// unrecognized keys so callers can fail closed.
pub fn map_key_to_android_keycode(key: &str) -> u32 {
    let normalized = key.trim().to_ascii_lowercase();
    let k = normalized.strip_prefix("keycode_").unwrap_or(&normalized);
    match k {
        "home" => 3,
        "back" | "escape" | "esc" => 4,
        "up" | "arrowup" | "arrow_up" | "dpad_up" => 19,
        "down" | "arrowdown" | "arrow_down" | "dpad_down" => 20,
        "left" | "arrowleft" | "arrow_left" | "dpad_left" => 21,
        "right" | "arrowright" | "arrow_right" | "dpad_right" => 22,
        "center" | "dpad_center" => 23,
        "volumeup" | "volume_up" | "vol_up" => 24,
        "volumedown" | "volume_down" | "vol_down" => 25,
        "power" => 26,
        "tab" => 61,
        "space" => 62,
        "enter" | "return" => 66,
        "backspace" | "del" => 67,
        "menu" => 82,
        "search" => 84,
        "pageup" | "page_up" => 92,
        "pagedown" | "page_down" => 93,
        "delete" | "forward_del" | "forwarddelete" | "forward_delete" => 112,
        "move_home" => 122,
        "end" | "move_end" => 123,
        "mute" | "volume_mute" | "volumemute" => 164,
        "recent" | "recents" | "recentapps" | "recent_apps" | "app_switch" | "appswitch"
        | "app_switcher" | "appswitcher" | "overview" | "multitask" => 187,
        "sleep" => 223,
        "wake" | "wakeup" | "wake_up" => 224,
        other => other
            .parse::<u32>()
            .ok()
            .filter(|&c| c > 0 && c <= i32::MAX as u32)
            .unwrap_or(0),
    }
}

/// Parses `adb devices -l` output and distinguishes `device` (Ready) vs `unauthorized` vs `offline`.
pub fn parse_adb_devices_output(stdout: &str) -> Vec<ParsedAdbDevice> {
    let mut devices = Vec::new();
    for line in stdout.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with("List of devices") || trimmed.starts_with('*')
        {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let Some(serial) = parts.next() else {
            continue;
        };
        let Some(raw_state) = parts.next() else {
            continue;
        };
        let state = match raw_state {
            "device" => ConnectionState::Ready,
            "unauthorized" => ConnectionState::Unauthorized,
            "offline" => ConnectionState::Offline,
            _ => ConnectionState::Unavailable,
        };
        let mut model = serial.to_string();
        for tok in parts {
            if let Some(m) = tok.strip_prefix("model:") {
                model = m.replace('_', " ");
            }
        }
        devices.push(ParsedAdbDevice {
            serial: serial.to_string(),
            state,
            model,
            raw_state: raw_state.to_string(),
        });
    }
    devices
}

/// Parses `uiautomator dump` XML `<node ... />` elements into structured `UiNode`s.
pub fn parse_uiautomator_xml(xml: &str) -> Vec<UiNode> {
    let mut nodes = Vec::new();
    let mut rest = xml;
    while let Some(pos) = rest.find("<node ") {
        rest = &rest[pos + 6..];
        let Some(end) = rest.find('>') else {
            break;
        };
        let attrs = &rest[..end];
        rest = &rest[end + 1..];

        let id = extract_xml_attr(attrs, "resource-id").unwrap_or_default();
        let text = extract_xml_attr(attrs, "text").unwrap_or_default();
        let class_name = extract_xml_attr(attrs, "class").unwrap_or_default();
        let clickable = extract_xml_attr(attrs, "clickable")
            .map(|v| v == "true")
            .unwrap_or(false);
        let bounds = extract_xml_attr(attrs, "bounds")
            .and_then(|b| parse_android_bounds(&b))
            .unwrap_or([0, 0, 0, 0]);

        if !id.is_empty() || !text.is_empty() || clickable {
            nodes.push(UiNode {
                id,
                text,
                class_name,
                bounds,
                clickable,
            });
        }
    }
    nodes
}

fn extract_xml_attr(attrs: &str, name: &str) -> Option<String> {
    let needle = format!("{name}=\"");
    let start = attrs.find(&needle)? + needle.len();
    let tail = &attrs[start..];
    let end = tail.find('"')?;
    Some(tail[..end].to_string())
}

fn parse_android_bounds(raw: &str) -> Option<[i32; 4]> {
    // Format: "[x1,y1][x2,y2]"
    let trimmed = raw.strip_prefix('[')?.strip_suffix(']')?;
    let (a, b) = trimmed.split_once("][")?;
    let (x1, y1) = a.split_once(',')?;
    let (x2, y2) = b.split_once(',')?;
    Some([
        x1.parse().ok()?,
        y1.parse().ok()?,
        x2.parse().ok()?,
        y2.parse().ok()?,
    ])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_adb_devices_states_truthfully() {
        let sample = "\
List of devices attached
emulator-5554          device product:sdk_gphone64 model:Pixel_8_Pro transport_id:1
R5CW10ABCD             unauthorized usb:1-1 transport_id:2
192.168.1.20:5555      offline transport_id:3
";
        let parsed = parse_adb_devices_output(sample);
        assert_eq!(parsed.len(), 3);
        assert_eq!(parsed[0].state, ConnectionState::Ready);
        assert_eq!(parsed[0].model, "Pixel 8 Pro");
        assert_eq!(parsed[1].state, ConnectionState::Unauthorized);
        assert_eq!(parsed[2].state, ConnectionState::Offline);
    }

    #[test]
    fn parses_scrcpy_501_session_and_frame_headers() {
        // SessionMeta: flags=0x80000001, width=1080, height=2400
        let mut h = [0u8; 12];
        h[0..4].copy_from_slice(&0x8000_0001u32.to_be_bytes());
        h[4..8].copy_from_slice(&1080u32.to_be_bytes());
        h[8..12].copy_from_slice(&2400u32.to_be_bytes());
        assert_eq!(
            parse_video_packet_header(&h),
            VideoHeaderPacket::SessionMeta {
                width: 1080,
                height: 2400,
                flags: 0x8000_0001
            }
        );

        // Config packet: PACKET_FLAG_CONFIG (1 << 62)
        let mut c = [0u8; 12];
        c[0..8].copy_from_slice(&PACKET_FLAG_CONFIG.to_be_bytes());
        c[8..12].copy_from_slice(&42u32.to_be_bytes());
        assert_eq!(
            parse_video_packet_header(&c),
            VideoHeaderPacket::FrameMeta {
                pts: 0,
                is_config: true,
                is_keyframe: false,
                payload_size: 42
            }
        );

        // Keyframe packet: PACKET_FLAG_KEY_FRAME (1 << 61) | pts=12345
        let mut k = [0u8; 12];
        k[0..8].copy_from_slice(&(PACKET_FLAG_KEY_FRAME | 12345).to_be_bytes());
        k[8..12].copy_from_slice(&5000u32.to_be_bytes());
        assert_eq!(
            parse_video_packet_header(&k),
            VideoHeaderPacket::FrameMeta {
                pts: 12345,
                is_config: false,
                is_keyframe: true,
                payload_size: 5000
            }
        );
    }

    #[test]
    fn encodes_scrcpy_501_control_packets() {
        let touch = encode_inject_touch(
            AMOTION_EVENT_ACTION_DOWN,
            POINTER_ID_GENERIC_FINGER,
            120,
            340,
            1080,
            2400,
            0xffff,
            0,
            0,
        );
        assert_eq!(touch.len(), 32);
        assert_eq!(touch[0], CTRL_TYPE_INJECT_TOUCH_EVENT);

        let key = encode_inject_keycode(AKEY_EVENT_ACTION_DOWN, 3, 0, 0);
        assert_eq!(key.len(), 14);
        assert_eq!(key[0], CTRL_TYPE_INJECT_KEYCODE);

        let clip = encode_set_clipboard(7, true, "hello");
        assert_eq!(clip[0], CTRL_TYPE_SET_CLIPBOARD);
        assert_eq!(u64::from_be_bytes(clip[1..9].try_into().unwrap()), 7);
        assert_eq!(clip[9], 1);
        assert_eq!(u32::from_be_bytes(clip[10..14].try_into().unwrap()), 5);
        assert_eq!(&clip[14..], b"hello");

        let scroll = encode_inject_scroll_event(100, 200, 1080, 2400, 0.5, -1.0, 0);
        assert_eq!(scroll.len(), 21);
        assert_eq!(scroll[0], CTRL_TYPE_INJECT_SCROLL_EVENT);
        assert_eq!(i16::from_be_bytes([scroll[13], scroll[14]]), 0x4000);
        assert_eq!(i16::from_be_bytes([scroll[15], scroll[16]]), i16::MIN);
    }

    #[test]
    fn parses_uiautomator_xml_nodes() {
        let xml = r#"<hierarchy><node index="0" text="Submit" resource-id="com.demo:id/btn" class="android.widget.Button" clickable="true" bounds="[10,20][110,80]" /></hierarchy>"#;
        let nodes = parse_uiautomator_xml(xml);
        assert_eq!(nodes.len(), 1);
        assert_eq!(nodes[0].text, "Submit");
        assert_eq!(nodes[0].bounds, [10, 20, 110, 80]);
        assert!(nodes[0].clickable);
    }

    #[test]
    fn builds_scrcpy_501_server_args_with_keyframe_and_repeat_options() {
        let args = build_scrcpy_server_args(0x1234_abcd, 0, 30);
        assert!(args.iter().any(|a| a == "5.0.1"));
        assert!(args.iter().any(|a| a == "scid=1234abcd"));
        assert!(args.iter().any(|a| a == "max_size=0"));
        assert!(args.iter().any(|a| a == "max_fps=30"));
        assert!(
            args.iter().any(|a| {
                a == "video_codec_options=i-frame-interval:int=2,repeat-previous-frame-after:long=500000"
            })
        );
    }
}
