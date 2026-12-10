// SPDX-License-Identifier: Apache-2.0
//
// Ultra-thin Kotlin JNI bridge into crates/mgo-mobile-ffi (`libmgo_mobile_ffi.so`).
// Matches exact JNI UTF-16 symbols exported by crates/mgo-mobile-ffi/src/jni_bridge.rs.
// Synchronized with ReentrantReadWriteLock so close() never races in-flight JNI calls,
// doubly backed by the Rust HANDLE_REGISTRY.

package dev.mgo.app

import org.json.JSONArray
import org.json.JSONObject
import java.io.Closeable
import java.net.HttpURLConnection
import java.net.Proxy
import java.net.URL
import java.net.URLEncoder
import java.util.concurrent.locks.ReentrantReadWriteLock
import kotlin.concurrent.read
import kotlin.concurrent.write
import kotlin.math.max

data class PendingApprovalItem(
    val pendingId: String,
    val sessionId: String,
    val deviceId: String,
    val appId: String?,
    val actionKind: String,
    val payloadDigest: String,
    val reason: String?,
    val createdAtMs: Long,
    val expiresAtMs: Long,
) {
    fun displayReason(): String {
        val explicit = reason?.trim().orEmpty()
        if (explicit.isNotEmpty()) return explicit
        val shortDigest = payloadDigest.take(12)
        val app = appId?.trim().orEmpty()
        return if (app.isNotEmpty()) {
            "High-risk action in $app • digest $shortDigest…"
        } else {
            "High-risk action requires human approval • digest $shortDigest…"
        }
    }

    fun remainingSeconds(nowMs: Long = System.currentTimeMillis()): Long {
        if (expiresAtMs <= nowMs) return 0L
        return max(0L, (expiresAtMs - nowMs + 999L) / 1000L)
    }
}

class MgoNativeBridge : Closeable {

    companion object {
        init {
            System.loadLibrary("mgo_mobile_ffi")
        }

        @JvmStatic
        private external fun nativeStart(configJson: String?): Long

        @JvmStatic
        private external fun nativeStop(handle: Long)

        @JvmStatic
        private external fun nativeBaseUrl(handle: Long): String?

        @JvmStatic
        private external fun nativeDiscoverPeersJson(handle: Long): String

        @JvmStatic
        private external fun nativePairConfirmJson(
            handle: Long,
            peerUrl: String,
            code: String,
        ): String

        @JvmStatic
        private external fun nativeSendActionJson(
            handle: Long,
            sessionId: String,
            actionJson: String,
        ): String

        @JvmStatic
        private external fun nativeHumanTakeoverJson(
            handle: Long,
            sessionId: String,
        ): String
    }

    private val rwLock = ReentrantReadWriteLock()
    private var handle: Long = 0L

    fun start(configJson: String? = null): Boolean = rwLock.write {
        if (handle != 0L) return@write true
        val ptr = nativeStart(configJson)
        if (ptr == 0L) return@write false
        handle = ptr
        true
    }

    fun isRunning(): Boolean = rwLock.read { handle != 0L }

    fun baseUrl(): String? = rwLock.read {
        val h = handle
        if (h == 0L) null else nativeBaseUrl(h)
    }

    fun discoverPeersJson(): String = rwLock.read {
        val h = handle
        if (h == 0L) """{"ok":false,"code":"DEVICE_UNAVAILABLE","error":"engine stopped"}"""
        else nativeDiscoverPeersJson(h)
    }

    fun pairConfirmJson(peerUrl: String, code: String): String = rwLock.read {
        val h = handle
        if (h == 0L) """{"ok":false,"code":"DEVICE_UNAVAILABLE","error":"engine stopped"}"""
        else nativePairConfirmJson(h, peerUrl, code)
    }

    fun sendActionJson(sessionId: String, actionJson: String): String = rwLock.read {
        val h = handle
        if (h == 0L) """{"ok":false,"code":"DEVICE_UNAVAILABLE","error":"engine stopped"}"""
        else nativeSendActionJson(h, sessionId, actionJson)
    }

    fun humanTakeoverJson(sessionId: String): String = rwLock.read {
        val h = handle
        if (h == 0L) """{"ok":false,"code":"DEVICE_UNAVAILABLE","error":"engine stopped"}"""
        else nativeHumanTakeoverJson(h, sessionId)
    }

