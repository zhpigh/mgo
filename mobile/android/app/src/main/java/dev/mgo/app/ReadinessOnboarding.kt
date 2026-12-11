// SPDX-License-Identifier: Apache-2.0
//
// Step-by-step "All Green Lights" Permission & Readiness Onboarding Wizard for mgo Android.
// Mirrors crates/mgo-core/src/readiness.rs schema 1-to-1 for both human operators and AI harnesses.
// Pure Android platform APIs only (minSdk 26+, zero external libraries).

package dev.mgo.app

import android.app.Activity
import android.app.NotificationManager
import android.content.Context
import android.content.Intent
import android.graphics.Color
import android.graphics.Typeface
import android.graphics.drawable.GradientDrawable
import android.os.Build
import android.provider.Settings
import android.view.Gravity
import android.view.View
import android.view.ViewGroup
import android.widget.Button
import android.widget.LinearLayout
import android.widget.ScrollView
import android.widget.TextView
import dev.mgo.selfbridge.MgoSelfBridgeService
import org.json.JSONArray
import org.json.JSONObject
import java.io.BufferedReader
import java.io.InputStreamReader
import java.io.OutputStreamWriter
import java.net.HttpURLConnection
import java.net.InetSocketAddress
import java.net.Proxy
import java.net.Socket
import java.net.URL

enum class ReadinessLight(val wireValue: String) {
    GREEN("green"),
    AMBER("amber"),
    RED("red"),
}

enum class AndroidOemProfile(
    val switchLabel: String?,
    val hint: String?,
) {
    OPLUS(
        switchLabel = "禁止权限监控",
        hint = "OPPO / OnePlus / Realme：在「开发者选项」底部开启「禁止权限监控」（关闭权限监控拦截）",
    ),
    XIAOMI(
        switchLabel = "USB 调试（安全设置）",
        hint = "Xiaomi / Redmi / POCO：在「开发者选项」开启「USB 调试（安全设置）」",
    ),
    VIVO(
        switchLabel = "USB 模拟点击",
        hint = "Vivo / iQOO：在「开发者选项」开启「USB 模拟点击」",
    ),
    HUAWEI_HONOR(
        switchLabel = "仅充电模式下允许 ADB 调试",
        hint = "Huawei / Honor：在「开发者选项」开启「仅充电模式下允许 ADB 调试」",
    ),
    STANDARD(
        switchLabel = null,
        hint = null,
    );

    companion object {
        fun detect(manufacturer: String?, brand: String?): AndroidOemProfile {
            val combined = buildString {
                if (!manufacturer.isNullOrBlank()) append(manufacturer.trim().lowercase())
                if (!brand.isNullOrBlank()) {
                    if (isNotEmpty()) append(' ')
                    append(brand.trim().lowercase())
                }
            }
            return when {
                combined.contains("oppo") ||
                    combined.contains("oneplus") ||
                    combined.contains("realme") ||
                    combined.contains("oplus") -> OPLUS
                combined.contains("xiaomi") ||
                    combined.contains("redmi") ||
                    combined.contains("poco") -> XIAOMI
                combined.contains("vivo") || combined.contains("iqoo") -> VIVO
                combined.contains("huawei") || combined.contains("honor") -> HUAWEI_HONOR
                else -> STANDARD
            }
        }
    }
}

data class ReadinessStep(
    val stepNumber: Int,
    val id: String,
    val title: String,
    val description: String,
    val light: ReadinessLight,
    val required: Boolean,
    val actionHint: String,
    val oemHint: String? = null,
    val settingsUriOrPath: String? = null,
    val actionButtonLabel: String = "去开启",
) {
    fun toJson(): JSONObject = JSONObject().apply {
        put("step_number", stepNumber)
        put("id", id)
        put("title", title)
        put("description", description)
        put("light", light.wireValue)
        put("required", required)
        put("action_hint", actionHint)
        if (oemHint != null) put("oem_hint", oemHint)
        if (settingsUriOrPath != null) put("settings_uri_or_path", settingsUriOrPath)
    }
}

