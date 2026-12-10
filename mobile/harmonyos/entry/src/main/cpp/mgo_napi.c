/*
 * SPDX-License-Identifier: Apache-2.0
 *
 * HarmonyOS N-API C glue bridging ArkTS (`libmgo_mobile_ffi.so` / `index.d.ts`)
 * to the shared panic-safe Rust core (`crates/mgo-mobile-ffi/include/mgo_mobile.h`).
 *
 * Every symbol declared in `types/libmgo_mobile_ffi/index.d.ts` is exported here:
 * - mgoMobileStart
 * - mgoMobileStop
 * - mgoMobileBaseUrl
 * - mgoMobileDiscoverPeersJson
 * - mgoMobilePairConfirmJson
 * - mgoMobileSendActionJson
 * - mgoMobileHumanTakeoverJson
 */

#include <napi/native_api.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

#include "mgo_mobile.h"

static char *dup_napi_utf8_string(napi_env env, napi_value val) {
    napi_valuetype vtype = napi_undefined;
    if (napi_typeof(env, val, &vtype) != napi_ok || vtype != napi_string) {
        return NULL;
    }
    size_t len = 0;
    if (napi_get_value_string_utf8(env, val, NULL, 0, &len) != napi_ok) {
        return NULL;
    }
    char *buf = (char *)malloc(len + 1);
    if (buf == NULL) {
        return NULL;
    }
    size_t copied = 0;
    if (napi_get_value_string_utf8(env, val, buf, len + 1, &copied) != napi_ok) {
        free(buf);
        return NULL;
    }
    buf[copied] = '\0';
    return buf;
}

static MgoMobileHandle *read_handle_arg(napi_env env, napi_value val) {
    int64_t id = 0;
    if (napi_get_value_int64(env, val, &id) != napi_ok || id <= 0) {
        return NULL;
    }
    return (MgoMobileHandle *)(uintptr_t)id;
}

static napi_value take_rust_cstr_to_napi(napi_env env, char *owned, int null_on_empty) {
    napi_value out = NULL;
    if (owned == NULL) {
        if (null_on_empty) {
            napi_get_null(env, &out);
        } else {
            napi_create_string_utf8(env, "{\"ok\":false,\"code\":\"INTERNAL\",\"error\":\"null FFI string\"}", NAPI_AUTO_LENGTH, &out);
        }
        return out;
    }
    napi_create_string_utf8(env, owned, NAPI_AUTO_LENGTH, &out);
    mgo_mobile_string_free(owned);
    return out;
}

static napi_value napi_mgo_mobile_start(napi_env env, napi_callback_info info) {
    size_t argc = 1;
    napi_value argv[1] = { NULL };
    napi_get_cb_info(env, info, &argc, argv, NULL, NULL);

    char *cfg = NULL;
    if (argc >= 1) {
        cfg = dup_napi_utf8_string(env, argv[0]);
    }

    MgoMobileHandle *handle = mgo_mobile_start(cfg);
    free(cfg);

    napi_value res = NULL;
    napi_create_int64(env, (int64_t)(uintptr_t)handle, &res);
    return res;
}

static napi_value napi_mgo_mobile_stop(napi_env env, napi_callback_info info) {
    size_t argc = 1;
    napi_value argv[1] = { NULL };
    napi_get_cb_info(env, info, &argc, argv, NULL, NULL);

    if (argc >= 1) {
        MgoMobileHandle *handle = read_handle_arg(env, argv[0]);
        mgo_mobile_stop(handle);
    }

    napi_value undef = NULL;
    napi_get_undefined(env, &undef);
    return undef;
}

static napi_value napi_mgo_mobile_base_url(napi_env env, napi_callback_info info) {
    size_t argc = 1;
    napi_value argv[1] = { NULL };
    napi_get_cb_info(env, info, &argc, argv, NULL, NULL);

    MgoMobileHandle *handle = (argc >= 1) ? read_handle_arg(env, argv[0]) : NULL;
    char *url = mgo_mobile_base_url(handle);
    return take_rust_cstr_to_napi(env, url, 1);
}

