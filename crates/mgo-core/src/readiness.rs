// SPDX-License-Identifier: Apache-2.0

//! Unified Human + AI Harness device readiness & "All Green Lights" onboarding model.
//!
//! Every mobile shell (Android, iOS, HarmonyOS) and desktop host (macOS) evaluates
//! its required permissions and transport prerequisites into the exact same
//! [`DeviceReadinessReport`] schema so that:
//! - Human users see a clear, numbered traffic-light checklist (Green / Amber / Red)
//!   with 1-tap deep links into system settings and OEM-specific instructions.
//! - AI harnesses (CLI `--json`, MCP tools, automated agents) receive a deterministic,
//!   machine-readable remediation object (`ai_remediation`) that fails closed whenever
//!   any required prerequisite is not `Green`.

use crate::domain::Platform;
use serde::{Deserialize, Serialize};

/// Schema version for [`DeviceReadinessReport`] JSON payloads.
pub const READINESS_SCHEMA_VERSION: u32 = 1;

fn default_schema_version() -> u32 {
    READINESS_SCHEMA_VERSION
}

/// Traffic-light state of a single readiness check.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadinessLight {
    /// Prerequisite is verified and ready.
    Green,
    /// Prerequisite is optional, currently probing, or awaiting human verification.
    Amber,
    /// Prerequisite is explicitly disabled, denied, or unreachable.
    Red,
}

impl ReadinessLight {
    pub fn is_green(self) -> bool {
        matches!(self, Self::Green)
    }
}

/// A single numbered onboarding/readiness check shown to both humans and AI harnesses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReadinessStep {
    pub step_number: u8,
    pub id: String,
    pub title: String,
    pub description: String,
    pub light: ReadinessLight,
    pub required: bool,
    pub action_hint: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub oem_hint: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub settings_uri_or_path: Option<String>,
}

/// Deterministic remediation guidance tailored for AI harnesses and operator relays.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AiRemediation {
    /// True iff every required step is [`ReadinessLight::Green`].
    pub ready_for_connection: bool,
    /// Ordered IDs of required steps that are currently `Red` or `Amber`.
    pub blocking_step_ids: Vec<String>,
    /// First blocking step ID that must be resolved next (if any).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_step_id: Option<String>,
    /// Exact human-readable instruction an AI agent can relay directly to the device owner.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_human_instruction: Option<String>,
    /// Read-only verification/diagnostic commands an AI harness can run.
    pub suggested_commands: Vec<String>,
    /// Always `false` when OS permission toggles require explicit human consent.
    pub can_auto_remediate: bool,
}

/// Unified readiness report for a mobile device or desktop host.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceReadinessReport {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    pub platform: Platform,
    pub device_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manufacturer: Option<String>,
    pub all_green: bool,
    pub required_green_count: usize,
    pub required_total_count: usize,
    pub summary: String,
    pub steps: Vec<ReadinessStep>,
    pub ai_remediation: AiRemediation,
}

impl DeviceReadinessReport {
    /// Deterministically computes `all_green`, counters, `summary`, and `ai_remediation`
    /// from an ordered list of [`ReadinessStep`]s. Fails closed if there are zero required steps.
    pub fn from_steps(
        platform: Platform,
        device_name: impl Into<String>,
        manufacturer: Option<String>,
        steps: Vec<ReadinessStep>,
        suggested_commands: Vec<String>,
    ) -> Self {
        let required_steps: Vec<&ReadinessStep> = steps.iter().filter(|s| s.required).collect();
        let required_total_count = required_steps.len();
        let required_green_count = required_steps.iter().filter(|s| s.light.is_green()).count();

        // Fail closed: require at least one required step, and all required steps must be Green.
        let all_green = required_total_count > 0 && required_green_count == required_total_count;

        let blocking_steps: Vec<&ReadinessStep> = required_steps
            .into_iter()
            .filter(|s| !s.light.is_green())
            .collect();

        let blocking_step_ids: Vec<String> = blocking_steps.iter().map(|s| s.id.clone()).collect();
        let first_blocking = blocking_steps.first().copied();

        let next_step_id = first_blocking.map(|s| s.id.clone());
        let next_human_instruction = first_blocking.map(|s| match &s.oem_hint {
            Some(oem) if !oem.is_empty() => {
                format!(
                    "Step {} ({}): {} [{}]",
                    s.step_number, s.title, s.action_hint, oem
                )
            }
            _ => format!("Step {} ({}): {}", s.step_number, s.title, s.action_hint),
        });

        let summary = if all_green {
            format!(
                "全部绿灯 · 已就绪 ({required_green_count}/{required_total_count})，现在可以连接电脑与 AI 协同"
            )
        } else if let Some(next) = first_blocking {
            format!(
                "连接电脑前准备：已就绪 {required_green_count}/{required_total_count} · 下一步：Step {} {}",
                next.step_number, next.title
            )
        } else {
            "未检测到必需就绪项（fail-closed）".to_string()
        };

        let ai_remediation = AiRemediation {
            ready_for_connection: all_green,
            blocking_step_ids,
            next_step_id,
            next_human_instruction,
            suggested_commands,
            can_auto_remediate: false,
        };

        let normalized_manufacturer = manufacturer
            .map(|m| m.trim().to_string())
            .filter(|m| !m.is_empty());

        Self {
            schema_version: READINESS_SCHEMA_VERSION,
            platform,
            device_name: device_name.into(),
            manufacturer: normalized_manufacturer,
            all_green,
            required_green_count,
            required_total_count,
            summary,
            steps,
            ai_remediation,
        }
    }

