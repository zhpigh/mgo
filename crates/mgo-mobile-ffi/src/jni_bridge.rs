//! Zero-dependency Android JNI bridge wrapping the panic-safe `mgo_mobile_*` C-ABI
//! functions for `dev.mgo.app.MgoNativeBridge`.
//!
//! Uses JNI UTF-16 functions (`NewString`, `GetStringLength`, `GetStringChars`,
//! `ReleaseStringChars`) rather than Java Modified UTF-8 (CESU-8) so supplementary
//! Unicode characters (emoji, astral CJK) and arbitrary UTF-8 strings round-trip
//! with 100% fidelity across the JNI boundary.
//!
//! Standard JNI `JNINativeInterface` vtable slots (JNI Specification §4):
//! - `NewString` = slot 163
//! - `GetStringLength` = slot 164
//! - `GetStringChars` = slot 165
//! - `ReleaseStringChars` = slot 166

#![cfg(target_os = "android")]

use crate::{
    MgoMobileHandle, mgo_mobile_base_url, mgo_mobile_discover_peers_json,
    mgo_mobile_human_takeover_json, mgo_mobile_pair_confirm_json, mgo_mobile_send_action_json,
    mgo_mobile_start, mgo_mobile_stop, mgo_mobile_string_free,
};
use std::ffi::{CStr, CString, c_char, c_void};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;

type JniEnvPtr = *mut *const *const c_void;
type JClass = *mut c_void;
type JString = *mut c_void;
type JLong = i64;
type JSize = i32;
type JBoolean = u8;

const JNI_NEW_STRING_INDEX: usize = 163;
const JNI_GET_STRING_LENGTH_INDEX: usize = 164;
const JNI_GET_STRING_CHARS_INDEX: usize = 165;
const JNI_RELEASE_STRING_CHARS_INDEX: usize = 166;

type NewStringFn = unsafe extern "C" fn(JniEnvPtr, *const u16, JSize) -> JString;
type GetStringLengthFn = unsafe extern "C" fn(JniEnvPtr, JString) -> JSize;
type GetStringCharsFn = unsafe extern "C" fn(JniEnvPtr, JString, *mut JBoolean) -> *const u16;
type ReleaseStringCharsFn = unsafe extern "C" fn(JniEnvPtr, JString, *const u16);

unsafe fn jni_new_string_from_utf8(env: JniEnvPtr, s: &str) -> JString {
    if env.is_null() {
        return ptr::null_mut();
    }
    let table = unsafe { *env };
    if table.is_null() {
        return ptr::null_mut();
    }
    let utf16: Vec<u16> = s.encode_utf16().collect();
    let Ok(len) = JSize::try_from(utf16.len()) else {
        return ptr::null_mut();
    };
    let fn_ptr = unsafe { *table.add(JNI_NEW_STRING_INDEX) };
    let func: NewStringFn = unsafe { std::mem::transmute(fn_ptr) };
    unsafe { func(env, utf16.as_ptr(), len) }
}

/// Converts a Java `jstring` (UTF-16) to a standard Rust `CString` (UTF-8),
/// returning `Ok(None)` for null `jstring` and `Err(())` for invalid surrogates or NUL bytes.
unsafe fn jni_jstring_to_cstring(env: JniEnvPtr, jstr: JString) -> Result<Option<CString>, ()> {
    if jstr.is_null() {
        return Ok(None);
    }
    if env.is_null() {
        return Err(());
    }
    let table = unsafe { *env };
    if table.is_null() {
        return Err(());
    }
    let get_len: GetStringLengthFn =
        unsafe { std::mem::transmute(*table.add(JNI_GET_STRING_LENGTH_INDEX)) };
    let get_chars: GetStringCharsFn =
        unsafe { std::mem::transmute(*table.add(JNI_GET_STRING_CHARS_INDEX)) };
    let rel_chars: ReleaseStringCharsFn =
        unsafe { std::mem::transmute(*table.add(JNI_RELEASE_STRING_CHARS_INDEX)) };

    let len = unsafe { get_len(env, jstr) };
    if len < 0 {
        return Err(());
    }
    let chars = unsafe { get_chars(env, jstr, ptr::null_mut()) };
    if chars.is_null() {
        return Err(());
    }
    let slice = unsafe { std::slice::from_raw_parts(chars, len as usize) };
    let decoded = String::from_utf16(slice);
    unsafe { rel_chars(env, jstr, chars) };

    let rust_str = decoded.map_err(|_| ())?;
    CString::new(rust_str).map(Some).map_err(|_| ())
}

