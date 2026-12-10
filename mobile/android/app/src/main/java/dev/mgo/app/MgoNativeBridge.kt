// SPDX-License-Identifier: Apache-2.0
//
// Ultra-thin Kotlin JNI bridge into crates/mgo-mobile-ffi (`libmgo_mobile_ffi.so`).
// Matches exact JNI UTF-16 symbols exported by crates/mgo-mobile-ffi/src/jni_bridge.rs.
// Synchronized with ReentrantReadWriteLock so close() never races in-flight JNI calls,
// doubly backed by the Rust HANDLE_REGISTRY.

package dev.mgo.app

import java.io.Closeable
import java.util.concurrent.locks.ReentrantReadWriteLock
import kotlin.concurrent.read
import kotlin.concurrent.write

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