    /// Returns the first non-green required step, if any.
    pub fn next_blocking_step(&self) -> Option<&ReadinessStep> {
        self.steps
            .iter()
            .find(|step| step.required && !step.light.is_green())
    }
}

/// Known Android OEM security-injection profiles that require an extra Developer Options toggle
/// before ADB/USB input injection works reliably.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AndroidOemProfile {
    /// OPPO, OnePlus, Realme (ColorOS / OxygenOS / Realme UI): "禁止权限监控"
    Oplus,
    /// Xiaomi, Redmi, POCO (MIUI / HyperOS): "USB 调试（安全设置）"
    Xiaomi,
    /// Vivo, iQOO (OriginOS / FuntouchOS): "USB 模拟点击"
    Vivo,
    /// Huawei, Honor (EMUI / MagicOS): "仅充电模式下允许 ADB 调试"
    HuaweiHonor,
    /// Standard AOSP / Pixel / Samsung / Motorola / Generic Android (no extra OEM lock)
    Standard,
}

impl AndroidOemProfile {
    /// Deterministically identifies the OEM profile from `Build.MANUFACTURER` and optional `Build.BRAND`.
    pub fn detect(manufacturer: &str, brand: Option<&str>) -> Self {
        let mut combined = manufacturer.trim().to_ascii_lowercase();
        if let Some(b) = brand {
            let trimmed = b.trim().to_ascii_lowercase();
            if !trimmed.is_empty() {
                if !combined.is_empty() {
                    combined.push(' ');
                }
                combined.push_str(&trimmed);
            }
        }

        if combined.contains("oppo")
            || combined.contains("oneplus")
            || combined.contains("realme")
            || combined.contains("oplus")
        {
            Self::Oplus
        } else if combined.contains("xiaomi")
            || combined.contains("redmi")
            || combined.contains("poco")
        {
            Self::Xiaomi
        } else if combined.contains("vivo") || combined.contains("iqoo") {
            Self::Vivo
        } else if combined.contains("huawei") || combined.contains("honor") {
            Self::HuaweiHonor
        } else {
            Self::Standard
        }
    }

    /// Returns the exact OEM setting label and guidance string, or `None` for standard Android.
    pub fn security_injection_hint(self) -> Option<&'static str> {
        match self {
            Self::Oplus => Some(
                "OPPO / OnePlus / Realme：在「开发者选项」底部开启「禁止权限监控」（关闭权限监控拦截）",
            ),
            Self::Xiaomi => Some(
                "Xiaomi / Redmi / POCO：在「开发者选项」开启「USB 调试（安全设置）」（允许通过 USB 修改权限或模拟点击）",
            ),
            Self::Vivo => {
                Some("Vivo / iQOO：在「开发者选项」开启「USB 模拟点击」（允许电脑与 AI 注入触控）")
            }
            Self::HuaweiHonor => {
                Some("Huawei / Honor：在「开发者选项」开启「仅充电模式下允许 ADB 调试」")
            }
            Self::Standard => None,
        }
    }

    /// Returns the concise OEM switch name, if an extra OEM switch is required.
    pub fn switch_label(self) -> Option<&'static str> {
        match self {
            Self::Oplus => Some("禁止权限监控"),
            Self::Xiaomi => Some("USB 调试（安全设置）"),
            Self::Vivo => Some("USB 模拟点击"),
            Self::HuaweiHonor => Some("仅充电模式下允许 ADB 调试"),
            Self::Standard => None,
        }
    }
}

/// Live probe inputs for evaluating Android onboarding readiness.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AndroidReadinessInput {
    pub device_name: String,
    pub manufacturer: String,
    #[serde(default)]
    pub brand: Option<String>,
    pub developer_options_enabled: bool,
    pub usb_debugging_enabled: bool,
    /// `Some(true)` = confirmed ready, `Some(false)` = explicitly blocked,
    /// `None` = not yet verified/confirmed on-device (kept Amber/blocking for restricted OEMs).
    #[serde(default)]
    pub oem_security_injection_ready: Option<bool>,
    pub accessibility_service_enabled: bool,
    pub self_bridge_healthy: bool,
    pub notifications_allowed: bool,
}

impl Default for AndroidReadinessInput {
    fn default() -> Self {
        Self {
            device_name: "Android".to_string(),
            manufacturer: String::new(),
            brand: None,
            developer_options_enabled: false,
            usb_debugging_enabled: false,
            oem_security_injection_ready: None,
            accessibility_service_enabled: false,
            self_bridge_healthy: false,
            notifications_allowed: true,
        }
    }
}

