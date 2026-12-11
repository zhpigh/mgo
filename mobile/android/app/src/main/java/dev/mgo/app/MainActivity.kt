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
import android.graphics.Typeface
import android.graphics.drawable.GradientDrawable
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
import java.net.Proxy
import java.net.Socket
import java.net.URI
import java.net.URL
import java.security.SecureRandom
import java.util.Base64
import java.util.concurrent.Executors
import java.util.concurrent.ScheduledFuture
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean
import java.util.concurrent.atomic.AtomicLong
import kotlin.math.min

class MainActivity : Activity() {

    companion object {
        /** Bounded exponential backoff schedule: 500ms -> 1s -> 2s -> 4s -> 5s. */
        private val RECONNECT_BACKOFF_MS = longArrayOf(500L, 1_000L, 2_000L, 4_000L, 5_000L)
        private const val APPROVAL_POLL_MS = 1_500L
        private const val APPROVAL_TICK_MS = 1_000L
    }

    private sealed class WsDisconnectOutcome {
        object Transient : WsDisconnectOutcome()
        data class Terminal(val reason: String) : WsDisconnectOutcome()
    }

    private val bridge = MgoNativeBridge()
    private val io = Executors.newCachedThreadPool()
    private val scheduler = Executors.newSingleThreadScheduledExecutor()
    private val wsActive = AtomicBoolean(false)
    private val wsGeneration = AtomicLong(0L)
    private val destroyed = AtomicBoolean(false)

    private lateinit var statusView: TextView
    private lateinit var readinessBadgeCard: LinearLayout
    private lateinit var readinessBadgeTitle: TextView
    private lateinit var readinessBadgeDetail: TextView
    private lateinit var readinessWizardOverlay: ReadinessWizardOverlay
    private lateinit var peersContainer: LinearLayout
    private lateinit var devicesContainer: LinearLayout
    private lateinit var mirrorOverlay: FrameLayout
    private lateinit var mirrorSurface: MirrorSurfaceView
    private lateinit var mirrorTitle: TextView
    private lateinit var releaseBtn: Button
    private lateinit var approvalBanner: LinearLayout
    private lateinit var approvalHeaderView: TextView
    private lateinit var approvalTtlView: TextView
    private lateinit var approvalReasonView: TextView
    private lateinit var approvalApproveBtn: Button
    private lateinit var approvalDismissBtn: Button

    @Volatile
    private var activeSessionId: String? = null
    @Volatile
    private var activeDeviceName: String = "mgo"
    @Volatile
    private var activeOwnerKind: String = "idle"
    @Volatile
    private var activeFenceEpoch: Long = 1L
    @Volatile
    private var activeWsOutput: OutputStream? = null
    @Volatile
    private var activeWsSocket: Socket? = null
    @Volatile
    private var currentPendingApproval: PendingApprovalItem? = null
    @Volatile
    private var approvalBusyPendingId: String? = null

    private var approvalPollTask: ScheduledFuture<*>? = null
    private var approvalTickTask: ScheduledFuture<*>? = null

    override fun onCreate(savedInstanceState: Bundle?) {
        super.onCreate(savedInstanceState)
        setContentView(buildRootView())
        if (!AndroidReadinessChecker.hasSeenOnboarding(this)) {
            readinessWizardOverlay.show()
        }
        startEngine()
        refreshReadiness()
    }

    override fun onResume() {
        super.onResume()
        refreshReadiness()
    }

    override fun onDestroy() {
        destroyed.set(true)
        closeActiveMirror(asyncDelete = false)
        scheduler.shutdownNow()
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
            typeface = Typeface.DEFAULT_BOLD
            setTextColor(Color.WHITE)
        }
        statusView = TextView(this).apply {
            text = "Starting embedded Rust core..."
            textSize = 12f
            setTextColor(Color.parseColor("#9AA4B2"))
            setPadding(0, 8, 0, 18)
        }

