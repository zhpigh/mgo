// SPDX-License-Identifier: Apache-2.0
//
// Ultra-thin Android native shell (zero Flutter/RN/Compose) embedding libmgo_mobile_ffi.so,
// hardware MediaCodec SurfaceView mirror, Ed25519 LAN peer discovery, 6-digit pairing dialog,
// and wiring to MgoSelfBridgeService (Direction C1).

package dev.mgo.app

import android.app.Activity
import android.app.AlertDialog
import android.content.Intent
import android.graphics.Color
import android.os.Build
import android.os.Bundle
import android.provider.Settings
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.widget.Button
import android.widget.EditText
import android.widget.FrameLayout
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import dev.mgo.selfbridge.MgoSelfBridgeService
import org.json.JSONArray
import org.json.JSONObject
import java.io.BufferedInputStream
import java.io.ByteArrayOutputStream
import java.io.DataInputStream
import java.io.OutputStream
import java.net.HttpURLConnection
import java.net.Socket
import java.net.URI
import java.net.URL
import java.security.SecureRandom
import java.util.Base64
import java.util.concurrent.Executors
import java.util.concurrent.atomic.AtomicBoolean

class MainActivity : Activity() {

    private val bridge = MgoNativeBridge()
    private val io = Executors.newCachedThreadPool()
    private val wsActive = AtomicBoolean(false)

    private lateinit var statusView: TextView
    private lateinit var peersContainer: LinearLayout
    private lateinit var devicesContainer: LinearLayout
    private lateinit var mirrorOverlay: FrameLayout
    private lateinit var mirrorSurface: MirrorSurfaceView
    private lateinit var mirrorTitle: TextView