data class DeviceReadinessReport(
    val platform: String = "android",
    val deviceName: String,
    val manufacturer: String?,
    val oemProfile: AndroidOemProfile,
    val allGreen: Boolean,
    val requiredGreenCount: Int,
    val requiredTotalCount: Int,
    val summary: String,
    val steps: List<ReadinessStep>,
) {
    fun nextBlockingStep(): ReadinessStep? =
        steps.firstOrNull { it.required && it.light != ReadinessLight.GREEN }

    fun toJson(): JSONObject {
        val blockingIds = JSONArray()
        steps.filter { it.required && it.light != ReadinessLight.GREEN }
            .forEach { blockingIds.put(it.id) }
        val next = nextBlockingStep()
        val nextInstruction = next?.let { step ->
            if (!step.oemHint.isNullOrEmpty()) {
                "Step ${step.stepNumber} (${step.title}): ${step.actionHint} [${step.oemHint}]"
            } else {
                "Step ${step.stepNumber} (${step.title}): ${step.actionHint}"
            }
        }
        val aiRemediation = JSONObject().apply {
            put("ready_for_connection", allGreen)
            put("blocking_step_ids", blockingIds)
            if (next != null) {
                put("next_step_id", next.id)
                put("next_human_instruction", nextInstruction)
            }
            put("suggested_commands", JSONArray().put("adb devices -l").put("mgo doctor --json"))
            put("can_auto_remediate", false)
        }
        val stepsJson = JSONArray()
        steps.forEach { stepsJson.put(it.toJson()) }
        return JSONObject().apply {
            put("schema_version", 1)
            put("platform", platform)
            put("device_name", deviceName)
            if (!manufacturer.isNullOrBlank()) put("manufacturer", manufacturer)
            put("all_green", allGreen)
            put("required_green_count", requiredGreenCount)
            put("required_total_count", requiredTotalCount)
            put("summary", summary)
            put("steps", stepsJson)
            put("ai_remediation", aiRemediation)
        }
    }
}

/**
 * Live Android API readiness evaluator.
 * Safe, read-only checks only; never persists frame or free-text content.
 */
object AndroidReadinessChecker {
    private const val PREFS_NAME = "mgo_readiness_prefs"
    private const val KEY_ONBOARDING_SEEN = "onboarding_seen"
    private const val KEY_OEM_CONFIRMED = "oem_security_injection_confirmed"

    fun hasSeenOnboarding(context: Context): Boolean =
        context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
            .getBoolean(KEY_ONBOARDING_SEEN, false)

    fun markOnboardingSeen(context: Context) {
        context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
            .edit()
            .putBoolean(KEY_ONBOARDING_SEEN, true)
            .apply()
    }

    fun isOemConfirmed(context: Context): Boolean =
        context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
            .getBoolean(KEY_OEM_CONFIRMED, false)

    fun setOemConfirmed(context: Context, confirmed: Boolean) {
        context.getSharedPreferences(PREFS_NAME, Context.MODE_PRIVATE)
            .edit()
            .putBoolean(KEY_OEM_CONFIRMED, confirmed)
            .apply()
    }

