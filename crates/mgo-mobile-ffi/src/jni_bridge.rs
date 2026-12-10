//! Zero-dependency Android JNI bridge wrapping the panic-safe `mgo_mobile_*` C-ABI
//! functions for `dev.mgo.app.MgoNativeBridge`.
//!
//! Uses standard JNI function table offsets (JNI Specification §4):
//! - `NewStringUTF` = slot 167
//! - `GetStringUTFChars` = slot 169
//! - `ReleaseStringUTFChars` = slot 170

#![cfg(target_os = "android")]

use crate::{
    MgoMobileHandle, mgo_mobile_base_url, mgo_mobile_discover_peers_json,
    mgo_mobile_human_takeover_json, mgo_mobile_pair_confirm_json, mgo_mobile_send_action_json,
    mgo_mobile_start, mgo_mobile_stop, mgo_mobile_string_free,
};
use std::ffi::{c_char, c_void};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr;

type JniEnvPtr = *mut *const *const c_void;
type JClass = *mut c_void;
type JString = *mut c_void;
type JLong = i64;
type JBoolean = u8;

const JNI_NEW_STRING_UTF_INDEX: usize = 167;
const JNI_GET_STRING_UTF_CHARS_INDEX: usize = 169;
const JNI_RELEASE_STRING_UTF_CHARS_INDEX: usize = 170;

type NewStringUtfFn = unsafe extern "C" fn(JniEnvPtr, *const c_char) -> JString;
type GetStringUtfCharsFn = unsafe extern "C" fn(JniEnvPtr, JString, *mut JBoolean) -> *const c_char;
type ReleaseStringUtfCharsFn = unsafe extern "C" fn(JniEnvPtr, JString, *const c_char);

unsafe fn jni_new_string_utf(env: JniEnvPtr, utf: *const c_char) -> JString {
    if env.is_null() || utf.is_null() {
        return ptr::null_mut();
    }
    let table = unsafe { *env };
    if table.is_null() {
        return ptr::null_mut();
    }
    let fn_ptr = unsafe { *table.add(JNI_NEW_STRING_UTF_INDEX) };
    let func: NewStringUtfFn = unsafe { std::mem::transmute(fn_ptr) };
    unsafe { func(env, utf) }
}

unsafe fn jni_get_utf_chars(env: JniEnvPtr, jstr: JString) -> *const c_char {
    if env.is_null() || jstr.is_null() {
        return ptr::null();
    }
    let table = unsafe { *env };
    if table.is_null() {
        return ptr::null();
    }
    let fn_ptr = unsafe { *table.add(JNI_GET_STRING_UTF_CHARS_INDEX) };
    let func: GetStringUtfCharsFn = unsafe { std::mem::transmute(fn_ptr) };
    unsafe { func(env, jstr, ptr::null_mut()) }
}

unsafe fn jni_release_utf_chars(env: JniEnvPtr, jstr: JString, chars: *const c_char) {
    if env.is_null() || jstr.is_null() || chars.is_null() {
        return;
    }
    let table = unsafe { *env };
    if table.is_null() {
        return;
    }
    let fn_ptr = unsafe { *table.add(JNI_RELEASE_STRING_UTF_CHARS_INDEX) };
    let func: ReleaseStringUtfCharsFn = unsafe { std::mem::transmute(fn_ptr) };
    unsafe { func(env, jstr, chars) };
}

unsafe fn take_owned_c_string_to_jstring(env: JniEnvPtr, owned: *mut c_char) -> JString {
    if owned.is_null() {
        return ptr::null_mut();
    }
    let out = unsafe { jni_new_string_utf(env, owned as *const c_char) };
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
        let cfg_chars = unsafe { jni_get_utf_chars(env, config_json) };
        let handle = unsafe { mgo_mobile_start(cfg_chars) };
        unsafe { jni_release_utf_chars(env, config_json, cfg_chars) };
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
        let url_chars = unsafe { jni_get_utf_chars(env, peer_url) };
        let code_chars = unsafe { jni_get_utf_chars(env, code) };
        let owned = unsafe {
            mgo_mobile_pair_confirm_json(
                handle as usize as *const MgoMobileHandle,
                url_chars,
                code_chars,
            )
        };
        unsafe { jni_release_utf_chars(env, peer_url, url_chars) };
        unsafe { jni_release_utf_chars(env, code, code_chars) };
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
        let sid_chars = unsafe { jni_get_utf_chars(env, session_id) };
        let action_chars = unsafe { jni_get_utf_chars(env, action_json) };
        let owned = unsafe {
            mgo_mobile_send_action_json(
                handle as usize as *const MgoMobileHandle,
                sid_chars,
                action_chars,
            )
        };
        unsafe { jni_release_utf_chars(env, session_id, sid_chars) };
        unsafe { jni_release_utf_chars(env, action_json, action_chars) };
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
        let sid_chars = unsafe { jni_get_utf_chars(env, session_id) };
        let owned = unsafe {
            mgo_mobile_human_takeover_json(handle as usize as *const MgoMobileHandle, sid_chars)
        };
        unsafe { jni_release_utf_chars(env, session_id, sid_chars) };
        unsafe { take_owned_c_string_to_jstring(env, owned) }
    }))
    .unwrap_or(ptr::null_mut())
}