static napi_value napi_mgo_mobile_discover_peers_json(napi_env env, napi_callback_info info) {
    size_t argc = 1;
    napi_value argv[1] = { NULL };
    napi_get_cb_info(env, info, &argc, argv, NULL, NULL);

    MgoMobileHandle *handle = (argc >= 1) ? read_handle_arg(env, argv[0]) : NULL;
    char *json = mgo_mobile_discover_peers_json(handle);
    return take_rust_cstr_to_napi(env, json, 0);
}

static napi_value napi_mgo_mobile_pair_confirm_json(napi_env env, napi_callback_info info) {
    size_t argc = 3;
    napi_value argv[3] = { NULL, NULL, NULL };
    napi_get_cb_info(env, info, &argc, argv, NULL, NULL);

    MgoMobileHandle *handle = (argc >= 1) ? read_handle_arg(env, argv[0]) : NULL;
    char *peer_url = (argc >= 2) ? dup_napi_utf8_string(env, argv[1]) : NULL;
    char *code = (argc >= 3) ? dup_napi_utf8_string(env, argv[2]) : NULL;

    char *json = mgo_mobile_pair_confirm_json(handle, peer_url, code);
    free(peer_url);
    free(code);
    return take_rust_cstr_to_napi(env, json, 0);
}

static napi_value napi_mgo_mobile_send_action_json(napi_env env, napi_callback_info info) {
    size_t argc = 3;
    napi_value argv[3] = { NULL, NULL, NULL };
    napi_get_cb_info(env, info, &argc, argv, NULL, NULL);

    MgoMobileHandle *handle = (argc >= 1) ? read_handle_arg(env, argv[0]) : NULL;
    char *session_id = (argc >= 2) ? dup_napi_utf8_string(env, argv[1]) : NULL;
    char *action_json = (argc >= 3) ? dup_napi_utf8_string(env, argv[2]) : NULL;

    char *json = mgo_mobile_send_action_json(handle, session_id, action_json);
    free(session_id);
    free(action_json);
    return take_rust_cstr_to_napi(env, json, 0);
}

static napi_value napi_mgo_mobile_human_takeover_json(napi_env env, napi_callback_info info) {
    size_t argc = 2;
    napi_value argv[2] = { NULL, NULL };
    napi_get_cb_info(env, info, &argc, argv, NULL, NULL);

    MgoMobileHandle *handle = (argc >= 1) ? read_handle_arg(env, argv[0]) : NULL;
    char *session_id = (argc >= 2) ? dup_napi_utf8_string(env, argv[1]) : NULL;

    char *json = mgo_mobile_human_takeover_json(handle, session_id);
    free(session_id);
    return take_rust_cstr_to_napi(env, json, 0);
}

static napi_value Init(napi_env env, napi_value exports) {
    napi_property_descriptor desc[] = {
        { "mgoMobileStart", NULL, napi_mgo_mobile_start, NULL, NULL, NULL, napi_default, NULL },
        { "mgoMobileStop", NULL, napi_mgo_mobile_stop, NULL, NULL, NULL, napi_default, NULL },
        { "mgoMobileBaseUrl", NULL, napi_mgo_mobile_base_url, NULL, NULL, NULL, napi_default, NULL },
        { "mgoMobileDiscoverPeersJson", NULL, napi_mgo_mobile_discover_peers_json, NULL, NULL, NULL, napi_default, NULL },
        { "mgoMobilePairConfirmJson", NULL, napi_mgo_mobile_pair_confirm_json, NULL, NULL, NULL, napi_default, NULL },
        { "mgoMobileSendActionJson", NULL, napi_mgo_mobile_send_action_json, NULL, NULL, NULL, napi_default, NULL },
        { "mgoMobileHumanTakeoverJson", NULL, napi_mgo_mobile_human_takeover_json, NULL, NULL, NULL, napi_default, NULL },
    };
    napi_define_properties(env, exports, sizeof(desc) / sizeof(desc[0]), desc);
    return exports;
}

static napi_module mgo_mobile_ffi_module = {
    .nm_version = 1,
    .nm_flags = 0,
    .nm_filename = NULL,
    .nm_register_func = Init,
    .nm_modname = "mgo_mobile_ffi",
    .nm_priv = NULL,
    .reserved = { 0 },
};

__attribute__((constructor))
static void RegisterMgoMobileFfiModule(void) {
    napi_module_register(&mgo_mobile_ffi_module);
}