        // Top readiness badge: always shows live green-light progress and reopens wizard anytime.
        readinessBadgeCard = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(30, 24, 30, 24)
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
            ).apply {
                bottomMargin = 24
            }
            background = GradientDrawable().apply {
                shape = GradientDrawable.RECTANGLE
                cornerRadius = 28f
                setColor(Color.parseColor("#2A1B0A"))
                setStroke(2, Color.parseColor("#F59E0B"))
            }
            setOnClickListener {
                readinessWizardOverlay.show()
                refreshReadiness()
            }
        }
        readinessBadgeTitle = TextView(this).apply {
            text = "连接电脑前准备：检测中..."
            textSize = 14f
            typeface = Typeface.DEFAULT_BOLD
            setTextColor(Color.WHITE)
        }
        readinessBadgeDetail = TextView(this).apply {
            text = "点击查看一步一步绿灯向导 ›"
            textSize = 12f
            setTextColor(Color.parseColor("#FDE68A"))
            setPadding(0, 6, 0, 0)
        }
        readinessBadgeCard.addView(readinessBadgeTitle)
        readinessBadgeCard.addView(readinessBadgeDetail)

        val actionRow = LinearLayout(this).apply { orientation = LinearLayout.HORIZONTAL }
        val refreshBtn = Button(this).apply {
            text = "Refresh"
            setOnClickListener {
                refreshDiscovery()
                refreshReadiness()
            }
        }
        val wizardBtn = Button(this).apply {
            text = "绿灯准备向导"
            setOnClickListener {
                readinessWizardOverlay.show()
                refreshReadiness()
            }
        }
        val selfBridgeBtn = Button(this).apply {
            text = "C1 无障碍设置"
            setOnClickListener {
                startActivity(Intent(Settings.ACTION_ACCESSIBILITY_SETTINGS))
            }
        }
        actionRow.addView(refreshBtn)
        actionRow.addView(wizardBtn)
        actionRow.addView(selfBridgeBtn)

        val peersLabel = sectionHeader("Discovered Peers (LAN)")
        peersContainer = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }

        val devicesLabel = sectionHeader("Devices (Self & Paired)")
        devicesContainer = LinearLayout(this).apply { orientation = LinearLayout.VERTICAL }

        col.addView(header)
        col.addView(statusView)
        col.addView(readinessBadgeCard)
        col.addView(actionRow)
        col.addView(peersLabel)
        col.addView(peersContainer)
        col.addView(devicesLabel)
        col.addView(devicesContainer)
        scroll.addView(col)
        root.addView(scroll)

        // Step-by-step "All Green Lights" readiness onboarding wizard overlay
        readinessWizardOverlay = ReadinessWizardOverlay(
            activity = this,
            onRefreshRequested = { refreshReadiness() },
            onToggleOemConfirmed = { confirmed ->
                AndroidReadinessChecker.setOemConfirmed(this, confirmed)
                refreshReadiness()
            },
            onDismissRequested = {
                AndroidReadinessChecker.markOnboardingSeen(this)
                readinessWizardOverlay.hide()
            },
        )
        root.addView(
            readinessWizardOverlay.rootView,
            FrameLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.MATCH_PARENT,
            ),
        )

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

        val topOverlay = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
        }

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
            text = "mgo"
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
        releaseBtn = Button(this).apply {
            text = "Release"
            visibility = View.GONE
            setOnClickListener {
                val sid = activeSessionId ?: return@setOnClickListener
                io.execute { bridge.releaseHumanControl(sid) }
            }
        }
        topBar.addView(closeBtn)
        topBar.addView(mirrorTitle)
        topBar.addView(takeoverBtn)
        topBar.addView(releaseBtn)
        topOverlay.addView(topBar)

        // Minimalist server-signed high-risk approval banner
        approvalBanner = LinearLayout(this).apply {
            orientation = LinearLayout.VERTICAL
            setBackgroundColor(Color.parseColor("#E61C1208"))
            setPadding(24, 18, 24, 18)
            visibility = View.GONE
        }
        val approvalHeaderRow = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
        }
        approvalHeaderView = TextView(this).apply {
            text = "High-Risk Approval"
            textSize = 13f
            setTextColor(Color.parseColor("#FDBA74"))
            layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
        }
        approvalTtlView = TextView(this).apply {
            text = "60s"
            textSize = 12f
            setTextColor(Color.parseColor("#FB923C"))
        }
        approvalHeaderRow.addView(approvalHeaderView)
        approvalHeaderRow.addView(approvalTtlView)

        approvalReasonView = TextView(this).apply {
            textSize = 12f
            setTextColor(Color.parseColor("#F1F5F9"))
            setPadding(0, 6, 0, 12)
        }

        val approvalActionsRow = LinearLayout(this).apply {
            orientation = LinearLayout.HORIZONTAL
        }
        approvalApproveBtn = Button(this).apply {
            text = "Approve"
            layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
            setOnClickListener { approveCurrentPending() }
        }
        approvalDismissBtn = Button(this).apply {
            text = "Dismiss"
            setOnClickListener { dismissCurrentPending() }
        }
        approvalActionsRow.addView(approvalApproveBtn)
        approvalActionsRow.addView(approvalDismissBtn)

        approvalBanner.addView(approvalHeaderRow)
        approvalBanner.addView(approvalReasonView)
        approvalBanner.addView(approvalActionsRow)
        topOverlay.addView(approvalBanner)

        mirrorOverlay.addView(
            topOverlay,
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
            refreshReadiness()
        }
    }

    private fun refreshReadiness() {
        if (destroyed.get() || io.isShutdown) return
        io.execute {
            val report = AndroidReadinessChecker.evaluate(this, bridge)
            val oemConfirmed = AndroidReadinessChecker.isOemConfirmed(this)
            if (destroyed.get()) return@execute
            runOnUiThread {
                renderReadinessBadge(report)
                readinessWizardOverlay.render(report, oemConfirmed)
            }
        }
    }

    private fun renderReadinessBadge(report: DeviceReadinessReport) {
        if (report.allGreen) {
            readinessBadgeCard.background = GradientDrawable().apply {
                shape = GradientDrawable.RECTANGLE
                cornerRadius = 28f
                setColor(Color.parseColor("#14532D"))
                setStroke(2, Color.parseColor("#22C55E"))
            }
            readinessBadgeTitle.text = "✓ 全部绿灯 · 已就绪，现在可以连接电脑与 AI 协同"
            readinessBadgeDetail.text = "${report.deviceName} · 点击查看就绪详情 ›"
            readinessBadgeDetail.setTextColor(Color.parseColor("#BBF7D0"))
        } else {
            readinessBadgeCard.background = GradientDrawable().apply {
                shape = GradientDrawable.RECTANGLE
                cornerRadius = 28f
                setColor(Color.parseColor("#2A1B0A"))
                setStroke(2, Color.parseColor("#F59E0B"))
            }
            readinessBadgeTitle.text = "连接电脑前准备：已就绪 ${report.requiredGreenCount}/${report.requiredTotalCount}"
            val next = report.nextBlockingStep()
            readinessBadgeDetail.text = if (next != null) {
                "下一步：Step ${next.stepNumber} ${next.title} · 点击去配置 ›"
            } else {
                "点击查看一步一步绿灯向导 ›"
            }
            readinessBadgeDetail.setTextColor(Color.parseColor("#FDE68A"))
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
            val conn = (URL("$baseUrl/api/v2/sessions").openConnection(Proxy.NO_PROXY) as HttpURLConnection).apply {
                requestMethod = "POST"
                doOutput = true
                connectTimeout = 5_000
                readTimeout = 5_000
                setRequestProperty("Content-Type", "application/json")
            }
            val sid = try {
                conn.outputStream.use {
                    it.write(JSONObject().put("device_id", deviceId).toString().toByteArray(Charsets.UTF_8))
                }
                if (conn.responseCode !in 200..299) return@execute
                val body = conn.inputStream.bufferedReader().use { it.readText() }
                JSONObject(body).getString("session_id")
            } finally {
                conn.disconnect()
            }
            if (destroyed.get()) return@execute

            activeSessionId = sid
            activeDeviceName = deviceName
            activeOwnerKind = "idle"
            activeFenceEpoch = 1L
            currentPendingApproval = null
            approvalBusyPendingId = null

            runOnUiThread {
                updateMirrorHeader(statusTag = "connecting")
                renderApprovalBanner(null)
                mirrorOverlay.visibility = View.VISIBLE
            }
            startApprovalPolling(sid)
            connectMirrorWebSocket(baseUrl, sid, deviceName)
        }
    }

    private fun closeActiveMirror(asyncDelete: Boolean = true) {
        wsActive.set(false)
        wsGeneration.incrementAndGet()
        stopApprovalPolling()
        val sock = activeWsSocket
        activeWsSocket = null
        activeWsOutput = null
        runCatching { sock?.close() }

        val sid = activeSessionId
        activeSessionId = null
        currentPendingApproval = null
        approvalBusyPendingId = null
        mirrorSurface.releaseDecoder(clearCachedConfig = true)
        if (!destroyed.get()) {
            runOnUiThread {
                renderApprovalBanner(null)
                mirrorOverlay.visibility = View.GONE
            }
        }
        val baseUrl = bridge.baseUrl() ?: return
        if (sid != null && asyncDelete && !io.isShutdown) {
            io.execute {
                runCatching {
                    val conn = URL("$baseUrl/api/v2/sessions/$sid")
                        .openConnection(Proxy.NO_PROXY) as HttpURLConnection
                    conn.requestMethod = "DELETE"
                    conn.connectTimeout = 3_000
                    conn.readTimeout = 3_000
                    try {
                        conn.responseCode
                    } finally {
                        conn.disconnect()
                    }
                }
            }
        }
    }

    private fun startApprovalPolling(sessionId: String) {
        stopApprovalPolling()
        if (destroyed.get() || scheduler.isShutdown) return
        approvalPollTask = scheduler.scheduleAtFixedRate(
            {
                if (destroyed.get() || activeSessionId != sessionId) return@scheduleAtFixedRate
                val items = bridge.fetchPendingApprovals(sessionId)
                val now = System.currentTimeMillis()
                val next = items.firstOrNull { it.expiresAtMs > now }
                currentPendingApproval = next
                if (!destroyed.get()) {
                    runOnUiThread { renderApprovalBanner(next) }
                }
            },
            0L,
            APPROVAL_POLL_MS,
            TimeUnit.MILLISECONDS,
        )
        approvalTickTask = scheduler.scheduleAtFixedRate(
            {
                if (destroyed.get() || activeSessionId != sessionId) return@scheduleAtFixedRate
                val item = currentPendingApproval ?: return@scheduleAtFixedRate
                val rem = item.remainingSeconds()
                if (rem <= 0L) {
                    currentPendingApproval = null
                    if (!destroyed.get()) {
                        runOnUiThread { renderApprovalBanner(null) }
                    }
                } else if (!destroyed.get()) {
                    runOnUiThread {
                        approvalTtlView.text = "${rem}s"
                        approvalTtlView.setTextColor(
                            Color.parseColor(if (rem <= 10L) "#EF4444" else "#FB923C"),
                        )
                    }
                }
            },
            APPROVAL_TICK_MS,
            APPROVAL_TICK_MS,
            TimeUnit.MILLISECONDS,
        )
    }

    private fun stopApprovalPolling() {
        approvalPollTask?.cancel(true)
        approvalPollTask = null
        approvalTickTask?.cancel(true)
        approvalTickTask = null
    }

    private fun renderApprovalBanner(item: PendingApprovalItem?) {
        if (item == null || item.remainingSeconds() <= 0L) {
            approvalBanner.visibility = View.GONE
            return
        }
        val rem = item.remainingSeconds()
        val busy = approvalBusyPendingId == item.pendingId
        approvalHeaderView.text = "High-Risk Approval • ${item.actionKind}"
        approvalTtlView.text = "${rem}s"
        approvalTtlView.setTextColor(
            Color.parseColor(if (rem <= 10L) "#EF4444" else "#FB923C"),
        )
        approvalReasonView.text = item.displayReason()
        approvalApproveBtn.text = if (busy) "Signing..." else "Approve"
        approvalApproveBtn.isEnabled = !busy && rem > 0L
        approvalDismissBtn.isEnabled = !busy
        approvalBanner.visibility = View.VISIBLE
    }

    private fun approveCurrentPending() {
        val sid = activeSessionId ?: return
        val item = currentPendingApproval ?: return
        if (approvalBusyPendingId != null) return
        approvalBusyPendingId = item.pendingId
        renderApprovalBanner(item)
        io.execute {
            val res = bridge.approvePending(sid, item.pendingId, approver = "android-shell")
            approvalBusyPendingId = null
            if (res.isSuccess) {
                currentPendingApproval = null
                if (!destroyed.get()) {
                    runOnUiThread {
                        renderApprovalBanner(null)
                        statusView.text = "Approved ${item.actionKind} (daemon-signed token issued)"
                    }
                }
            } else if (!destroyed.get()) {
                val errMsg = res.exceptionOrNull()?.message ?: "approval failed"
                runOnUiThread {
                    renderApprovalBanner(currentPendingApproval)
                    statusView.text = "Approval error: $errMsg"
                }
            }
        }
    }

    private fun dismissCurrentPending() {
        val item = currentPendingApproval ?: return
        currentPendingApproval = null
        renderApprovalBanner(null)
        io.execute {
            bridge.dismissPendingApproval(item.pendingId)
        }
    }

    private fun updateMirrorHeader(statusTag: String? = null) {
        val suffix = when {
            statusTag != null -> " • $statusTag"
            else -> " • $activeOwnerKind (f$activeFenceEpoch)"
        }
        mirrorTitle.text = "$activeDeviceName$suffix"
        releaseBtn.visibility = if (activeOwnerKind == "human") View.VISIBLE else View.GONE
    }

    private fun sendWsHumanInput(type: String, x: Int, y: Int) {
        val sid = activeSessionId ?: return
        val payload = JSONObject().put("type", type).put("x", x).put("y", y).toString()
        io.execute {
            bridge.sendActionJson(sid, payload)
        }
    }

    /**
     * Minimal RFC 6455 loopback WebSocket reader (zero OkHttp dependency) with bounded
     * exponential-backoff reconnect (500ms -> 1s -> 2s -> 4s -> 5s).
     * Stops immediately with 0 retries on HTTP 403/404, WS close 4003 / PEER_REVOKED,
     * session close, or Activity onDestroy().
     */
    private fun connectMirrorWebSocket(baseUrl: String, sessionId: String, deviceName: String) {
        val gen = wsGeneration.incrementAndGet()
        wsActive.set(true)
        var backoffIdx = 0

        while (wsActive.get() && wsGeneration.get() == gen && !destroyed.get() && !isFinishing) {
            val outcome = runSingleWebSocketAttempt(
                baseUrl = baseUrl,
                sessionId = sessionId,
                gen = gen,
                onConnected = {
                    backoffIdx = 0
                    if (!destroyed.get()) {
                        runOnUiThread { updateMirrorHeader() }
                    }
                },
            )

            if (!wsActive.get() || wsGeneration.get() != gen || destroyed.get() || isFinishing) {
                break
            }

            when (outcome) {
                is WsDisconnectOutcome.Terminal -> {
                    // Fail closed: 0 retries on 403 / PEER_REVOKED / closed session.
                    wsActive.set(false)
                    if (!destroyed.get()) {
                        runOnUiThread {
                            updateMirrorHeader(statusTag = "stopped (${outcome.reason})")
                            statusView.text = "Mirror $deviceName stopped: ${outcome.reason}"
                        }
                    }
                    break
                }
                is WsDisconnectOutcome.Transient -> {
                    val delayMs = RECONNECT_BACKOFF_MS[min(backoffIdx, RECONNECT_BACKOFF_MS.lastIndex)]
                    if (backoffIdx + 1 < RECONNECT_BACKOFF_MS.size) {
                        backoffIdx += 1
                    }
                    if (!destroyed.get()) {
                        runOnUiThread { updateMirrorHeader(statusTag = "reconnecting...") }
                    }
                    try {
                        Thread.sleep(delayMs)
                    } catch (_: InterruptedException) {
                        break
                    }
                }
            }
        }
    }

    private fun runSingleWebSocketAttempt(
        baseUrl: String,
        sessionId: String,
        gen: Long,
        onConnected: () -> Unit,
    ): WsDisconnectOutcome {
        val uri = runCatching { URI(baseUrl) }.getOrNull()
            ?: return WsDisconnectOutcome.Terminal("invalid URL")
        val host = uri.host ?: "127.0.0.1"
        val port = if (uri.port > 0) uri.port else 80
        val path = "/ws/v2/sessions/$sessionId/mirror"

        return try {
            Socket(host, port).use { sock ->
                activeWsSocket = sock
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
                val hdrBuf = ByteArrayOutputStream()
                while (wsActive.get() && wsGeneration.get() == gen && !destroyed.get()) {
                    val b = input.read()
                    if (b < 0) return WsDisconnectOutcome.Transient
                    hdrBuf.write(b)
                    val s = hdrBuf.toString("US-ASCII")
                    if (s.endsWith("\r\n\r\n")) break
                    if (hdrBuf.size() > 16 * 1024) {
                        return WsDisconnectOutcome.Transient
                    }
                }

                val headerText = hdrBuf.toString("US-ASCII")
                val statusLine = headerText.lineSequence().firstOrNull().orEmpty()
                val statusCode = statusLine.split(" ").getOrNull(1)?.toIntOrNull()
                if (statusCode != 101) {
                    val extra = readAvailableErrorSnippet(input)
                    val combined = "$headerText $extra"
                    if (statusCode == 403 || combined.contains("PEER_REVOKED", ignoreCase = true)) {
                        return WsDisconnectOutcome.Terminal("PEER_REVOKED")
                    }
                    if (statusCode == 404) {
                        return WsDisconnectOutcome.Terminal("session closed")
                    }
                    return WsDisconnectOutcome.Transient
                }

                onConnected()

                while (wsActive.get() && wsGeneration.get() == gen && !destroyed.get()) {
                    val b0 = input.readUnsignedByte()
                    val b1 = input.readUnsignedByte()
                    val opcode = b0 and 0x0F
                    var len = (b1 and 0x7F).toLong()
                    if (len == 126L) len = input.readUnsignedShort().toLong()
                    else if (len == 127L) len = input.readLong()
                    if (len < 0 || len > 16 * 1024 * 1024) return WsDisconnectOutcome.Transient
                    val payload = ByteArray(len.toInt())
                    input.readFully(payload)
                    when (opcode) {
                        0x1 -> {
                            val text = String(payload, Charsets.UTF_8)
                            if (text.contains("PEER_REVOKED", ignoreCase = true)) {
                                return WsDisconnectOutcome.Terminal("PEER_REVOKED")
                            }
                            val msg = runCatching { JSONObject(text) }.getOrNull()
                            if (msg != null) {
                                val msgType = msg.optString("type")
                                if (msgType == "init") {
                                    val w = msg.optInt("width", 360)
                                    val h = msg.optInt("height", 640)
                                    mirrorSurface.targetWidth = w
                                    mirrorSurface.targetHeight = h
                                    onConnected()
                                }
                                msg.optJSONObject("owner")?.optString("kind")?.takeIf { it.isNotEmpty() }?.let {
                                    activeOwnerKind = it
                                }
                                if (msg.has("fence_epoch")) {
                                    activeFenceEpoch = msg.optLong("fence_epoch", activeFenceEpoch)
                                }
                                if (!destroyed.get()) {
                                    runOnUiThread { updateMirrorHeader() }
                                }
                            }
                        }
                        0x2 -> mirrorSurface.feedWireFrame(payload)
                        0x8 -> {
                            val closeCode = if (payload.size >= 2) {
                                ((payload[0].toInt() and 0xFF) shl 8) or (payload[1].toInt() and 0xFF)
                            } else {
                                1000
                            }
                            val closeReason = if (payload.size > 2) {
                                String(payload, 2, payload.size - 2, Charsets.UTF_8)
                            } else {
                                ""
                            }
                            if (closeCode == 4003 || closeReason.contains("PEER_REVOKED", ignoreCase = true)) {
                                return WsDisconnectOutcome.Terminal("PEER_REVOKED")
                            }
                            return WsDisconnectOutcome.Transient
                        }
                        0x9 -> sendMaskedPong(out, payload)
                    }
                }
                WsDisconnectOutcome.Transient
            }
        } catch (_: Exception) {
            WsDisconnectOutcome.Transient
        } finally {
            activeWsSocket = null
            activeWsOutput = null
        }
    }

    private fun readAvailableErrorSnippet(input: DataInputStream): String {
        val avail = runCatching { input.available() }.getOrDefault(0).coerceIn(0, 1024)
        if (avail <= 0) return ""
        val buf = ByteArray(avail)
        val n = runCatching { input.read(buf) }.getOrDefault(0)
        return if (n > 0) String(buf, 0, n, Charsets.UTF_8) else ""
    }

    private fun sendMaskedPong(out: OutputStream, payload: ByteArray) {
        if (payload.size > 125) return
        val mask = ByteArray(4).also { SecureRandom().nextBytes(it) }
        val frame = ByteArray(2 + 4 + payload.size)
        frame[0] = 0x8A.toByte()
        frame[1] = (0x80 or payload.size).toByte()
        System.arraycopy(mask, 0, frame, 2, 4)
        for (i in payload.indices) {
            frame[6 + i] = (payload[i].toInt() xor mask[i % 4].toInt()).toByte()
        }
        runCatching {
            out.write(frame)
            out.flush()
        }
    }
}