    fun evaluate(context: Context, bridge: MgoNativeBridge): DeviceReadinessReport {
        val resolver = context.contentResolver
        val devOptionsEnabled = runCatching {
            Settings.Global.getInt(resolver, Settings.Global.DEVELOPMENT_SETTINGS_ENABLED, 0) == 1
        }.getOrDefault(false)

        val usbDebuggingEnabled = runCatching {
            Settings.Global.getInt(resolver, Settings.Global.ADB_ENABLED, 0) == 1
        }.getOrDefault(false)

        // If USB debugging was turned off, clear manual OEM confirmation so status fails closed.
        if (!usbDebuggingEnabled && isOemConfirmed(context)) {
            setOemConfirmed(context, false)
        }

        val manufacturer = Build.MANUFACTURER?.trim().orEmpty()
        val brand = Build.BRAND?.trim().orEmpty()
        val deviceName = Build.MODEL?.trim()?.takeIf { it.isNotEmpty() } ?: "Android"
        val oem = AndroidOemProfile.detect(manufacturer, brand)

        val oemReady: Boolean? = when (oem) {
            AndroidOemProfile.STANDARD -> true
            else -> probeOemSecurityInjection(context, oem)
        }

        val accessibilityEnabled = isMgoAccessibilityEnabled(context) || probeSelfBridgeLoopback()
        val notificationsAllowed = areNotificationsAllowed(context)
        val coreHealthy = bridge.isRunning() && probeLoopbackCoreHealth(bridge.baseUrl())

        val step1 = ReadinessStep(
            stepNumber = 1,
            id = "developer_options",
            title = "开启「开发者选项」",
            description = if (devOptionsEnabled) {
                "系统开发者选项已开启。"
            } else {
                "前往「关于手机」连续点击版本号 7 次解锁开发者选项。"
            },
            light = if (devOptionsEnabled) ReadinessLight.GREEN else ReadinessLight.RED,
            required = true,
            actionHint = "前往「设置 → 关于手机」，连续点击版本号 7 次",
            settingsUriOrPath = if (devOptionsEnabled) {
                Settings.ACTION_APPLICATION_DEVELOPMENT_SETTINGS
            } else {
                Settings.ACTION_DEVICE_INFO_SETTINGS
            },
            actionButtonLabel = if (devOptionsEnabled) "查看" else "去开启",
        )

        val step2 = ReadinessStep(
            stepNumber = 2,
            id = "usb_debugging",
            title = "开启「USB 调试」",
            description = if (usbDebuggingEnabled) {
                "USB 调试（ADB）已开启，连接电脑后可立即识别。"
            } else {
                "打开开发者选项中的「USB 调试」，连线弹窗请点击「始终允许」。"
            },
            light = if (usbDebuggingEnabled) ReadinessLight.GREEN else ReadinessLight.RED,
            required = true,
            actionHint = "前往「开发者选项」开启「USB 调试」",
            settingsUriOrPath = Settings.ACTION_APPLICATION_DEVELOPMENT_SETTINGS,
            actionButtonLabel = if (usbDebuggingEnabled) "查看" else "去开启",
        )

        val step3Light = when (oem) {
            AndroidOemProfile.STANDARD -> ReadinessLight.GREEN
            else -> when (oemReady) {
                true -> ReadinessLight.GREEN
                false -> ReadinessLight.RED
                null -> ReadinessLight.AMBER
            }
        }
        val step3Desc = when (oem) {
            AndroidOemProfile.STANDARD ->
                "标准 Android 机型无需额外厂商安全注入开关，默认已就绪。"
            else -> {
                val label = oem.switchLabel ?: "厂商安全注入开关"
                when (step3Light) {
                    ReadinessLight.GREEN -> "已确认完成「$label」配置，允许安全触控与输入协同。"
                    ReadinessLight.RED -> "系统当前处于限制状态，请前往开发者选项配置「$label」。"
                    ReadinessLight.AMBER -> "检测到 ${manufacturer.ifEmpty { brand }} 机型，需配置「$label」后点击确认。"
                }
            }
        }
        val step3 = ReadinessStep(
            stepNumber = 3,
            id = "oem_security_injection",
            title = "厂商安全注入权限",
            description = step3Desc,
            light = step3Light,
            required = true,
            actionHint = oem.switchLabel?.let { "前往「开发者选项」配置「$it」" } ?: "无需额外操作",
            oemHint = oem.hint,
            settingsUriOrPath = Settings.ACTION_APPLICATION_DEVELOPMENT_SETTINGS,
            actionButtonLabel = if (oem == AndroidOemProfile.STANDARD) "已就绪" else "去开启",
        )

        val step4 = ReadinessStep(
            stepNumber = 4,
            id = "accessibility_self_bridge",
            title = "本机无障碍与屏幕控制服务（可选）",
            description = if (accessibilityEnabled) {
                "MgoSelfBridgeService 无障碍服务已就绪，支持本机自控（C1）与 AI 辅助。"
            } else {
                "按需启用：仅 USB 连接电脑投屏可不开启；需要手机本机自控与 AI 辅助时请启用 mgo。"
            },
            light = if (accessibilityEnabled) ReadinessLight.GREEN else ReadinessLight.AMBER,
            required = false,
            actionHint = "前往「无障碍设置」找到 mgo 并开启服务（按需启用）",
            settingsUriOrPath = Settings.ACTION_ACCESSIBILITY_SETTINGS,
            actionButtonLabel = if (accessibilityEnabled) "已启用" else "去开启",
        )

        val step5Light = when {
            coreHealthy && notificationsAllowed -> ReadinessLight.GREEN
            coreHealthy && !notificationsAllowed -> ReadinessLight.AMBER
            else -> ReadinessLight.RED
        }
        val step5Desc = when (step5Light) {
            ReadinessLight.GREEN -> "mgo 本机 Rust 桥接核心与通知保活状态正常。"
            ReadinessLight.AMBER -> "本机核心已启动，建议开启通知权限以避免后台连接状态被折叠。"
            ReadinessLight.RED -> "本机桥接核心正在启动或未就绪，请点击刷新检测。"
        }
        val step5 = ReadinessStep(
            stepNumber = 5,
            id = "background_and_bridge_health",
            title = "通知 / 后台保活与本机桥接自检",
            description = step5Desc,
            light = step5Light,
            required = true,
            actionHint = if (!notificationsAllowed) {
                "前往通知设置允许 mgo 发送连接状态通知"
            } else {
                "点击刷新检测验证本机 Rust 桥接核心状态"
            },
            settingsUriOrPath = Settings.ACTION_APP_NOTIFICATION_SETTINGS,
            actionButtonLabel = if (!notificationsAllowed) "去开启" else "自检",
        )

        val steps = listOf(step1, step2, step3, step4, step5)
        val requiredSteps = steps.filter { it.required }
        val greenCount = requiredSteps.count { it.light == ReadinessLight.GREEN }
        val totalCount = requiredSteps.size
        val allGreen = totalCount > 0 && greenCount == totalCount

        val summary = if (allGreen) {
            "全部绿灯 · 已就绪，现在可以连接电脑与 AI 协同"
        } else {
            "连接电脑前准备：已就绪 $greenCount/$totalCount"
        }

        return DeviceReadinessReport(
            deviceName = deviceName,
            manufacturer = manufacturer.ifEmpty { brand.ifEmpty { null } },
            oemProfile = oem,
            allGreen = allGreen,
            requiredGreenCount = greenCount,
            requiredTotalCount = totalCount,
            summary = summary,
            steps = steps,
        )
    }