/// Evaluates Android onboarding readiness across 5 steps (4 required + 1 optional C1 self-bridge).
pub fn evaluate_android_readiness(input: &AndroidReadinessInput) -> DeviceReadinessReport {
    let oem = AndroidOemProfile::detect(&input.manufacturer, input.brand.as_deref());

    let step1_light = if input.developer_options_enabled {
        ReadinessLight::Green
    } else {
        ReadinessLight::Red
    };
    let step1_uri = if input.developer_options_enabled {
        "android.settings.APPLICATION_DEVELOPMENT_SETTINGS"
    } else {
        "android.settings.DEVICE_INFO_SETTINGS"
    };

    let step2_light = if input.usb_debugging_enabled {
        ReadinessLight::Green
    } else {
        ReadinessLight::Red
    };

    let (step3_light, step3_desc, step3_action) = match oem {
        AndroidOemProfile::Standard => (
            ReadinessLight::Green,
            "标准 Android 机型无需额外厂商安全注入开关，默认已就绪。".to_string(),
            "无需额外操作".to_string(),
        ),
        _ => {
            let label = oem.switch_label().unwrap_or("厂商安全注入权限");
            let light = match input.oem_security_injection_ready {
                Some(true) => ReadinessLight::Green,
                Some(false) => ReadinessLight::Red,
                None => ReadinessLight::Amber,
            };
            let desc = match light {
                ReadinessLight::Green => format!("已确认完成「{label}」配置，允许安全输入与控制。"),
                ReadinessLight::Red => {
                    format!("当前被系统拦截，请先在开发者选项配置「{label}」。")
                }
                ReadinessLight::Amber => {
                    format!("检测到需要额外开启/配置「{label}」，完成后点击确认变绿灯。")
                }
            };
            (light, desc, format!("前往「开发者选项」配置「{label}」"))
        }
    };

    let step4_light = if input.accessibility_service_enabled {
        ReadinessLight::Green
    } else {
        ReadinessLight::Amber
    };

    let (step5_light, step5_desc, step5_action) =
        if input.self_bridge_healthy && input.notifications_allowed {
            (
                ReadinessLight::Green,
                "mgo 本机 Rust 核心与通知保活状态正常，随时可连接电脑与 AI。".to_string(),
                "运行正常，无需操作".to_string(),
            )
        } else if input.self_bridge_healthy && !input.notifications_allowed {
            (
                ReadinessLight::Amber,
                "mgo 本机核心已启动，但通知权限未开启，后台连接提示可能被系统折叠。".to_string(),
                "前往应用通知设置开启「允许通知」以保持连接状态可见".to_string(),
            )
        } else {
            (
                ReadinessLight::Red,
                "mgo 本机桥接核心尚未就绪，请点击刷新自检或重启 mgo 应用。".to_string(),
                "点击「刷新检测」重新探测本机 Rust 桥接核心".to_string(),
            )
        };

    let steps = vec![
        ReadinessStep {
            step_number: 1,
            id: "developer_options".to_string(),
            title: "开启「开发者选项」".to_string(),
            description: if input.developer_options_enabled {
                "系统开发者选项已开启。".to_string()
            } else {
                "进入「关于手机」连续点击版本号 7 次以解锁开发者选项。".to_string()
            },
            light: step1_light,
            required: true,
            action_hint: "前往「设置 → 关于手机」，连续点击「版本号」7 次开启开发者选项"
                .to_string(),
            oem_hint: None,
            settings_uri_or_path: Some(step1_uri.to_string()),
        },
        ReadinessStep {
            step_number: 2,
            id: "usb_debugging".to_string(),
            title: "开启「USB 调试」".to_string(),
            description: if input.usb_debugging_enabled {
                "USB 调试（ADB）已开启，电脑可识别设备。".to_string()
            } else {
                "打开开发者选项中的「USB 调试」，并在连接电脑时点击「始终允许」。".to_string()
            },
            light: step2_light,
            required: true,
            action_hint: "前往「开发者选项」开启「USB 调试」".to_string(),
            oem_hint: None,
            settings_uri_or_path: Some(
                "android.settings.APPLICATION_DEVELOPMENT_SETTINGS".to_string(),
            ),
        },
        ReadinessStep {
            step_number: 3,
            id: "oem_security_injection".to_string(),
            title: "厂商安全注入权限".to_string(),
            description: step3_desc,
            light: step3_light,
            required: true,
            action_hint: step3_action,
            oem_hint: oem.security_injection_hint().map(str::to_string),
            settings_uri_or_path: Some(
                "android.settings.APPLICATION_DEVELOPMENT_SETTINGS".to_string(),
            ),
        },
        ReadinessStep {
            step_number: 4,
            id: "accessibility_self_bridge".to_string(),
            title: "本机无障碍与屏幕控制服务（可选）".to_string(),
            description: if input.accessibility_service_enabled {
                "MgoSelfBridgeService 无障碍服务已启用，支持本机自控（C1）与 AI 辅助。".to_string()
            } else {
                "按需启用：仅 USB 连电脑投屏可不开启；需要手机本机 AI 自控（C1）时请开启 mgo 无障碍服务。".to_string()
            },
            light: step4_light,
            required: false,
            action_hint: "前往「无障碍设置」找到 mgo 并开启服务（按需启用）".to_string(),
            oem_hint: None,
            settings_uri_or_path: Some("android.settings.ACCESSIBILITY_SETTINGS".to_string()),
        },
        ReadinessStep {
            step_number: 5,
            id: "background_and_bridge_health".to_string(),
            title: "通知 / 后台保活与本机桥接自检".to_string(),
            description: step5_desc,
            light: step5_light,
            required: true,
            action_hint: step5_action,
            oem_hint: None,
            settings_uri_or_path: Some("android.settings.APP_NOTIFICATION_SETTINGS".to_string()),
        },
    ];

    let manufacturer = if input.manufacturer.trim().is_empty() {
        input.brand.clone()
    } else {
        Some(input.manufacturer.clone())
    };

    DeviceReadinessReport::from_steps(
        Platform::Android,
        input.device_name.clone(),
        manufacturer,
        steps,
        vec![
            "adb devices -l".to_string(),
            "mgo doctor --json".to_string(),
        ],
    )
}