    /**
     * Polls redacted pending high-risk approval prompts for `sessionId` from the embedded
     * loopback daemon (`GET /api/v2/approvals/pending?session_id=...`).
     */
    fun fetchPendingApprovals(sessionId: String): List<PendingApprovalItem> {
        val urlBase = baseUrl() ?: return emptyList()
        val encodedSid = URLEncoder.encode(sessionId, "UTF-8")
        return runCatching {
            val conn = (URL("$urlBase/api/v2/approvals/pending?session_id=$encodedSid")
                .openConnection(Proxy.NO_PROXY) as HttpURLConnection).apply {
                requestMethod = "GET"
                connectTimeout = 3_000
                readTimeout = 3_000
            }
            try {
                if (conn.responseCode !in 200..299) return emptyList()
                val body = conn.inputStream.bufferedReader().use { it.readText() }
                val arr = JSONArray(body)
                val out = ArrayList<PendingApprovalItem>(arr.length())
                for (i in 0 until arr.length()) {
                    val obj = arr.optJSONObject(i) ?: continue
                    val pendingId = obj.optString("pending_id", "")
                    if (pendingId.isEmpty()) continue
                    out.add(
                        PendingApprovalItem(
                            pendingId = pendingId,
                            sessionId = obj.optString("session_id", sessionId),
                            deviceId = obj.optString("device_id", ""),
                            appId = if (obj.isNull("app_id")) null else obj.optString("app_id", "").ifEmpty { null },
                            actionKind = obj.optString("action_kind", "action"),
                            payloadDigest = obj.optString("payload_digest", ""),
                            reason = if (obj.isNull("reason")) null else obj.optString("reason", "").ifEmpty { null },
                            createdAtMs = obj.optLong("created_at_ms", 0L),
                            expiresAtMs = obj.optLong("expires_at_ms", 0L),
                        ),
                    )
                }
                out
            } finally {
                conn.disconnect()
            }
        }.getOrElse { emptyList() }
    }

    /**
     * Issues a daemon-signed single-use ApprovalToken for a pending high-risk prompt
     * (`POST /api/v2/sessions/{id}/human/approve`).
     */
    fun approvePending(
        sessionId: String,
        pendingId: String,
        approver: String = "android-shell",
    ): Result<String> {
        val urlBase = baseUrl() ?: return Result.failure(IllegalStateException("engine stopped"))
        return runCatching {
            val conn = (URL("$urlBase/api/v2/sessions/$sessionId/human/approve")
                .openConnection(Proxy.NO_PROXY) as HttpURLConnection).apply {
                requestMethod = "POST"
                doOutput = true
                connectTimeout = 3_000
                readTimeout = 5_000
                setRequestProperty("Content-Type", "application/json")
            }
            try {
                val payload = JSONObject()
                    .put("pending_id", pendingId)
                    .put("approver", approver)
                    .toString()
                conn.outputStream.use { it.write(payload.toByteArray(Charsets.UTF_8)) }
                val code = conn.responseCode
                val stream = if (code in 200..299) conn.inputStream else conn.errorStream
                val text = stream?.bufferedReader()?.use { it.readText() }.orEmpty()
                if (code !in 200..299) {
                    throw IllegalStateException("HTTP $code: $text")
                }
                text
            } finally {
                conn.disconnect()
            }
        }
    }

    /** Dismisses a pending approval prompt (`DELETE /api/v2/approvals/pending/{pending_id}`). */
    fun dismissPendingApproval(pendingId: String): Boolean {
        val urlBase = baseUrl() ?: return false
        return runCatching {
            val conn = (URL("$urlBase/api/v2/approvals/pending/$pendingId")
                .openConnection(Proxy.NO_PROXY) as HttpURLConnection).apply {
                requestMethod = "DELETE"
                connectTimeout = 3_000
                readTimeout = 3_000
            }
            try {
                conn.responseCode in 200..299
            } finally {
                conn.disconnect()
            }
        }.getOrDefault(false)
    }

    /** Releases human control back to Idle (`POST /api/v2/sessions/{id}/human/release`). */
    fun releaseHumanControl(sessionId: String): Boolean {
        val urlBase = baseUrl() ?: return false
        return runCatching {
            val conn = (URL("$urlBase/api/v2/sessions/$sessionId/human/release")
                .openConnection(Proxy.NO_PROXY) as HttpURLConnection).apply {
                requestMethod = "POST"
                connectTimeout = 3_000
                readTimeout = 3_000
            }
            try {
                conn.responseCode in 200..299
            } finally {
                conn.disconnect()
            }
        }.getOrDefault(false)
    }

    override fun close() {
        val toStop = rwLock.write {
            val h = handle
            handle = 0L
            h
        }
        if (toStop != 0L) {
            nativeStop(toStop)
        }
    }
}