    private fun probeOemSecurityInjection(context: Context, oem: AndroidOemProfile): Boolean? {
        val resolver = context.contentResolver
        // Best-effort read-only probe of well-known OEM Settings keys; never fails if restricted.
        val autoDetected: Boolean? = runCatching {
            when (oem) {
                AndroidOemProfile.XIAOMI -> {
                    val v = Settings.Secure.getInt(resolver, "security_adb_input", -1)
                    if (v == 1) true else if (v == 0) false else null
                }
                AndroidOemProfile.VIVO -> {
                    val v = Settings.Secure.getInt(resolver, "usb_sim_click", -1)
                    if (v == 1) true else if (v == 0) false else null
                }
                AndroidOemProfile.HUAWEI_HONOR -> {
                    val v = Settings.Global.getInt(resolver, "adb_enabled_charge_only", -1)
                    if (v == 1) true else if (v == 0) false else null
                }
                AndroidOemProfile.OPLUS -> {
                    // ColorOS / OxygenOS restricts reading persist.sys.permission.enable from apps.
                    null
                }
                AndroidOemProfile.STANDARD -> true
            }
        }.getOrNull()

        if (autoDetected != null) return autoDetected
        return if (isOemConfirmed(context)) true else null
    }

    private fun isMgoAccessibilityEnabled(context: Context): Boolean {
        return runCatching {
            val resolver = context.contentResolver
            val enabledFlag = Settings.Secure.getInt(
                resolver,
                Settings.Secure.ACCESSIBILITY_ENABLED,
                0,
            )
            if (enabledFlag != 1) return false
            val services = Settings.Secure.getString(
                resolver,
                Settings.Secure.ENABLED_ACCESSIBILITY_SERVICES,
            ).orEmpty()
            services.contains(context.packageName, ignoreCase = true) &&
                services.contains("MgoSelfBridgeService", ignoreCase = true)
        }.getOrDefault(false)
    }