/// Live probe inputs for evaluating iOS onboarding readiness.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct IosReadinessInput {
    pub device_name: String,
    pub usb_trusted_or_connected: bool,
    pub developer_mode_enabled: bool,
    /// `Some(true)` = NWBrowser probe confirmed Local Network access,
    /// `Some(false)` = explicitly denied (`kDNSServiceErr_PolicyDenied`),
    /// `None` = probe still in progress.
    #[serde(default)]
    pub local_network_granted: Option<bool>,
    pub embedded_core_running: bool,
    pub runner_or_channel_ready: bool,
}

impl Default for IosReadinessInput {
    fn default() -> Self {
        Self {
            device_name: "iPhone".to_string(),
            usb_trusted_or_connected: false,
            developer_mode_enabled: false,
            local_network_granted: None,
            embedded_core_running: false,
            runner_or_channel_ready: false,
        }
    }
}

/// Evaluates iOS onboarding readiness across 4 required steps.
pub fn evaluate_ios_readiness(input: &IosReadinessInput) -> DeviceReadinessReport {
    let local_net_light = match input.local_network_granted {
        Some(true) => ReadinessLight::Green,
        Some(false) => ReadinessLight::Red,
        None => ReadinessLight::Amber,
    };

    let (runner_light, runner_desc) =
        if input.embedded_core_running && input.runner_or_channel_ready {
            (
                ReadinessLight::Green,
                "mgo 本机控制服务与 Runner / 配对通道已就绪。".to_string(),
            )
        } else if input.embedded_core_running {
            (
                ReadinessLight::Amber,
                "mgo 本机核心已运行，等待 Runner（127.0.0.1:8187）或电脑通道握手。".to_string(),
            )
        } else {
            (
                ReadinessLight::Red,
                "mgo 本机 Rust 核心尚未启动，请刷新自检。".to_string(),
            )
        };

    let steps = vec![
        ReadinessStep {
            step_number: 1,
            id: "trust_computer_usb".to_string(),
            title: "信任此电脑并保持 USB 连接".to_string(),
            description: if input.usb_trusted_or_connected {
                "已连接并确认信任此电脑。".to_string()
            } else {
                "使用数据线连接电脑后，在弹窗点击「信任」并输入锁屏密码。".to_string()
            },
            light: if input.usb_trusted_or_connected {
                ReadinessLight::Green
            } else {
                ReadinessLight::Red
            },
            required: true,
            action_hint: "用 USB 连接电脑并在 iPhone 上点击「信任此电脑」".to_string(),
            oem_hint: None,
            settings_uri_or_path: Some("Settings -> General -> Transfer or Reset".to_string()),
        },
        ReadinessStep {
            step_number: 2,
            id: "developer_mode".to_string(),
            title: "开启 iOS「开发者模式」".to_string(),
            description: if input.developer_mode_enabled {
                "iOS 开发者模式已确认开启。".to_string()
            } else {
                "前往「设置 → 隐私与安全性 → 开发者模式」开启并按提示重启 iPhone。".to_string()
            },
            light: if input.developer_mode_enabled {
                ReadinessLight::Green
            } else {
                ReadinessLight::Red
            },
            required: true,
            action_hint: "前往「设置 → 隐私与安全性 → 开发者模式」开启".to_string(),
            oem_hint: None,
            settings_uri_or_path: Some("App-Prefs:Privacy&path=DEVELOPER_MODE".to_string()),
        },
        ReadinessStep {
            step_number: 3,
            id: "local_network_permission".to_string(),
            title: "允许「本地网络」权限".to_string(),
            description: match local_net_light {
                ReadinessLight::Green => {
                    "本地网络权限已授予，支持局域网自动发现与低延迟配对。".to_string()
                }
                ReadinessLight::Amber => {
                    "正在探测本地网络权限，请在系统弹窗中点击「允许」。".to_string()
                }
                ReadinessLight::Red => {
                    "本地网络权限被拒绝，请在系统设置中为 mgo 开启「本地网络」。".to_string()
                }
            },
            light: local_net_light,
            required: true,
            action_hint: "前往「设置 → mgo → 本地网络」打开开关".to_string(),
            oem_hint: None,
            settings_uri_or_path: Some("app-settings:".to_string()),
        },
        ReadinessStep {
            step_number: 4,
            id: "runner_and_bridge_ready".to_string(),
            title: "mgo 控制服务 / Runner 通道就绪".to_string(),
            description: runner_desc,
            light: runner_light,
            required: true,
            action_hint: "保持 mgo 在前台运行，如需本机自控请启动 XCUITest Runner (127.0.0.1:8187)"
                .to_string(),
            oem_hint: None,
            settings_uri_or_path: Some("http://127.0.0.1:8187/health".to_string()),
        },
    ];

    DeviceReadinessReport::from_steps(
        Platform::Ios,
        input.device_name.clone(),
        Some("Apple".to_string()),
        steps,
        vec![
            "xcrun devicectl list devices".to_string(),
            "mgo doctor --json".to_string(),
        ],
    )
}

