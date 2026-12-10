// SPDX-License-Identifier: Apache-2.0
//
// Ultra-thin Kotlin JNI bridge into crates/mgo-mobile-ffi (`libmgo_mobile_ffi.so`).
// Matches exact JNI symbols exported by crates/mgo-mobile-ffi/src/jni_bridge.rs.

package dev.mgo.app

import java.io.Closeable
import java.util.concurrent.atomic.AtomicLong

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

    private val handleRef = AtomicLong(0L)

    fun start(configJson: String? = null): Boolean {
        if (handleRef.get() != 0L) return true
        val ptr = nativeStart(configJson)
        if (ptr == 0L) return false
        if (!handleRef.compareAndSet(0L, ptr)) {
            nativeStop(ptr)
        }
        return true
    }

    fun isRunning(): Boolean = handleRef.get() != 0L

    fun baseUrl(): String? {
        val h = handleRef.get()
        return if (h == 0L) null else nativeBaseUrl(h)
    }

    fun discoverPeersJson(): String {
        val h = handleRef.get()
        return if (h == 0L) """{"ok":false,"code":"DEVICE_UNAVAILABLE","error":"engine stopped"}"""
        else nativeDiscoverPeersJson(h)
    }

    fun pairConfirmJson(peerUrl: String, code: String): String {
        val h = handleRef.get()
        return if (h == 0L) """{"ok":false,"code":"DEVICE_UNAVAILABLE","error":"engine stopped"}"""
        else nativePairConfirmJson(h, peerUrl, code)
    }

    fun sendActionJson(sessionId: String, actionJson: String): String {
        val h = handleRef.get()
        return if (h == 0L) """{"ok":false,"code":"DEVICE_UNAVAILABLE","error":"engine stopped"}"""
        else nativeSendActionJson(h, sessionId, actionJson)
    }

    fun humanTakeoverJson(sessionId: String): String {
        val h = handleRef.get()
        return if (h == 0L) """{"ok":false,"code":"DEVICE_UNAVAILABLE","error":"engine stopped"}"""
        else nativeHumanTakeoverJson(h, sessionId)
    }

    override fun close() {
        val h = handleRef.getAndSet(0L)
        if (h != 0L) {
            nativeStop(h)
        }
    }
}