    private fun probeSelfBridgeLoopback(): Boolean {
        return runCatching {
            Socket().use { sock ->
                sock.connect(InetSocketAddress("127.0.0.1", MgoSelfBridgeService.DEFAULT_PORT), 300)
                sock.soTimeout = 500
                val writer = OutputStreamWriter(sock.getOutputStream(), Charsets.UTF_8)
                writer.write("""{"op":"health"}""" + "\n")
                writer.flush()
                val line = BufferedReader(InputStreamReader(sock.getInputStream(), Charsets.UTF_8))
                    .readLine()
                    ?: return false
                JSONObject(line).optBoolean("ok", false)
            }
        }.getOrDefault(false)
    }

    private fun areNotificationsAllowed(context: Context): Boolean {
        return runCatching {
            val nm = context.getSystemService(Context.NOTIFICATION_SERVICE) as? NotificationManager
            nm?.areNotificationsEnabled() ?: true
        }.getOrDefault(true)
    }

    private fun probeLoopbackCoreHealth(baseUrl: String?): Boolean {
        if (baseUrl.isNullOrBlank()) return false
        return runCatching {
            val conn = (URL("$baseUrl/api/v2/health").openConnection(Proxy.NO_PROXY) as HttpURLConnection).apply {
                requestMethod = "GET"
                connectTimeout = 800
                readTimeout = 800
            }
            try {
                conn.responseCode in 200..299
            } finally {
                conn.disconnect()
            }
        }.getOrDefault(false)
    }

    fun openSettingsForStep(activity: Activity, step: ReadinessStep, onRefresh: () -> Unit) {
        when (step.id) {
            "developer_options" -> {
                val primary = if (step.light == ReadinessLight.GREEN) {
                    Intent(Settings.ACTION_APPLICATION_DEVELOPMENT_SETTINGS)
                } else {
                    Intent(Settings.ACTION_DEVICE_INFO_SETTINGS)
                }
                startActivityWithFallback(
                    activity,
                    primary,
                    Intent(Settings.ACTION_APPLICATION_DEVELOPMENT_SETTINGS),
                    Intent(Settings.ACTION_SETTINGS),
                )
            }
            "usb_debugging", "oem_security_injection" -> {
                startActivityWithFallback(
                    activity,
                    Intent(Settings.ACTION_APPLICATION_DEVELOPMENT_SETTINGS),
                    Intent(Settings.ACTION_DEVICE_INFO_SETTINGS),
                    Intent(Settings.ACTION_SETTINGS),
                )
            }
            "accessibility_self_bridge" -> {
                startActivityWithFallback(
                    activity,
                    Intent(Settings.ACTION_ACCESSIBILITY_SETTINGS),
                    Intent(Settings.ACTION_SETTINGS),
                )
            }
            "background_and_bridge_health" -> {
                if (step.light == ReadinessLight.AMBER) {
                    val notifIntent = Intent(Settings.ACTION_APP_NOTIFICATION_SETTINGS).apply {
                        putExtra(Settings.EXTRA_APP_PACKAGE, activity.packageName)
                    }
                    startActivityWithFallback(
                        activity,
                        notifIntent,
                        Intent(Settings.ACTION_SETTINGS),
                    )
                } else {
                    onRefresh()
                }
            }
            else -> onRefresh()
        }
    }

    private fun startActivityWithFallback(activity: Activity, vararg intents: Intent) {
        for (intent in intents) {
            val started = runCatching {
                activity.startActivity(intent)
                true
            }.getOrDefault(false)
            if (started) return
        }
    }
}

/**
 * Apple-minimalist dark-mode step-by-step "All Green Lights" onboarding overlay.
 * Never hard-blocks exploring the rest of mgo; users can dismiss or reopen anytime.
 */