/// Live probe inputs for evaluating HarmonyOS onboarding readiness.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HarmonyOsReadinessInput {
    pub device_name: String,
    pub developer_mode_enabled: bool,
    pub usb_hdc_debugging_enabled: bool,
    pub accessibility_permission_enabled: bool,
    /// When `true` (e.g. C3 on-device self-bridge toggle is enabled), Step 3 is required for all-green.
    #[serde(default)]
    pub require_accessibility: bool,
    pub local_bridge_ready: bool,
}

impl Default for HarmonyOsReadinessInput {
    fn default() -> Self {
        Self {
            device_name: "HarmonyOS".to_string(),
            developer_mode_enabled: false,
            usb_hdc_debugging_enabled: false,
            accessibility_permission_enabled: false,
            require_accessibility: false,
            local_bridge_ready: false,
        }
    }
}

/// Evaluates HarmonyOS onboarding readiness across 4 steps.
pub fn evaluate_harmonyos_readiness(input: &HarmonyOsReadinessInput) -> DeviceReadinessReport {
    let step3_light = if input.accessibility_permission_enabled {
        ReadinessLight::Green
    } else if input.require_accessibility {
        ReadinessLight::Red
    } else {
        ReadinessLight::Amber
    };

    let steps = vec![
        ReadinessStep {
            step_number: 1,
            id: "developer_mode".to_string(),
            title: "开启「开发者模式」".to_string(),
            description: if input.developer_mode_enabled {
                "HarmonyOS 开发者模式已开启。".to_string()
            } else {
                "前往「设置 → 关于手机」连续点击版本号 7 次开启开发者模式。".to_string()
            },
            light: if input.developer_mode_enabled {
                ReadinessLight::Green
            } else {
                ReadinessLight::Red
            },
            required: true,
            action_hint: "前往「设置 → 关于手机」，连续点击版本号 7 次开启开发者模式".to_string(),
            oem_hint: Some("HarmonyOS：开启开发者模式后按系统提示重启设备生效".to_string()),
            settings_uri_or_path: Some("settings://about_device".to_string()),
        },
        ReadinessStep {
            step_number: 2,
            id: "usb_hdc_debugging".to_string(),
            title: "开启「USB / HDC 调试」".to_string(),
            description: if input.usb_hdc_debugging_enabled {
                "USB / HDC 调试已开启，电脑 hdc 可直接发现设备。".to_string()
            } else {
                "前往「设置 → 系统 → 开发者选项」开启「USB 调试」并在弹窗点击允许。".to_string()
            },
            light: if input.usb_hdc_debugging_enabled {
                ReadinessLight::Green
            } else {
                ReadinessLight::Red
            },
            required: true,
            action_hint: "前往「开发者选项」开启「USB 调试（HDC）」".to_string(),
            oem_hint: Some("HarmonyOS：连线后在弹窗勾选「始终允许此计算机调试」".to_string()),
            settings_uri_or_path: Some("settings://developer_options".to_string()),
        },
        ReadinessStep {
            step_number: 3,
            id: "accessibility_and_control".to_string(),
            title: if input.require_accessibility {
                "无障碍与控制权限".to_string()
            } else {
                "无障碍与控制权限（可选）".to_string()
            },
            description: if input.accessibility_permission_enabled {
                "MgoSelfBridgeExtension 无障碍控制扩展已就绪（127.0.0.1:17333）。".to_string()
            } else {
                "前往「设置 → 辅助功能 → 已安装的服务」启用 mgo 无障碍扩展以支持本机 AI 自控（C3）。".to_string()
            },
            light: step3_light,
            required: input.require_accessibility,
            action_hint: "前往「辅助功能 → 已安装的服务」开启 mgo".to_string(),
            oem_hint: None,
            settings_uri_or_path: Some("settings://accessibility".to_string()),
        },
        ReadinessStep {
            step_number: 4,
            id: "local_bridge_ready".to_string(),
            title: "本机桥接就绪".to_string(),
            description: if input.local_bridge_ready {
                "mgo 嵌入式 Rust 桥接核心健康运行中，可连接电脑与 AI 协同。".to_string()
            } else {
                "本机 Rust 桥接核心未响应，请点击刷新检测。".to_string()
            },
            light: if input.local_bridge_ready {
                ReadinessLight::Green
            } else {
                ReadinessLight::Red
            },
            required: true,
            action_hint: "点击「刷新检测」验证 libmgo_mobile_ffi 环回健康状态".to_string(),
            oem_hint: None,
            settings_uri_or_path: Some("http://127.0.0.1:17333/health".to_string()),
        },
    ];

    DeviceReadinessReport::from_steps(
        Platform::HarmonyOs,
        input.device_name.clone(),
        Some("Huawei".to_string()),
        steps,
        vec![
            "hdc list targets".to_string(),
            "mgo doctor --json".to_string(),
        ],
    )
}

/// Live probe inputs for evaluating macOS Desktop host readiness (TCC permissions).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MacosDesktopReadinessInput {
    pub device_name: String,
    pub accessibility_trusted: bool,
    pub screen_recording_granted: bool,
}

impl Default for MacosDesktopReadinessInput {
    fn default() -> Self {
        Self {
            device_name: "Mac".to_string(),
            accessibility_trusted: false,
            screen_recording_granted: false,
        }
    }
}

