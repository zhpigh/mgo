// SPDX-License-Identifier: Apache-2.0 OR MIT
//
// Clean-room Android Direction C (`Android -> Android`) on-device self-control bridge.
// Implements the mgo JSON-line loopback protocol (`127.0.0.1:17331` / `@mgo_android_self`)
// backed by Android AccessibilityService (with optional `app_process` uid 2000 elevation).
//
// Invariants:
// - Strictly loopback-only (`127.0.0.1`); refuses external interfaces.
// - 0ms human preemption: any physical touch sets `humanActive = true` and rejects AI actions
//   with `{"ok":false,"code":"HUMAN_CONTROL_ACTIVE"}`; auto-releases after 5s of idle inactivity
//   or on explicit `{"op":"release"}` so C1 self-control never permanently deadlocks.
// - Never writes screenshots or typed text to disk.

package dev.mgo.selfbridge

import android.accessibilityservice.AccessibilityService
import android.accessibilityservice.GestureDescription
import android.content.Intent
import android.graphics.Bitmap
import android.graphics.Path
import android.graphics.Rect
import android.os.Build
import android.os.Bundle
import android.os.SystemClock
import android.util.Base64
import android.view.Display
import android.view.accessibility.AccessibilityEvent
import android.view.accessibility.AccessibilityNodeInfo
import org.json.JSONArray
import org.json.JSONObject
import java.io.BufferedReader
import java.io.ByteArrayOutputStream
import java.io.InputStreamReader
import java.io.OutputStreamWriter
import java.net.InetAddress
import java.net.ServerSocket
import java.net.Socket
import java.util.concurrent.CountDownLatch
import java.util.concurrent.Executors
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong

class MgoSelfBridgeService : AccessibilityService() {

    companion object {
        const val DEFAULT_PORT = 17331
        const val ABSTRACT_SOCKET_NAME = "mgo_android_self"
        const val HUMAN_IDLE_RELEASE_MS = 5_000L
        private const val PROTOCOL_VERSION = "2.0"
        private val APP_ID_REGEX = Regex("^[A-Za-z0-9][A-Za-z0-9._-]{0,159}$")
    }

    private val running = AtomicBoolean(false)
    // Monotonic elapsedRealtime() timestamp of last human touch/input, or 0L when idle.
    // Single AtomicLong eliminates any race between concurrent touch preemption and 5s auto-reset.
    private val lastHumanTouchElapsedMs = AtomicLong(0L)
    private val executor = Executors.newCachedThreadPool()
    private var serverSocket: ServerSocket? = null

    override fun onServiceConnected() {
        super.onServiceConnected()
        if (running.compareAndSet(false, true)) {
            executor.execute { serveLoopback() }
        }
    }

    override fun onAccessibilityEvent(event: AccessibilityEvent?) {
        if (event == null) return
        // Physical touch interaction immediately preempts AI control in 0ms and refreshes
        // the 5s idle auto-release timestamp (both on touch start and touch end).
        if (event.eventType == AccessibilityEvent.TYPE_TOUCH_INTERACTION_START ||
            event.eventType == AccessibilityEvent.TYPE_TOUCH_INTERACTION_END
        ) {
            markHumanActive()
        }
    }

    private fun markHumanActive() {
        val now = SystemClock.elapsedRealtime().coerceAtLeast(1L)
        lastHumanTouchElapsedMs.set(now)
    }

    private fun releaseHumanControl() {
        lastHumanTouchElapsedMs.set(0L)
    }

    /**
     * Checks whether human preemption is active, auto-resetting after [HUMAN_IDLE_RELEASE_MS]
     * (5s) of inactivity via a single linearizable CAS so a concurrent fresh touch is never lost.
     */
    private fun isHumanActiveNow(): Boolean {
        val lastMs = lastHumanTouchElapsedMs.get()
        if (lastMs == 0L) return false
        val nowMs = SystemClock.elapsedRealtime()
        if (nowMs - lastMs >= HUMAN_IDLE_RELEASE_MS) {
            if (lastHumanTouchElapsedMs.compareAndSet(lastMs, 0L)) {
                return false
            }
            return lastHumanTouchElapsedMs.get() != 0L
        }
        return true
    }

