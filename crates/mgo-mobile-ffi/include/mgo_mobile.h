/*
 * SPDX-License-Identifier: Apache-2.0
 *
 * mgo-mobile-ffi C-ABI header
 *
 * Embeds the loopback-only mgo-daemon, Direction C on-device mobile-self backends,
 * Ed25519 LAN peer discovery, and ChaCha20-Poly1305 AEAD remote peer mesh inside a
 * single shared native library for iOS (staticlib), Android (cdylib + JNI), and
 * HarmonyOS (cdylib / N-API).
 *
 * Memory & Safety Contract:
 * - No function ever unwinds across the FFI boundary.
 * - Every non-NULL `char *` returned by this API is heap-allocated by Rust and
 *   MUST be released exactly once via `mgo_mobile_string_free(ptr)`.
 * - Every non-NULL `MgoMobileHandle *` returned by `mgo_mobile_start` MUST be
 *   stopped and freed exactly once via `mgo_mobile_stop(handle)`.
 * - Passing NULL to `mgo_mobile_stop` or `mgo_mobile_string_free` is a safe no-op.
 */

#ifndef MGO_MOBILE_H
#define MGO_MOBILE_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/** Opaque handle owning the embedded Tokio runtime and loopback mgo-daemon. */
typedef struct MgoMobileHandle MgoMobileHandle;

/**
 * Starts the embedded local loopback mgo-daemon with platform self-control,
 * optional LAN UDP auto-discovery, and AEAD remote peer mesh client.
 *
 * @param config_json Optional UTF-8 JSON string (may be NULL or "{}" for defaults).
 *                    Supported fields:
 *                    - "bind_addr": loopback address, default "127.0.0.1:0"
 *                    - "mock": bool, default false
 *                    - "mock_devices": usize, default 2
 *                    - "node_id": optional string
 *                    - "node_name": string, default "mgo-mobile"
 *                    - "peer_bind_addr": optional socket addr (e.g. "0.0.0.0:17321")
 *                    - "enable_lan_discovery": optional bool
 *                    - "lan_bind_addr": optional loopback UDP bind addr
 *                    - "lan_target_addr": optional loopback UDP target addr
 *                    - "lan_advertise_peer_addr": optional advertised peer URL
 *                    - "android_self_addr": optional loopback TCP addr for Android bridge
 *                    - "ios_self_url": optional loopback HTTP URL for iOS XCUITest bridge
 *                    - "harmony_self_addr": optional loopback TCP addr for HarmonyOS bridge
 *                    - "audit_path": optional local JSONL audit file path
 * @return Non-NULL handle on success, or NULL on invalid config / bind failure.
 */
MgoMobileHandle *mgo_mobile_start(const char *config_json);

/**
 * Gracefully stops the embedded mgo-daemon and Tokio runtime, freeing the handle.
 * Passing NULL is a safe no-op. Do not reuse the pointer after calling this function.
 */
void mgo_mobile_stop(MgoMobileHandle *handle);

/**
 * Returns the local loopback base URL (e.g. "http://127.0.0.1:54321") so the thin
 * native shell and on-device AI harnesses can communicate directly with the engine.
 *
 * @return Newly allocated UTF-8 C string (free with mgo_mobile_string_free), or NULL
 *         if handle is NULL.
 */
char *mgo_mobile_base_url(const MgoMobileHandle *handle);

/**
 * Returns a JSON snapshot containing the local node info, Ed25519 LAN-discovered peers,
 * paired peers, and available devices (including mobile-self and paired remote peers).
 *
 * @return Newly allocated UTF-8 JSON C string (free with mgo_mobile_string_free).
 */
char *mgo_mobile_discover_peers_json(const MgoMobileHandle *handle);

/**
 * Confirms a mutual-consent 6-digit pairing handshake against a remote peer URL using
 * X25519 Diffie-Hellman key agreement and Ed25519 identity binding.
 *
 * @param handle   Running MgoMobileHandle.
 * @param peer_url Remote peer base URL (e.g. "http://192.168.1.42:17321").
 * @param code     Either "<pairing_id>:<6-digit-code>" or a JSON object containing
 *                 "pairing_id" and "code" (plus optional "ephemeral_x25519_pubkey_hex",
 *                 "peer_id", "peer_name", "platform", "authorize_local").
 * @return Newly allocated UTF-8 JSON C string (free with mgo_mobile_string_free).
 */
char *mgo_mobile_pair_confirm_json(
    const MgoMobileHandle *handle,
    const char *peer_url,
    const char *code
);

/**
 * Dispatches an action or human input event through the embedded daemon's lease,
 * fencing, idempotency, high-risk approval, and audit pipeline.
 *
 * @param handle      Running MgoMobileHandle.
 * @param session_id  UTF-8 UUID string of an open session.
 * @param action_json UTF-8 JSON string:
 *                    - Full AiActionRequest JSON (with lease_id, expected_fence_epoch,
 *                      operation_id, action), OR
 *                    - HumanInputEvent JSON ({"type":"pointer_down"|"pointer_move"|
 *                      "pointer_up"|"key_press", ...}) for 0ms human preemption, OR
 *                    - Action JSON ({"kind":"tap"|"swipe"|"key"|"text"|"launch_app"|
 *                      "home"|"back", ...}) executed under the session's active AI lease
 *                      (fails closed if no AI lease is active or human owns control).
 * @return Newly allocated UTF-8 JSON C string (free with mgo_mobile_string_free).
 */
char *mgo_mobile_send_action_json(
    const MgoMobileHandle *handle,
    const char *session_id,
    const char *action_json
);

/**
 * Immediately triggers 0ms human takeover on the given session, bumping the fence epoch
 * and revoking any active AI lease.
 *
 * @param handle     Running MgoMobileHandle.
 * @param session_id UTF-8 UUID string of an open session.
 * @return Newly allocated UTF-8 JSON C string (free with mgo_mobile_string_free).
 */
char *mgo_mobile_human_takeover_json(
    const MgoMobileHandle *handle,
    const char *session_id
);

/**
 * Frees a UTF-8 C string previously returned by any `mgo_mobile_*` function.
 * Passing NULL is a safe no-op.
 */
void mgo_mobile_string_free(char *ptr);

#ifdef __cplusplus
}
#endif

#endif /* MGO_MOBILE_H */