/// Evaluates macOS Desktop readiness across Accessibility TCC and Screen Recording TCC.
pub fn evaluate_macos_desktop_readiness(
    input: &MacosDesktopReadinessInput,
) -> DeviceReadinessReport {
    let steps = vec![
        ReadinessStep {
            step_number: 1,
            id: "accessibility_tcc".to_string(),
            title: "辅助功能权限（Accessibility TCC）".to_string(),
            description: if input.accessibility_trusted {
                "macOS Accessibility TCC 已授权，允许安全输入与窗口控制。".to_string()
            } else {
                "未获得 Accessibility 权限，无法向本机桌面窗口注入输入事件。".to_string()
            },
            light: if input.accessibility_trusted {
                ReadinessLight::Green
            } else {
                ReadinessLight::Red
            },
            required: true,
            action_hint: "前往「系统设置 → 隐私与安全性 → 辅助功能」勾选 mgo".to_string(),
            oem_hint: None,
            settings_uri_or_path: Some(
                "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility"
                    .to_string(),
            ),
        },
        ReadinessStep {
            step_number: 2,
            id: "screen_recording_tcc".to_string(),
            title: "屏幕录制权限（Screen Recording TCC）".to_string(),
            description: if input.screen_recording_granted {
                "macOS Screen Recording TCC 已授权，允许实时屏幕捕获与观察。".to_string()
            } else {
                "未获得 Screen Recording 权限，无法捕获桌面画面。".to_string()
            },
            light: if input.screen_recording_granted {
                ReadinessLight::Green
            } else {
                ReadinessLight::Red
            },
            required: true,
            action_hint: "前往「系统设置 → 隐私与安全性 → 录屏与系统录音」勾选 mgo".to_string(),
            oem_hint: None,
            settings_uri_or_path: Some(
                "x-apple.systempreferences:com.apple.preference.security?Privacy_ScreenCapture"
                    .to_string(),
            ),
        },
    ];

    DeviceReadinessReport::from_steps(
        Platform::Macos,
        input.device_name.clone(),
        Some("Apple".to_string()),
        steps,
        vec!["mgo doctor --json".to_string()],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn android_oem_detection_covers_all_major_chinese_and_standard_oems() {
        assert_eq!(
            AndroidOemProfile::detect("OPPO", Some("OPPO")),
            AndroidOemProfile::Oplus
        );
        assert_eq!(
            AndroidOemProfile::detect("OnePlus", None),
            AndroidOemProfile::Oplus
        );
        assert_eq!(
            AndroidOemProfile::detect("realme", None),
            AndroidOemProfile::Oplus
        );
        assert_eq!(
            AndroidOemProfile::detect("Xiaomi", Some("Redmi")),
            AndroidOemProfile::Xiaomi
        );
        assert_eq!(
            AndroidOemProfile::detect("Xiaomi", Some("POCO")),
            AndroidOemProfile::Xiaomi
        );
        assert_eq!(
            AndroidOemProfile::detect("vivo", Some("iQOO")),
            AndroidOemProfile::Vivo
        );
        assert_eq!(
            AndroidOemProfile::detect("HUAWEI", None),
            AndroidOemProfile::HuaweiHonor
        );
        assert_eq!(
            AndroidOemProfile::detect("HONOR", None),
            AndroidOemProfile::HuaweiHonor
        );
        assert_eq!(
            AndroidOemProfile::detect("Google", Some("google")),
            AndroidOemProfile::Standard
        );
        assert_eq!(
            AndroidOemProfile::detect("samsung", None),
            AndroidOemProfile::Standard
        );
    }

    #[test]
    fn android_oem_hints_include_exact_required_switch_names() {
        assert!(
            AndroidOemProfile::Oplus
                .security_injection_hint()
                .unwrap()
                .contains("禁止权限监控")
        );
        assert!(
            AndroidOemProfile::Xiaomi
                .security_injection_hint()
                .unwrap()
                .contains("USB 调试（安全设置）")
        );
        assert!(
            AndroidOemProfile::Vivo
                .security_injection_hint()
                .unwrap()
                .contains("USB 模拟点击")
        );
        assert!(
            AndroidOemProfile::HuaweiHonor
                .security_injection_hint()
                .unwrap()
                .contains("仅充电模式下允许 ADB 调试")
        );
        assert!(
            AndroidOemProfile::Standard
                .security_injection_hint()
                .is_none()
        );
    }

    #[test]
    fn android_partial_red_fails_closed_and_surfaces_next_remediation() {
        let report = evaluate_android_readiness(&AndroidReadinessInput {
            device_name: "OPPO Find X8".to_string(),
            manufacturer: "OPPO".to_string(),
            brand: Some("OPPO".to_string()),
            developer_options_enabled: true,
            usb_debugging_enabled: false,
            oem_security_injection_ready: None,
            accessibility_service_enabled: false,
            self_bridge_healthy: true,
            notifications_allowed: true,
        });

        assert_eq!(report.platform, Platform::Android);
        assert!(!report.all_green);
        assert_eq!(report.required_total_count, 4);
        assert_eq!(report.required_green_count, 2);
        assert_eq!(report.steps.len(), 5);
        assert_eq!(report.steps[0].light, ReadinessLight::Green);
        assert_eq!(report.steps[1].light, ReadinessLight::Red);
        assert_eq!(report.steps[2].light, ReadinessLight::Amber);
        assert!(
            report.steps[2]
                .oem_hint
                .as_deref()
                .unwrap()
                .contains("禁止权限监控")
        );
        // Step 4 is optional so it stays Amber without increasing required_total_count
        assert!(!report.steps[3].required);
        assert_eq!(report.steps[3].light, ReadinessLight::Amber);
        assert_eq!(report.steps[4].light, ReadinessLight::Green);

        assert!(!report.ai_remediation.ready_for_connection);
        assert!(!report.ai_remediation.can_auto_remediate);
        assert_eq!(
            report.ai_remediation.blocking_step_ids,
            vec!["usb_debugging", "oem_security_injection"]
        );
        assert_eq!(
            report.ai_remediation.next_step_id.as_deref(),
            Some("usb_debugging")
        );
        assert!(
            report
                .ai_remediation
                .next_human_instruction
                .as_deref()
                .unwrap()
                .contains("USB 调试")
        );
        assert!(report.summary.contains("2/4"));
    }

    #[test]
    fn android_all_green_passes_even_when_optional_accessibility_is_off() {
        let report = evaluate_android_readiness(&AndroidReadinessInput {
            device_name: "OnePlus 13".to_string(),
            manufacturer: "OnePlus".to_string(),
            brand: Some("OnePlus".to_string()),
            developer_options_enabled: true,
            usb_debugging_enabled: true,
            oem_security_injection_ready: Some(true),
            accessibility_service_enabled: false,
            self_bridge_healthy: true,
            notifications_allowed: true,
        });

        assert!(report.all_green);
        assert_eq!(report.required_green_count, 4);
        assert_eq!(report.required_total_count, 4);
        assert!(report.ai_remediation.ready_for_connection);
        assert!(report.ai_remediation.blocking_step_ids.is_empty());
        assert!(report.ai_remediation.next_step_id.is_none());
        assert!(report.summary.contains("全部绿灯"));
    }

    #[test]
    fn android_standard_oem_auto_greens_step3() {
        let report = evaluate_android_readiness(&AndroidReadinessInput {
            device_name: "Pixel 9".to_string(),
            manufacturer: "Google".to_string(),
            brand: Some("google".to_string()),
            developer_options_enabled: true,
            usb_debugging_enabled: true,
            oem_security_injection_ready: None,
            accessibility_service_enabled: true,
            self_bridge_healthy: true,
            notifications_allowed: true,
        });

        assert!(report.all_green);
        assert_eq!(report.steps[2].light, ReadinessLight::Green);
        assert!(report.steps[2].oem_hint.is_none());
        assert_eq!(report.steps[3].light, ReadinessLight::Green);
    }

    #[test]
    fn android_xiaomi_vivo_huawei_oem_steps_require_confirmation_before_green() {
        for (mfr, expected_switch) in [
            ("Xiaomi", "USB 调试（安全设置）"),
            ("vivo", "USB 模拟点击"),
            ("HUAWEI", "仅充电模式下允许 ADB 调试"),
        ] {
            let unconfirmed = evaluate_android_readiness(&AndroidReadinessInput {
                device_name: format!("{mfr} Phone"),
                manufacturer: mfr.to_string(),
                brand: None,
                developer_options_enabled: true,
                usb_debugging_enabled: true,
                oem_security_injection_ready: None,
                accessibility_service_enabled: false,
                self_bridge_healthy: true,
                notifications_allowed: true,
            });
            assert!(
                !unconfirmed.all_green,
                "{mfr} must not be all-green until OEM toggle confirmed"
            );
            assert_eq!(unconfirmed.steps[2].light, ReadinessLight::Amber);
            assert!(
                unconfirmed.steps[2]
                    .oem_hint
                    .as_deref()
                    .unwrap()
                    .contains(expected_switch)
            );
            assert!(
                unconfirmed
                    .ai_remediation
                    .next_human_instruction
                    .as_deref()
                    .unwrap()
                    .contains(expected_switch)
            );

            let blocked = evaluate_android_readiness(&AndroidReadinessInput {
                device_name: format!("{mfr} Phone"),
                manufacturer: mfr.to_string(),
                brand: None,
                developer_options_enabled: true,
                usb_debugging_enabled: true,
                oem_security_injection_ready: Some(false),
                accessibility_service_enabled: false,
                self_bridge_healthy: true,
                notifications_allowed: true,
            });
            assert!(!blocked.all_green);
            assert_eq!(blocked.steps[2].light, ReadinessLight::Red);
        }
    }

    #[test]
    fn ios_readiness_transitions_from_partial_to_all_green() {
        let partial = evaluate_ios_readiness(&IosReadinessInput {
            device_name: "iPhone 16 Pro".to_string(),
            usb_trusted_or_connected: true,
            developer_mode_enabled: true,
            local_network_granted: Some(false),
            embedded_core_running: true,
            runner_or_channel_ready: false,
        });
        assert_eq!(partial.platform, Platform::Ios);
        assert!(!partial.all_green);
        assert_eq!(partial.required_green_count, 2);
        assert_eq!(partial.required_total_count, 4);
        assert_eq!(partial.steps[2].light, ReadinessLight::Red);
        assert_eq!(partial.steps[3].light, ReadinessLight::Amber);
        assert_eq!(
            partial.ai_remediation.blocking_step_ids,
            vec!["local_network_permission", "runner_and_bridge_ready"]
        );

        let ready = evaluate_ios_readiness(&IosReadinessInput {
            device_name: "iPhone 16 Pro".to_string(),
            usb_trusted_or_connected: true,
            developer_mode_enabled: true,
            local_network_granted: Some(true),
            embedded_core_running: true,
            runner_or_channel_ready: true,
        });
        assert!(ready.all_green);
        assert_eq!(ready.required_green_count, 4);
        assert!(ready.ai_remediation.ready_for_connection);
        assert!(ready.ai_remediation.blocking_step_ids.is_empty());
    }

    #[test]
    fn harmonyos_readiness_handles_optional_vs_required_accessibility() {
        let usb_only_ready = evaluate_harmonyos_readiness(&HarmonyOsReadinessInput {
            device_name: "Mate 70".to_string(),
            developer_mode_enabled: true,
            usb_hdc_debugging_enabled: true,
            accessibility_permission_enabled: false,
            require_accessibility: false,
            local_bridge_ready: true,
        });
        assert_eq!(usb_only_ready.platform, Platform::HarmonyOs);
        assert!(usb_only_ready.all_green);
        assert_eq!(usb_only_ready.required_green_count, 3);
        assert_eq!(usb_only_ready.required_total_count, 3);
        assert_eq!(usb_only_ready.steps[2].light, ReadinessLight::Amber);

        let c3_blocked = evaluate_harmonyos_readiness(&HarmonyOsReadinessInput {
            device_name: "Mate 70".to_string(),
            developer_mode_enabled: true,
            usb_hdc_debugging_enabled: true,
            accessibility_permission_enabled: false,
            require_accessibility: true,
            local_bridge_ready: true,
        });
        assert!(!c3_blocked.all_green);
        assert_eq!(c3_blocked.required_green_count, 3);
        assert_eq!(c3_blocked.required_total_count, 4);
        assert_eq!(c3_blocked.steps[2].light, ReadinessLight::Red);
        assert_eq!(
            c3_blocked.ai_remediation.next_step_id.as_deref(),
            Some("accessibility_and_control")
        );
    }

    #[test]
    fn macos_desktop_readiness_checks_accessibility_and_screen_recording_tcc() {
        let missing_screen = evaluate_macos_desktop_readiness(&MacosDesktopReadinessInput {
            device_name: "MacBook Pro".to_string(),
            accessibility_trusted: true,
            screen_recording_granted: false,
        });
        assert_eq!(missing_screen.platform, Platform::Macos);
        assert!(!missing_screen.all_green);
        assert_eq!(missing_screen.required_green_count, 1);
        assert_eq!(missing_screen.required_total_count, 2);
        assert_eq!(
            missing_screen.ai_remediation.next_step_id.as_deref(),
            Some("screen_recording_tcc")
        );

        let ready = evaluate_macos_desktop_readiness(&MacosDesktopReadinessInput {
            device_name: "MacBook Pro".to_string(),
            accessibility_trusted: true,
            screen_recording_granted: true,
        });
        assert!(ready.all_green);
        assert_eq!(ready.required_green_count, 2);
        assert!(ready.ai_remediation.ready_for_connection);
    }

    #[test]
    fn empty_steps_fail_closed() {
        let report = DeviceReadinessReport::from_steps(
            Platform::Android,
            "Unknown".to_string(),
            None,
            vec![],
            vec![],
        );
        assert!(!report.all_green);
        assert!(!report.ai_remediation.ready_for_connection);
    }

    #[test]
    fn json_schema_stability_for_ai_harness_consumption() {
        let report = evaluate_android_readiness(&AndroidReadinessInput {
            device_name: "Redmi K80".to_string(),
            manufacturer: "Xiaomi".to_string(),
            brand: Some("Redmi".to_string()),
            developer_options_enabled: true,
            usb_debugging_enabled: true,
            oem_security_injection_ready: None,
            accessibility_service_enabled: false,
            self_bridge_healthy: true,
            notifications_allowed: true,
        });

        let json_val = serde_json::to_value(&report).expect("serialize DeviceReadinessReport");
        assert_eq!(json_val["schema_version"], READINESS_SCHEMA_VERSION);
        assert_eq!(json_val["platform"], "android");
        assert_eq!(json_val["device_name"], "Redmi K80");
        assert_eq!(json_val["manufacturer"], "Xiaomi");
        assert_eq!(json_val["all_green"], false);
        assert_eq!(json_val["required_green_count"], 3);
        assert_eq!(json_val["required_total_count"], 4);
        assert!(json_val["summary"].is_string());

        let steps = json_val["steps"].as_array().expect("steps array");
        assert_eq!(steps.len(), 5);
        for (idx, step) in steps.iter().enumerate() {
            assert_eq!(step["step_number"], (idx + 1) as u64);
            assert!(step["id"].is_string());
            assert!(step["title"].is_string());
            assert!(step["description"].is_string());
            assert!(matches!(
                step["light"].as_str(),
                Some("green" | "amber" | "red")
            ));
            assert!(step["required"].is_boolean());
            assert!(step["action_hint"].is_string());
        }

        let rem = &json_val["ai_remediation"];
        assert_eq!(rem["ready_for_connection"], false);
        assert_eq!(rem["can_auto_remediate"], false);
        assert_eq!(rem["next_step_id"], "oem_security_injection");
        assert!(rem["blocking_step_ids"].is_array());
        assert!(rem["suggested_commands"].is_array());

        let roundtrip: DeviceReadinessReport =
            serde_json::from_value(json_val).expect("deserialize DeviceReadinessReport");
        assert_eq!(roundtrip, report);
    }
}