    override fun onInterrupt() {
        // No-op; fail closed if service is interrupted.
    }

    override fun onDestroy() {
        running.set(false)
        runCatching { serverSocket?.close() }
        executor.shutdownNow()
        super.onDestroy()
    }

    private fun serveLoopback() {
        val loopback = InetAddress.getByName("127.0.0.1")
        val ss = ServerSocket(DEFAULT_PORT, 16, loopback)
        serverSocket = ss
        while (running.get()) {
            val client = runCatching { ss.accept() }.getOrNull() ?: break
            executor.execute { handleClient(client) }
        }
    }

    private fun handleClient(socket: Socket) {
        socket.use { s ->
            s.soTimeout = 5_000
            val reader = BufferedReader(InputStreamReader(s.getInputStream(), Charsets.UTF_8))
            val writer = OutputStreamWriter(s.getOutputStream(), Charsets.UTF_8)
            val line = reader.readLine() ?: return
            val response = runCatching { dispatch(JSONObject(line)) }.getOrElse { err ->
                JSONObject()
                    .put("ok", false)
                    .put("code", "INTERNAL")
                    .put("error", err.message ?: "bridge dispatch failure")
            }
            writer.write(response.toString())
            writer.write("\n")
            writer.flush()
        }
    }

    private fun dispatch(req: JSONObject): JSONObject {
        return when (req.optString("op")) {
            "health" -> {
                val dm = resources.displayMetrics
                JSONObject()
                    .put("ok", true)
                    .put("bridge", "android-accessibility-service")
                    .put("version", PROTOCOL_VERSION)
                    .put("width", dm.widthPixels)
                    .put("height", dm.heightPixels)
                    .put("human_active", isHumanActiveNow())
                    .put("human_idle_release_ms", HUMAN_IDLE_RELEASE_MS)
            }
            "screenshot" -> captureScreenshotJson()
            "ui_tree" -> JSONObject().put("ok", true).put("nodes", dumpUiTree())
            "human_input" -> {
                markHumanActive()
                JSONObject()
                    .put("ok", true)
                    .put("detail", "human_preemption_active")
                    .put("human_active", true)
            }
            "release", "human_release" -> {
                releaseHumanControl()
                JSONObject()
                    .put("ok", true)
                    .put("detail", "human_control_released")
                    .put("human_active", false)
            }
            "action" -> {
                if (isHumanActiveNow()) {
                    JSONObject()
                        .put("ok", false)
                        .put("code", "HUMAN_CONTROL_ACTIVE")
                        .put("error", "human touch active on Android device; AI action blocked in 0ms")
                } else {
                    executeAction(req.getJSONObject("action"))
                }
            }
            else -> JSONObject()
                .put("ok", false)
                .put("code", "INVALID_INPUT")
                .put("error", "unknown bridge op")
        }
    }

    private fun captureScreenshotJson(): JSONObject {
        if (Build.VERSION.SDK_INT < Build.VERSION_CODES.R) {
            return JSONObject()
                .put("ok", false)
                .put("code", "DEVICE_UNAVAILABLE")
                .put("error", "takeScreenshot requires Android 11+ (API 30) or app_process uid 2000 bridge")
        }
        val latch = CountDownLatch(1)
        var encoded: String? = null
        var width = 0
        var height = 0
        takeScreenshot(
            Display.DEFAULT_DISPLAY,
            executor,
            object : TakeScreenshotCallback {
                override fun onSuccess(result: ScreenshotResult) {
                    val bmp = Bitmap.wrapHardwareBuffer(result.hardwareBuffer, result.colorSpace)
                        ?.copy(Bitmap.Config.ARGB_8888, false)
                    result.hardwareBuffer.close()
                    if (bmp != null) {
                        width = bmp.width
                        height = bmp.height
                        val baos = ByteArrayOutputStream()
                        bmp.compress(Bitmap.CompressFormat.PNG, 100, baos)
                        bmp.recycle()
                        encoded = Base64.encodeToString(baos.toByteArray(), Base64.NO_WRAP)
                    }
                    latch.countDown()
                }

                override fun onFailure(errorCode: Int) {
                    latch.countDown()
                }
            },
        )
        latch.await(2, TimeUnit.SECONDS)
        val b64 = encoded ?: return JSONObject()
            .put("ok", false)
            .put("code", "DEVICE_UNAVAILABLE")
            .put("error", "screenshot capture failed or timed out")
        return JSONObject()
            .put("ok", true)
            .put("width", width)
            .put("height", height)
            .put("captured_at_ms", System.currentTimeMillis())
            .put("png_base64", b64)
    }