unsafe fn take_owned_c_string_to_jstring(env: JniEnvPtr, owned: *mut c_char) -> JString {
    if owned.is_null() {
        return ptr::null_mut();
    }
    let out = match unsafe { CStr::from_ptr(owned) }.to_str() {
        Ok(utf8) => unsafe { jni_new_string_from_utf8(env, utf8) },
        Err(_) => ptr::null_mut(),
    };
    unsafe { mgo_mobile_string_free(owned) };
    out
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn Java_dev_mgo_app_MgoNativeBridge_nativeStart(
    env: JniEnvPtr,
    _class: JClass,
    config_json: JString,
) -> JLong {
    catch_unwind(AssertUnwindSafe(|| {
        let cfg = match unsafe { jni_jstring_to_cstring(env, config_json) } {
            Ok(c) => c,
            Err(()) => return 0,
        };
        let ptr = cfg.as_ref().map_or(ptr::null(), |c| c.as_ptr());
        let handle = unsafe { mgo_mobile_start(ptr) };
        handle as usize as JLong
    }))
    .unwrap_or(0)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn Java_dev_mgo_app_MgoNativeBridge_nativeStop(
    _env: JniEnvPtr,
    _class: JClass,
    handle: JLong,
) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        if handle != 0 {
            unsafe { mgo_mobile_stop(handle as usize as *mut MgoMobileHandle) };
        }
    }));
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn Java_dev_mgo_app_MgoNativeBridge_nativeBaseUrl(
    env: JniEnvPtr,
    _class: JClass,
    handle: JLong,
) -> JString {
    catch_unwind(AssertUnwindSafe(|| {
        let owned = unsafe { mgo_mobile_base_url(handle as usize as *const MgoMobileHandle) };
        unsafe { take_owned_c_string_to_jstring(env, owned) }
    }))
    .unwrap_or(ptr::null_mut())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn Java_dev_mgo_app_MgoNativeBridge_nativeDiscoverPeersJson(
    env: JniEnvPtr,
    _class: JClass,
    handle: JLong,
) -> JString {
    catch_unwind(AssertUnwindSafe(|| {
        let owned =
            unsafe { mgo_mobile_discover_peers_json(handle as usize as *const MgoMobileHandle) };
        unsafe { take_owned_c_string_to_jstring(env, owned) }
    }))
    .unwrap_or(ptr::null_mut())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn Java_dev_mgo_app_MgoNativeBridge_nativePairConfirmJson(
    env: JniEnvPtr,
    _class: JClass,
    handle: JLong,
    peer_url: JString,
    code: JString,
) -> JString {
    catch_unwind(AssertUnwindSafe(|| {
        let url_c = match unsafe { jni_jstring_to_cstring(env, peer_url) } {
            Ok(Some(c)) => c,
            _ => {
                return unsafe {
                    jni_new_string_from_utf8(
                        env,
                        r#"{"ok":false,"code":"INVALID_INPUT","error":"invalid peer_url UTF-16 string"}"#,
                    )
                };
            }
        };
        let code_c = match unsafe { jni_jstring_to_cstring(env, code) } {
            Ok(Some(c)) => c,
            _ => {
                return unsafe {
                    jni_new_string_from_utf8(
                        env,
                        r#"{"ok":false,"code":"INVALID_INPUT","error":"invalid code UTF-16 string"}"#,
                    )
                };
            }
        };
        let owned = unsafe {
            mgo_mobile_pair_confirm_json(
                handle as usize as *const MgoMobileHandle,
                url_c.as_ptr(),
                code_c.as_ptr(),
            )
        };
        unsafe { take_owned_c_string_to_jstring(env, owned) }
    }))
    .unwrap_or(ptr::null_mut())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn Java_dev_mgo_app_MgoNativeBridge_nativeSendActionJson(
    env: JniEnvPtr,
    _class: JClass,
    handle: JLong,
    session_id: JString,
    action_json: JString,
) -> JString {
    catch_unwind(AssertUnwindSafe(|| {
        let sid_c = match unsafe { jni_jstring_to_cstring(env, session_id) } {
            Ok(Some(c)) => c,
            _ => {
                return unsafe {
                    jni_new_string_from_utf8(
                        env,
                        r#"{"ok":false,"code":"INVALID_INPUT","error":"invalid session_id UTF-16 string"}"#,
                    )
                };
            }
        };
        let action_c = match unsafe { jni_jstring_to_cstring(env, action_json) } {
            Ok(Some(c)) => c,
            _ => {
                return unsafe {
                    jni_new_string_from_utf8(
                        env,
                        r#"{"ok":false,"code":"INVALID_INPUT","error":"invalid action_json UTF-16 string"}"#,
                    )
                };
            }
        };
        let owned = unsafe {
            mgo_mobile_send_action_json(
                handle as usize as *const MgoMobileHandle,
                sid_c.as_ptr(),
                action_c.as_ptr(),
            )
        };
        unsafe { take_owned_c_string_to_jstring(env, owned) }
    }))
    .unwrap_or(ptr::null_mut())
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn Java_dev_mgo_app_MgoNativeBridge_nativeHumanTakeoverJson(
    env: JniEnvPtr,
    _class: JClass,
    handle: JLong,
    session_id: JString,
) -> JString {
    catch_unwind(AssertUnwindSafe(|| {
        let sid_c = match unsafe { jni_jstring_to_cstring(env, session_id) } {
            Ok(Some(c)) => c,
            _ => {
                return unsafe {
                    jni_new_string_from_utf8(
                        env,
                        r#"{"ok":false,"code":"INVALID_INPUT","error":"invalid session_id UTF-16 string"}"#,
                    )
                };
            }
        };
        let owned = unsafe {
            mgo_mobile_human_takeover_json(
                handle as usize as *const MgoMobileHandle,
                sid_c.as_ptr(),
            )
        };
        unsafe { take_owned_c_string_to_jstring(env, owned) }
    }))
    .unwrap_or(ptr::null_mut())
}