    @Volatile
    private var activeSessionId: String? = null
    @Volatile
    private var activeWsOutput: OutputStream? = null

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContentView(buildRootView())
        startEngine()
    }

    override fun onDestroy() {
        closeActiveMirror(asyncDelete = false)
        io.shutdownNow()
        bridge.close()
        super.onDestroy()
    }

    private fun buildRootView(): View {
        val root = FrameLayout(this).apply { setBackgroundColor(Color.parseColor("#0D0F12")) }

        val scroll = ScrollView(this)
        val col = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(36, 48, 36, 48)
        }

        val header = TextView(this).apply {
            text = "mgo"
            textSize = 24f
            setTextColor(Color.WHITE)
        }
        statusView = TextView(this).apply {
            text = "Starting embedded Rust core..."
            textSize = 12f
            setTextColor(Color.parseColor("#9AA4B2"))
            setPadding(0, 8, 0, 24)
        }

        val actionRow = LinearLayout(this).apply { orientation = LinearLayout.HORIZONTAL }
        val refreshBtn = Button(this).apply {
            text = "Refresh"
            setOnClickListener { refreshDiscovery() }
        }
        val selfBridgeBtn = Button(this).apply {
            text = "C1 Self-Bridge Settings"
            setOnClickListener {
                startActivity(Intent(Settings.ACTION_ACCESSIBILITY_SETTINGS))
            }
        }
        actionRow.addView(refreshBtn)
        actionRow.addView(selfBridgeBtn)

        val peersLabel = sectionHeader("Discovered Peers (LAN)")
        peersContainer = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }

        val devicesLabel = sectionHeader("Devices (Self & Paired)")
        devicesContainer = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }

        col.addView(header)
        col.addView(statusView)
        col.addView(actionRow)
        col.addView(peersLabel)
        col.addView(peersContainer)
        col.addView(devicesLabel)
        col.addView(devicesContainer)
        scroll.addView(col)
        root.addView(scroll)

        // Full-screen hardware mirror overlay
        mirrorOverlay = FrameLayout(this).apply {
            setBackgroundColor(Color.BLACK)
            visibility = View.GONE
        }
        mirrorSurface = MirrorSurfaceView(this).apply {
            onPointerEvent = { type, x, y -> sendWsHumanInput(type, x, y) }
        }
        mirrorOverlay.addView(
            mirrorSurface,
            FrameLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.MATCH_PARENT),
        )

        val topBar = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            setBackgroundColor(Color.parseColor("#AA000000"))
            setPadding(24, 24, 24, 24)
            gravity = Gravity.CENTER_VERTICAL
        }
        val closeBtn = Button(this).apply {
            text = "Close"
            setOnClickListener { closeActiveMirror() }
        }
        mirrorTitle = TextView(this).apply {
            text = "Mirror"
            setTextColor(Color.WHITE)
            setPadding(20, 0, 20, 0)
            layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
        }
        val takeoverBtn = Button(this).apply {
            text = "0ms Takeover"
            setOnClickListener {
                val sid = activeSessionId ?: return@setOnClickListener
                io.execute { bridge.humanTakeoverJson(sid) }
            }
        }
        topBar.addView(closeBtn)
        topBar.addView(mirrorTitle)
        topBar.addView(takeoverBtn)
        mirrorOverlay.addView(
            topBar,
            FrameLayout.LayoutParams(ViewGroup.LayoutParams.MATCH_PARENT, ViewGroup.LayoutParams.WRAP_CONTENT, Gravity.TOP),
        )

        root.addView(mirrorOverlay)
        return root
    }

    private fun sectionHeader(title: String): TextView = TextView(this).apply {
        text = title
        textSize = 14f
        setTextColor(Color.parseColor("#CBD5E1"))
        setPadding(0, 28, 0, 12)
    }

    private fun startEngine() {
        io.execute {
            val cfg = JSONObject()
                .put("bind_addr", "127.0.0.1:0")
                .put("mock", false)
                .put("node_name", Build.MODEL ?: "Android")
                .put("platform", "android")
                .put("enable_lan_discovery", true)
                .put("android_self_addr", "127.0.0.1:${MgoSelfBridgeService.DEFAULT_PORT}")
                .toString()

            val started = bridge.start(cfg)
            val url = bridge.baseUrl()
            runOnUiThread {
                statusView.text = if (started && url != null) {
                    "Loopback Rust core ready at $url (C1 bridge: 127.0.0.1:${MgoSelfBridgeService.DEFAULT_PORT})"
                } else {
                    "Failed to start embedded mgo-mobile-ffi engine"
                }
            }
            if (started) refreshDiscovery()
        }
    }

    private fun refreshDiscovery() {
        io.execute {
            val raw = bridge.discoverPeersJson()
            val json = runCatching { JSONObject(raw) }.getOrNull() ?: return@execute
            val peers = json.optJSONArray("discovered_peers") ?: JSONArray()
            val devices = json.optJSONArray("devices") ?: JSONArray()
            runOnUiThread {
                renderPeers(peers)
                renderDevices(devices)
            }
        }
    }

    private fun renderPeers(peers: JSONArray) {
        peersContainer.removeAllViews()
        if (peers.length() == 0) {
            peersContainer.addView(mutedLine("Listening for Ed25519 LAN beacons..."))
            return
        }
        for (i in 0 until peers.length()) {
            val p = peers.getJSONObject(i)
            val name = p.optString("display_name", p.optString("node_id"))
            val addr = p.optString("peer_addr")
            val row = Button(this).apply {
                text = "Pair: $name ($addr)"
                setOnClickListener { showPairingDialog(name, addr) }
            }
            peersContainer.addView(row)
        }
    }

    private fun renderDevices(devices: JSONArray) {
        devicesContainer.removeAllViews()
        if (devices.length() == 0) {
            devicesContainer.addView(mutedLine("No devices yet. Enable C1 Accessibility bridge or pair a peer."))
            return
        }
        for (i in 0 until devices.length()) {
            val d = devices.getJSONObject(i)
            val id = d.optString("id")
            val name = d.optString("name", id)
            val state = d.optString("state")
            val btn = Button(this).apply {
                text = "$name [$state]"
                isEnabled = state == "ready"
                setOnClickListener { openMirror(id, name) }
            }
            devicesContainer.addView(btn)
        }
    }

    private fun mutedLine(msg: String): TextView = TextView(this).apply {
        text = msg
        textSize = 12f
        setTextColor(Color.parseColor("#64748B"))
        setPadding(0, 6, 0, 6)
    }

    private fun showPairingDialog(peerName: String, peerUrl: String) {
        val layout = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(40, 24, 40, 12)
        }
        val idInput = EditText(this).apply { hint = "Pairing ID (UUID)" }
        val codeInput = EditText(this).apply { hint = "6-Digit Code" }
        layout.addView(idInput)
        layout.addView(codeInput)

        AlertDialog.Builder(this)
            .setTitle("Pair with $peerName")
            .setMessage("Pairing alone grants zero control until authorized on the target node.")
            .setView(layout)
            .setPositiveButton("Confirm") { _, _ ->
                val pid = idInput.text.toString().trim()
                val code = codeInput.text.toString().trim()
                val payload = if (pid.isNotEmpty()) "$pid:$code" else code
                io.execute {
                    val res = bridge.pairConfirmJson(peerUrl, payload)
                    runOnUiThread {
                        statusView.text = "Pair result: $res"
                    }
                    refreshDiscovery()
                }
            }
            .setNegativeButton("Cancel", null)
            .show()
    }

    private fun openMirror(deviceId: String, deviceName: String) {
        val baseUrl = bridge.baseUrl() ?: return
        io.execute {
            val conn = (URL("$baseUrl/api/v2/sessions").openConnection() as HttpURLConnection).apply {
                requestMethod = "POST"
                doOutput = true
                setRequestProperty("Content-Type", "application/json")
            }
            conn.outputStream.use {
                it.write(JSONObject().put("device_id", deviceId).toString().toByteArray())
            }
            if (conn.responseCode !in 200..299) return@execute
            val body = conn.inputStream.bufferedReader().readText()
            val sid = JSONObject(body).getString("session_id")
            activeSessionId = sid
            runOnUiThread {
                mirrorTitle.text = deviceName
                mirrorOverlay.visibility = View.VISIBLE
            }
            connectMirrorWebSocket(baseUrl, sid)
        }
    }

    private fun closeActiveMirror(asyncDelete: Boolean = true) {
        wsActive.set(false)
        activeWsOutput = null
        val sid = activeSessionId
        activeSessionId = null
        mirrorSurface.releaseDecoder()
        runOnUiThread { mirrorOverlay.visibility = View.GONE }
        val baseUrl = bridge.baseUrl() ?: return
        if (sid != null && asyncDelete && !io.isShutdown) {
            io.execute {
                runCatching {
                    val conn = URL("$baseUrl/api/v2/sessions/$sid").openConnection() as HttpURLConnection
                    conn.requestMethod = "DELETE"
                    conn.responseCode
                }
            }
        }
    }

    private fun sendWsHumanInput(type: String, x: Int, y: Int) {
        val sid = activeSessionId ?: return
        val payload = JSONObject().put("type", type).put("x", x).put("y", y).toString()
        io.execute {
            bridge.sendActionJson(sid, payload)
        }
    }

    /** Minimal RFC 6455 loopback WebSocket reader (zero OkHttp dependency). */
    private fun connectMirrorWebSocket(baseUrl: String, sessionId: String) {
        wsActive.set(true)
        val uri = URI(baseUrl)
        val host = uri.host ?: "127.0.0.1"
        val port = if (uri.port > 0) uri.port else 80
        val path = "/ws/v2/sessions/$sessionId/mirror"

        runCatching {
            Socket(host, port).use { sock ->
                val out = sock.getOutputStream()
                activeWsOutput = out
                val keyBytes = ByteArray(16).also { SecureRandom().nextBytes(it) }
                val wsKey = Base64.getEncoder().encodeToString(keyBytes)
                val handshake = "GET $path HTTP/1.1\r\n" +
                    "Host: $host:$port\r\n" +
                    "Upgrade: websocket\r\n" +
                    "Connection: Upgrade\r\n" +
                    "Sec-WebSocket-Key: $wsKey\r\n" +
                    "Sec-WebSocket-Version: 13\r\n\r\n"
                out.write(handshake.toByteArray(Charsets.US_ASCII))
                out.flush()

                val input = DataInputStream(BufferedInputStream(sock.getInputStream()))
                // Consume HTTP 101 response headers
                var prev = 0
                val hdrBuf = ByteArrayOutputStream()
                while (wsActive.get()) {
                    val b = input.read()
                    if (b < 0) return
                    hdrBuf.write(b)
                    val s = hdrBuf.toString("US-ASCII")
                    if (s.endsWith("\r\n\r\n")) break
                    prev = b
                }
                if (prev < 0) return

                while (wsActive.get()) {
                    val b0 = input.readUnsignedByte()
                    val b1 = input.readUnsignedByte()
                    val opcode = b0 and 0x0F
                    var len = (b1 and 0x7F).toLong()
                    if (len == 126L) len = input.readUnsignedShort().toLong()
                    else if (len == 127L) len = input.readLong()
                    if (len < 0 || len > 16 * 1024 * 1024) break
                    val payload = ByteArray(len.toInt())
                    input.readFully(payload)
                    when (opcode) {
                        0x1 -> {
                            val msg = runCatching { JSONObject(String(payload, Charsets.UTF_8)) }.getOrNull()
                            if (msg?.optString("type") == "init") {
                                val w = msg.optInt("width", 360)
                                val h = msg.optInt("height", 640)
                                mirrorSurface.targetWidth = w
                                mirrorSurface.targetHeight = h
                            }
                        }
                        0x2 -> mirrorSurface.feedWireFrame(payload)
                        0x8 -> break
                    }
                }
            }
        }
    }
}