    private fun dumpUiTree(): JSONArray {
        val out = JSONArray()
        val root = rootInActiveWindow ?: return out
        fun walk(node: AccessibilityNodeInfo?, depth: Int) {
            if (node == null || depth > 24 || out.length() >= 256) return
            val rect = Rect()
            node.getBoundsInScreen(rect)
            val id = node.viewIdResourceName ?: "node_${out.length()}"
            val text = (node.text ?: node.contentDescription ?: "").toString()
            out.put(
                JSONObject()
                    .put("id", id)
                    .put("text", text)
                    .put("class_name", node.className?.toString() ?: "")
                    .put("bounds", JSONArray(listOf(rect.left, rect.top, rect.right, rect.bottom)))
                    .put("clickable", node.isClickable),
            )
            for (i in 0 until node.childCount) {
                walk(node.getChild(i), depth + 1)
            }
        }
        walk(root, 0)
        return out
    }

    private fun executeAction(action: JSONObject): JSONObject {
        return when (action.optString("kind")) {
            "tap" -> {
                val x = action.getInt("x").toFloat()
                val y = action.getInt("y").toFloat()
                val path = Path().apply { moveTo(x, y) }
                val stroke = GestureDescription.StrokeDescription(path, 0, 50)
                dispatchGesture(GestureDescription.Builder().addStroke(stroke).build(), null, null)
                JSONObject().put("ok", true).put("detail", "tap_dispatched")
            }
            "swipe" -> {
                val path = Path().apply {
                    moveTo(action.getInt("x1").toFloat(), action.getInt("y1").toFloat())
                    lineTo(action.getInt("x2").toFloat(), action.getInt("y2").toFloat())
                }
                val dur = action.optLong("duration_ms", 250L).coerceIn(50L, 3_000L)
                val stroke = GestureDescription.StrokeDescription(path, 0, dur)
                dispatchGesture(GestureDescription.Builder().addStroke(stroke).build(), null, null)
                JSONObject().put("ok", true).put("detail", "swipe_dispatched")
            }
            "home" -> {
                performGlobalAction(GLOBAL_ACTION_HOME)
                JSONObject().put("ok", true).put("detail", "home_dispatched")
            }
            "back" -> {
                performGlobalAction(GLOBAL_ACTION_BACK)
                JSONObject().put("ok", true).put("detail", "back_dispatched")
            }
            "text" -> {
                val focused = rootInActiveWindow?.findFocus(AccessibilityNodeInfo.FOCUS_INPUT)
                    ?: return JSONObject()
                        .put("ok", false)
                        .put("code", "DEVICE_UNAVAILABLE")
                        .put("error", "no focused input node")
                val args = Bundle().apply {
                    putCharSequence(
                        AccessibilityNodeInfo.ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE,
                        action.getString("text"),
                    )
                }
                focused.performAction(AccessibilityNodeInfo.ACTION_SET_TEXT, args)
                JSONObject().put("ok", true).put("detail", "text_dispatched")
            }
            "launch_app" -> {
                val appId = action.getString("app_id")
                if (!APP_ID_REGEX.matches(appId) || appId.contains("..")) {
                    return JSONObject()
                        .put("ok", false)
                        .put("code", "INVALID_INPUT")
                        .put("error", "invalid Android app_id")
                }
                val intent = packageManager.getLaunchIntentForPackage(appId)
                    ?: return JSONObject()
                        .put("ok", false)
                        .put("code", "NOT_FOUND")
                        .put("error", "app not installed: $appId")
                intent.addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                startActivity(intent)
                JSONObject().put("ok", true).put("detail", "app_launched")
            }
            else -> JSONObject()
                .put("ok", false)
                .put("code", "INVALID_INPUT")
                .put("error", "unsupported Android action kind")
        }
    }
}