class ReadinessWizardOverlay(
    private val activity: Activity,
    private val onRefreshRequested: () -> Unit,
    private val onToggleOemConfirmed: (Boolean) -> Unit,
    private val onDismissRequested: () -> Unit,
) {
    val rootView: LinearLayout

    private val bannerCard: LinearLayout
    private val bannerTitle: TextView
    private val bannerSubtitle: TextView
    private val stepsContainer: LinearLayout
    private val continueBtn: Button

    init {
        rootView = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            setBackgroundColor(Color.parseColor("#F50A0C10"))
            setPadding(dp(20), dp(28), dp(20), dp(24))
            visibility = View.GONE
            isClickable = true
            isFocusable = true
        }

        // Top app title & close button
        val headerRow = LinearLayout(activity).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setPadding(0, 0, 0, dp(14))
        }
        val titleCol = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
        }
        val appTitle = TextView(activity).apply {
            text = "mgo · 连接准备向导"
            textSize = 20f
            typeface = Typeface.DEFAULT_BOLD
            setTextColor(Color.WHITE)
        }
        val appHint = TextView(activity).apply {
            text = "一路绿灯后，即可稳定连接电脑与 AI 协同"
            textSize = 12f
            setTextColor(Color.parseColor("#94A3B8"))
            setPadding(0, dp(3), 0, 0)
        }
        titleCol.addView(appTitle)
        titleCol.addView(appHint)

        val closeBtn = styledPillButton(
            label = "稍后配置",
            bgColor = Color.parseColor("#1E293B"),
            textColor = Color.parseColor("#CBD5E1"),
        ) {
            onDismissRequested()
        }
        headerRow.addView(titleCol)
        headerRow.addView(closeBtn)
        rootView.addView(headerRow)

        // Dynamic progress banner (Amber while incomplete -> Vivid Green when all required steps pass)
        bannerCard = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            setPadding(dp(16), dp(14), dp(16), dp(14))
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
            ).apply {
                bottomMargin = dp(14)
            }
        }
        bannerTitle = TextView(activity).apply {
            textSize = 15f
            typeface = Typeface.DEFAULT_BOLD
            setTextColor(Color.WHITE)
        }
        bannerSubtitle = TextView(activity).apply {
            textSize = 12f
            setPadding(0, dp(4), 0, 0)
            setTextColor(Color.parseColor("#E2E8F0"))
        }
        bannerCard.addView(bannerTitle)
        bannerCard.addView(bannerSubtitle)
        rootView.addView(bannerCard)

        // Scrollable numbered step cards
        val scroll = ScrollView(activity).apply {
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                0,
                1f,
            )
        }
        stepsContainer = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
        }
        scroll.addView(stepsContainer)
        rootView.addView(scroll)

        // Footer actions
        val footerRow = LinearLayout(activity).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setPadding(0, dp(14), 0, 0)
        }
        val refreshBtn = styledPillButton(
            label = "刷新检测",
            bgColor = Color.parseColor("#1E293B"),
            textColor = Color.WHITE,
        ) {
            onRefreshRequested()
        }.apply {
            layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f).apply {
                marginEnd = dp(10)
            }
        }
        continueBtn = styledPillButton(
            label = "先逛逛主界面",
            bgColor = Color.parseColor("#334155"),
            textColor = Color.WHITE,
        ) {
            onDismissRequested()
        }.apply {
            layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
        }
        footerRow.addView(refreshBtn)
        footerRow.addView(continueBtn)
        rootView.addView(footerRow)
    }

    fun show() {
        rootView.visibility = View.VISIBLE
    }

    fun hide() {
        rootView.visibility = View.GONE
    }

    fun isVisible(): Boolean = rootView.visibility == View.VISIBLE

    fun render(report: DeviceReadinessReport, oemConfirmed: Boolean) {
        if (report.allGreen) {
            bannerCard.background = roundedBox(
                fillColor = Color.parseColor("#14532D"),
                strokeColor = Color.parseColor("#22C55E"),
                radiusDp = 14,
            )
            bannerTitle.text = "✓ 全部绿灯 · 已就绪，现在可以连接电脑与 AI 协同"
            bannerSubtitle.text = "${report.deviceName} · 必需项 ${report.requiredGreenCount}/${report.requiredTotalCount} 已通过"
            continueBtn.text = "开始使用 mgo"
            continueBtn.background = roundedBox(
                fillColor = Color.parseColor("#16A34A"),
                strokeColor = Color.parseColor("#22C55E"),
                radiusDp = 10,
            )
        } else {
            bannerCard.background = roundedBox(
                fillColor = Color.parseColor("#2A1B0A"),
                strokeColor = Color.parseColor("#F59E0B"),
                radiusDp = 14,
            )
            bannerTitle.text = "连接电脑前准备：已就绪 ${report.requiredGreenCount}/${report.requiredTotalCount}"
            val next = report.nextBlockingStep()
            bannerSubtitle.text = if (next != null) {
                "下一步：Step ${next.stepNumber} ${next.title}"
            } else {
                "请按步骤完成开启，完成后返回 mgo 会自动变绿灯"
            }
            continueBtn.text = "先进入主界面"
            continueBtn.background = roundedBox(
                fillColor = Color.parseColor("#334155"),
                strokeColor = Color.parseColor("#475569"),
                radiusDp = 10,
            )
        }

        stepsContainer.removeAllViews()
        for (step in report.steps) {
            stepsContainer.addView(buildStepCard(step, report.oemProfile, oemConfirmed))
        }
    }

    private fun buildStepCard(
        step: ReadinessStep,
        oemProfile: AndroidOemProfile,
        oemConfirmed: Boolean,
    ): View {
        val (borderColor, badgeBg, lightSymbol, lightLabel, lightTextColor) = when (step.light) {
            ReadinessLight.GREEN -> StepVisuals(
                borderColor = Color.parseColor("#22C55E"),
                badgeBg = Color.parseColor("#16A34A"),
                symbol = "✓",
                label = "绿灯已就绪",
                textColor = Color.parseColor("#4ADE80"),
            )
            ReadinessLight.AMBER -> StepVisuals(
                borderColor = Color.parseColor("#F59E0B"),
                badgeBg = Color.parseColor("#B45309"),
                symbol = "●",
                label = if (step.required) "待确认" else "可选",
                textColor = Color.parseColor("#FBBF24"),
            )
            ReadinessLight.RED -> StepVisuals(
                borderColor = Color.parseColor("#EF4444"),
                badgeBg = Color.parseColor("#B91C1C"),
                symbol = "●",
                label = "待开启",
                textColor = Color.parseColor("#F87171"),
            )
        }

        val card = LinearLayout(activity).apply {
            orientation = LinearLayout.VERTICAL
            background = roundedBox(
                fillColor = Color.parseColor("#131720"),
                strokeColor = borderColor,
                radiusDp = 14,
            )
            setPadding(dp(14), dp(12), dp(14), dp(12))
            layoutParams = LinearLayout.LayoutParams(
                ViewGroup.LayoutParams.MATCH_PARENT,
                ViewGroup.LayoutParams.WRAP_CONTENT,
            ).apply {
                bottomMargin = dp(10)
            }
        }

        val topRow = LinearLayout(activity).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
        }

        val numberBadge = TextView(activity).apply {
            text = if (step.light == ReadinessLight.GREEN) "✓" else "${step.stepNumber}"
            textSize = 13f
            typeface = Typeface.DEFAULT_BOLD
            setTextColor(Color.WHITE)
            gravity = Gravity.CENTER
            background = roundedBox(fillColor = badgeBg, strokeColor = badgeBg, radiusDp = 14)
            layoutParams = LinearLayout.LayoutParams(dp(26), dp(26)).apply {
                marginEnd = dp(10)
            }
        }

        val titleView = TextView(activity).apply {
            text = step.title
            textSize = 14f
            typeface = Typeface.DEFAULT_BOLD
            setTextColor(Color.WHITE)
            layoutParams = LinearLayout.LayoutParams(0, ViewGroup.LayoutParams.WRAP_CONTENT, 1f)
        }

        val statusPill = TextView(activity).apply {
            text = "$lightSymbol $lightLabel"
            textSize = 11f
            typeface = Typeface.DEFAULT_BOLD
            setTextColor(lightTextColor)
        }

        topRow.addView(numberBadge)
        topRow.addView(titleView)
        topRow.addView(statusPill)
        card.addView(topRow)

        val descView = TextView(activity).apply {
            text = step.description
            textSize = 12f
            setTextColor(Color.parseColor("#CBD5E1"))
            setPadding(dp(36), dp(6), 0, 0)
        }
        card.addView(descView)

        if (!step.oemHint.isNullOrBlank()) {
            val oemCallout = TextView(activity).apply {
                text = step.oemHint
                textSize = 11f
                setTextColor(Color.parseColor("#FDE68A"))
                background = roundedBox(
                    fillColor = Color.parseColor("#2B2110"),
                    strokeColor = Color.parseColor("#92400E"),
                    radiusDp = 8,
                )
                setPadding(dp(10), dp(7), dp(10), dp(7))
                layoutParams = LinearLayout.LayoutParams(
                    ViewGroup.LayoutParams.MATCH_PARENT,
                    ViewGroup.LayoutParams.WRAP_CONTENT,
                ).apply {
                    leftMargin = dp(36)
                    topMargin = dp(8)
                }
            }
            card.addView(oemCallout)
        }

        val actionsRow = LinearLayout(activity).apply {
            orientation = LinearLayout.HORIZONTAL
            gravity = Gravity.CENTER_VERTICAL
            setPadding(dp(36), dp(10), 0, 0)
        }

        val actionBtnBg = if (step.light == ReadinessLight.GREEN) {
            Color.parseColor("#1E293B")
        } else {
            Color.parseColor("#2563EB")
        }
        val goBtn = styledPillButton(
            label = step.actionButtonLabel,
            bgColor = actionBtnBg,
            textColor = Color.WHITE,
        ) {
            AndroidReadinessChecker.openSettingsForStep(activity, step, onRefreshRequested)
        }
        actionsRow.addView(goBtn)

        // For restricted OEMs on Step 3, offer an explicit confirmation toggle after opening Developer Options.
        if (step.id == "oem_security_injection" && oemProfile != AndroidOemProfile.STANDARD) {
            val confirmBtn = styledPillButton(
                label = if (oemConfirmed) "已确认配置 ✓" else "我已配置完成",
                bgColor = if (oemConfirmed) Color.parseColor("#166534") else Color.parseColor("#334155"),
                textColor = Color.WHITE,
            ) {
                onToggleOemConfirmed(!oemConfirmed)
            }.apply {
                layoutParams = LinearLayout.LayoutParams(
                    ViewGroup.LayoutParams.WRAP_CONTENT,
                    ViewGroup.LayoutParams.WRAP_CONTENT,
                ).apply {
                    marginStart = dp(8)
                }
            }
            actionsRow.addView(confirmBtn)
        }

        card.addView(actionsRow)
        return card
    }

    private data class StepVisuals(
        val borderColor: Int,
        val badgeBg: Int,
        val symbol: String,
        val label: String,
        val textColor: Int,
    )

    private fun styledPillButton(
        label: String,
        bgColor: Int,
        textColor: Int,
        onClick: () -> Unit,
    ): Button = Button(activity).apply {
        text = label
        isAllCaps = false
        textSize = 12f
        setTextColor(textColor)
        background = roundedBox(fillColor = bgColor, strokeColor = bgColor, radiusDp = 10)
        setPadding(dp(14), dp(8), dp(14), dp(8))
        minHeight = 0
        minimumHeight = 0
        setOnClickListener { onClick() }
    }

    private fun roundedBox(fillColor: Int, strokeColor: Int, radiusDp: Int): GradientDrawable =
        GradientDrawable().apply {
            shape = GradientDrawable.RECTANGLE
            cornerRadius = dp(radiusDp).toFloat()
            setColor(fillColor)
            setStroke(dp(1), strokeColor)
        }

    private fun dp(value: Int): Int =
        (value * activity.resources.displayMetrics.density + 0.5f).toInt()
}
