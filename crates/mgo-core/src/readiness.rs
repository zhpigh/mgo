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

use crate::domain::{ConnectionState, Platform, TargetKind, now_ms};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;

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
            settings_uri_or_path: Some("tcp://127.0.0.1:17333".to_string()),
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

// ============================================================================
// V2 Dynamic Per-Permission Dual-End Readiness Engine & Per-Device Account Slot
// ============================================================================

/// Schema version for v2 dynamic dual-end readiness reports (`/api/v2/readiness`).
pub const DYNAMIC_READINESS_SCHEMA_VERSION: u32 = 2;

/// Maximum number of per-device permission checks accepted from a mobile sync payload.
pub const MAX_MOBILE_SYNC_CHECKS: usize = 32;

/// Maximum accepted HTTP payload size (bytes) for `POST /api/v2/readiness/{device_id}/mobile-sync`.
pub const MAX_MOBILE_SYNC_PAYLOAD_BYTES: usize = 16 * 1024;

/// Default TTL (ms) for synced mobile readiness reports before eviction.
pub const DEFAULT_MOBILE_SYNC_TTL_MS: u64 = 60_000;

/// Remaining validity window (48 hours) before an Apple ID signing slot enters `ExpiringSoon`,
/// matching Apple's 7-day free personal development certificate renewal cycle.
pub const ACCOUNT_SLOT_EXPIRING_SOON_WINDOW_MS: u64 = 48 * 3_600 * 1_000;

fn default_dynamic_schema_version() -> u32 {
    DYNAMIC_READINESS_SCHEMA_VERSION
}

fn default_true() -> bool {
    true
}

/// Honest 5-state lifecycle for a single dynamic permission / prerequisite step.
///
/// Strict no-fake-green invariant: ONLY `Completed` counts as green/ready.
/// `Unknown` MUST stay gray and NEVER be promoted to `Completed`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepStatus {
    /// Verified green and satisfied.
    Completed,
    /// Automated action or build/launch is actively running.
    InProgress,
    /// Explicitly requires a human action on the phone or desktop (orange).
    NeedsHuman,
    /// Explicitly failed / denied / missing required runtime component (red).
    Failed,
    /// Not yet verifiable from host/mobile probes (gray — NEVER fake green).
    Unknown,
}

impl StepStatus {
    pub fn is_completed(self) -> bool {
        matches!(self, Self::Completed)
    }

    pub fn needs_human(self) -> bool {
        matches!(self, Self::NeedsHuman)
    }

    pub fn is_blocking(self) -> bool {
        !self.is_completed()
    }
}

/// Who needs to act to advance a readiness step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepActor {
    /// Host daemon / backend can resolve automatically without human clicks.
    Auto,
    /// Explicit human interaction on the phone or desktop OS is required.
    Human,
    /// Either host automation or human confirmation can resolve this step.
    Either,
}

/// Lifecycle stage of a dynamic readiness step across the dual-end setup flow.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadinessStage {
    /// Prerequisites required BEFORE the mobile app or runner can be installed.
    PreInstall,
    /// Installing or trusting the mobile app / signing profile on the device.
    AppInstall,
    /// Live permission checks synced from the installed mobile `mgo` app.
    PostInstallSync,
    /// End-to-end live observation & control channel verified.
    ControlReady,
}

/// Action hint rendered by Desktop UI buttons and consumed by AI harnesses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StepActionHint {
    OpenSystemSettings,
    SignInAppleId,
    InstallMobileApp,
    RetryCheck,
    WakeDevice,
    UnlockDevice,
    TrustComputer,
    EnableDeveloperMode,
    EnableUiAutomation,
    TrustDeveloperProfile,
    CloseConflictingApp,
    ConnectUsbCable,
}

/// A single dynamic per-permission / prerequisite step for a specific device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DynamicReadinessStep {
    /// Stable machine identifier (e.g. `usb_connected`, `android_oem_security_input`, `ios_apple_id_signing`).
    pub id: String,
    /// Concise plain Chinese title suitable for direct UI display.
    pub title: String,
    /// One-sentence plain explanation of what fails without this step.
    pub why: String,
    /// Brand- and OS-exact toggle path or remediation instructions.
    pub instructions: String,
    /// Honest 5-state status (never fake green).
    pub status: StepStatus,
    /// Whether this step is required for `overall_status == Ready`.
    #[serde(default = "default_true")]
    pub required: bool,
    /// Who acts next on this step (`Auto` | `Human` | `Either`).
    pub who_acts: StepActor,
    /// Dual-end readiness stage (`PreInstall` | `AppInstall` | `PostInstallSync` | `ControlReady`).
    pub stage: ReadinessStage,
    /// Optional structured UI/harness action hint.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_hint: Option<StepActionHint>,
    /// Exact machine/runtime reason when `Failed`, `NeedsHuman`, `InProgress`, or `Unknown`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Status of a per-device signing / account slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountSlotStatus {
    /// Device platform does not require an external account slot (Android / HarmonyOS / Desktop).
    NotRequired,
    /// Account slot is required (e.g. iOS control signing) and no account is bound for this device UDID yet.
    Unbound,
    /// Account metadata is bound and active for this device UDID.
    SignedIn,
    /// Bound signing certificate/profile is approaching expiration.
    ExpiringSoon,
    /// Bound signing certificate/profile has expired and requires re-signing.
    Expired,
    /// Two-factor authentication confirmation is required to complete signing.
    NeedsTwoFactor,
}

/// Strictly per-device isolated account slot metadata (NEVER stores passwords or tokens).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceAccountSlot {
    /// `false` for Android/HarmonyOS/Desktop; `true` for iOS control signing.
    pub required: bool,
    /// Strict per-device isolation key (e.g. `ios:<udid>`), ensuring multiple iPhones on the
    /// same computer can bind completely independent Apple IDs.
    pub isolation_key: String,
    /// Display/masked Apple ID email label if bound (NEVER password/token).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bound_account_label: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires_at_ms: Option<u64>,
    pub status: AccountSlotStatus,
}

impl DeviceAccountSlot {
    /// Constructs a non-required slot for platforms that do not require Apple ID signing.
    pub fn not_required(isolation_key: impl Into<String>) -> Self {
        Self {
            required: false,
            isolation_key: isolation_key.into(),
            bound_account_label: None,
            team_id: None,
            expires_at_ms: None,
            status: AccountSlotStatus::NotRequired,
        }
    }

    /// Constructs a default unbound per-UDID iOS signing slot.
    pub fn ios_unbound(udid: &str) -> Self {
        Self {
            required: true,
            isolation_key: ios_account_isolation_key(udid),
            bound_account_label: None,
            team_id: None,
            expires_at_ms: None,
            status: AccountSlotStatus::Unbound,
        }
    }

    /// Constructs a bound or status-tracked per-UDID iOS signing slot.
    pub fn for_ios(
        udid: &str,
        bound_account_label: Option<String>,
        team_id: Option<String>,
        expires_at_ms: Option<u64>,
        status: AccountSlotStatus,
    ) -> Self {
        Self {
            required: true,
            isolation_key: ios_account_isolation_key(udid),
            bound_account_label,
            team_id,
            expires_at_ms,
            status,
        }
    }

    /// Evaluates the effective [`AccountSlotStatus`] at `current_ms` by strictly enforcing
    /// `expires_at_ms`:
    /// - `current_ms >= expires_at_ms` => [`AccountSlotStatus::Expired`] (NEVER green!)
    /// - `expires_at_ms - current_ms <= 48h` => [`AccountSlotStatus::ExpiringSoon`]
    /// - Otherwise preserves the active status (upgrading stale `ExpiringSoon` back to `SignedIn`
    ///   if a fresh future expiry >48h was recorded).
    pub fn resolve_status_at(&self, current_ms: u64) -> AccountSlotStatus {
        if !self.required || self.status == AccountSlotStatus::NotRequired {
            return AccountSlotStatus::NotRequired;
        }
        let Some(exp) = self.expires_at_ms else {
            return self.status;
        };
        if current_ms >= exp {
            return AccountSlotStatus::Expired;
        }
        match self.status {
            AccountSlotStatus::SignedIn
            | AccountSlotStatus::ExpiringSoon
            | AccountSlotStatus::Expired => {
                if exp.saturating_sub(current_ms) <= ACCOUNT_SLOT_EXPIRING_SOON_WINDOW_MS {
                    AccountSlotStatus::ExpiringSoon
                } else {
                    AccountSlotStatus::SignedIn
                }
            }
            other => other,
        }
    }

    /// Returns a clone of this slot with `status` dynamically reconciled against `current_ms`.
    pub fn with_resolved_expiry(&self, current_ms: u64) -> Self {
        let mut cloned = self.clone();
        cloned.status = self.resolve_status_at(current_ms);
        cloned
    }
}

/// Canonical per-UDID account slot isolation key (`ios:<udid>`).
pub fn ios_account_isolation_key(udid: &str) -> String {
    let trimmed = udid.trim();
    let stripped = trimmed.strip_prefix("ios:").unwrap_or(trimmed);
    format!("ios:{stripped}")
}

/// Metadata-only request body for `POST /api/v2/readiness/{device_id}/account-binding`.
///
/// Strictly rejects unknown fields (`deny_unknown_fields`) so passwords, tokens, or secrets
/// can NEVER be accepted by this metadata-only endpoint.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct AccountBindingRequest {
    #[serde(default)]
    pub bound_account_label: Option<String>,
    #[serde(default)]
    pub team_id: Option<String>,
    #[serde(default)]
    pub expires_at_ms: Option<u64>,
    #[serde(default)]
    pub status: Option<AccountSlotStatus>,
    #[serde(default)]
    pub clear: bool,
}

/// Response for `GET /api/v2/readiness/accounts`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AccountSlotsResponse {
    #[serde(default = "default_dynamic_schema_version")]
    pub schema_version: u32,
    pub accounts: Vec<DeviceAccountSlot>,
}

/// Overall aggregated readiness state for a single device.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum OverallReadinessStatus {
    /// Every required step is strictly `StepStatus::Completed` and the device is online.
    Ready,
    /// One or more required steps require attention (`NeedsHuman`, `Failed`, or `Unknown`).
    NeedsAttention { count: usize },
    /// No step is failed/unknown/needs-human, and at least one required step is `InProgress`.
    InProgress,
    /// Device is physically offline or disconnected.
    Offline,
}

impl OverallReadinessStatus {
    pub fn is_ready(self) -> bool {
        matches!(self, Self::Ready)
    }

    pub fn attention_count(self) -> usize {
        match self {
            Self::NeedsAttention { count } => count,
            _ => 0,
        }
    }
}

/// First non-completed required step surfaced cleanly for both Desktop UI and AI harnesses.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NextActionableStep {
    pub step_id: String,
    pub title: String,
    pub why: String,
    pub instructions: String,
    pub status: StepStatus,
    pub who_acts: StepActor,
    pub stage: ReadinessStage,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub action_hint: Option<StepActionHint>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

impl NextActionableStep {
    pub fn from_step(step: &DynamicReadinessStep) -> Self {
        Self {
            step_id: step.id.clone(),
            title: step.title.clone(),
            why: step.why.clone(),
            instructions: step.instructions.clone(),
            status: step.status,
            who_acts: step.who_acts,
            stage: step.stage,
            action_hint: step.action_hint,
            detail: step.detail.clone(),
        }
    }
}

/// A single local permission light pushed by an installed mobile `mgo` app.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MobileCheckItem {
    pub id: String,
    pub title: String,
    pub status: StepStatus,
    #[serde(default = "default_true")]
    pub required: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
}

/// Dual-end readiness payload pushed by installed mobile `mgo` apps (iOS / Android / HarmonyOS)
/// to `POST /api/v2/readiness/{device_id}/mobile-sync`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MobileReadinessReport {
    pub device_id: String,
    pub platform: Platform,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os_version: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manufacturer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub brand: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default)]
    pub reported_at_ms: u64,
    #[serde(default)]
    pub checks: Vec<MobileCheckItem>,
}

/// Strictly validates a readiness `device_id` path parameter or payload identifier.
pub fn validate_readiness_device_id(device_id: &str) -> Result<(), String> {
    if device_id.is_empty() || device_id.len() > 128 {
        return Err("device_id must be 1..=128 characters".to_string());
    }
    if device_id.starts_with('-')
        || device_id.starts_with('.')
        || device_id.contains("..")
        || device_id.contains('/')
        || device_id.contains('\\')
    {
        return Err("device_id contains forbidden path or option characters".to_string());
    }
    if !device_id
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'_' | b'-' | b'.'))
    {
        return Err("device_id contains invalid characters".to_string());
    }
    Ok(())
}

fn validate_safe_text_field(
    field: &str,
    val: &str,
    max_len: usize,
    allow_empty: bool,
) -> Result<(), String> {
    if !allow_empty && val.trim().is_empty() {
        return Err(format!("{field} must not be empty"));
    }
    if val.len() > max_len {
        return Err(format!("{field} exceeds maximum length of {max_len} bytes"));
    }
    if val.chars().any(|c| c.is_control()) {
        return Err(format!("{field} must not contain control characters"));
    }
    Ok(())
}

/// Validates a metadata-only account display label (never allows secrets/tokens or control chars).
pub fn validate_account_label(label: &str) -> Result<String, String> {
    let trimmed = label.trim();
    validate_safe_text_field("bound_account_label", trimmed, 128, false)?;
    if trimmed.chars().any(|c| c.is_whitespace()) {
        return Err("bound_account_label must not contain whitespace".to_string());
    }
    Ok(trimmed.to_string())
}

/// Validates a metadata-only team ID string (`A-Z0-9`, 1..=32 chars).
pub fn validate_team_id(team_id: &str) -> Result<String, String> {
    let trimmed = team_id.trim();
    if trimmed.is_empty() || trimmed.len() > 32 {
        return Err("team_id must be 1..=32 characters".to_string());
    }
    if !trimmed
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err("team_id contains invalid characters".to_string());
    }
    Ok(trimmed.to_string())
}

impl MobileReadinessReport {
    /// Strictly validates bounds, character hygiene, and schema invariants on incoming mobile sync reports.
    pub fn validate(&self) -> Result<(), String> {
        validate_readiness_device_id(&self.device_id)?;
        if self.checks.len() > MAX_MOBILE_SYNC_CHECKS {
            return Err(format!(
                "checks count {} exceeds maximum {MAX_MOBILE_SYNC_CHECKS}",
                self.checks.len()
            ));
        }
        if let Some(v) = &self.app_version {
            validate_safe_text_field("app_version", v, 64, true)?;
        }
        if let Some(v) = &self.os_version {
            validate_safe_text_field("os_version", v, 64, true)?;
        }
        if let Some(v) = &self.manufacturer {
            validate_safe_text_field("manufacturer", v, 64, true)?;
        }
        if let Some(v) = &self.brand {
            validate_safe_text_field("brand", v, 64, true)?;
        }
        if let Some(v) = &self.model {
            validate_safe_text_field("model", v, 96, true)?;
        }
        let mut seen_ids = HashSet::with_capacity(self.checks.len());
        for check in &self.checks {
            if check.id.is_empty() || check.id.len() > 64 {
                return Err("check.id must be 1..=64 ASCII characters".to_string());
            }
            if !check
                .id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
            {
                return Err(format!(
                    "check.id {:?} contains invalid characters",
                    check.id
                ));
            }
            if !seen_ids.insert(check.id.as_str()) {
                return Err(format!("duplicate check.id {:?}", check.id));
            }
            validate_safe_text_field("check.title", &check.title, 160, false)?;
            if let Some(d) = &check.detail {
                validate_safe_text_field("check.detail", d, 512, true)?;
            }
        }
        Ok(())
    }
}

/// Response returned to the mobile `mgo` app from `POST /api/v2/readiness/{device_id}/mobile-sync`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MobileSyncResponse {
    pub synced: bool,
    pub device_id: String,
    pub synced_at_ms: u64,
    pub ttl_ms: u64,
    pub device: DeviceReadinessSummary,
}

/// Dual-end readiness summary for a single device (Desktop UI + AI Harness contract).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceReadinessSummary {
    pub device_id: String,
    pub device_name: String,
    pub platform: Platform,
    pub target_kind: TargetKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub manufacturer: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub brand: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub os_version: Option<String>,
    pub is_mock: bool,
    pub overall_status: OverallReadinessStatus,
    pub all_ready: bool,
    pub completed_required_count: usize,
    pub total_required_count: usize,
    pub mobile_app_installed: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_mobile_sync_ms: Option<u64>,
    pub account_slot: DeviceAccountSlot,
    pub host_checks: Vec<DynamicReadinessStep>,
    pub mobile_checks: Vec<DynamicReadinessStep>,
    pub steps: Vec<DynamicReadinessStep>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_actionable_step: Option<NextActionableStep>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub who_acts: Option<StepActor>,
}

impl DeviceReadinessSummary {
    /// Deterministically computes `steps`, `overall_status`, `all_ready`, counters, and
    /// `next_actionable_step` from `host_checks` and `mobile_checks`.
    ///
    /// Strict no-fake-green invariant:
    /// - Fails closed when `total_required_count == 0`.
    /// - `overall_status == Ready` ONLY when `is_offline == false`, `total_required_count > 0`,
    ///   and EVERY required step has `status == StepStatus::Completed`.
    /// - `Unknown`, `NeedsHuman`, and `Failed` required steps NEVER produce `Ready`.
    #[allow(clippy::too_many_arguments)]
    pub fn build(
        device_id: impl Into<String>,
        device_name: impl Into<String>,
        platform: Platform,
        target_kind: TargetKind,
        manufacturer: Option<String>,
        brand: Option<String>,
        model: Option<String>,
        os_version: Option<String>,
        is_mock: bool,
        is_offline: bool,
        mobile_app_installed: bool,
        last_mobile_sync_ms: Option<u64>,
        account_slot: DeviceAccountSlot,
        host_checks: Vec<DynamicReadinessStep>,
        mobile_checks: Vec<DynamicReadinessStep>,
    ) -> Self {
        let mut steps = Vec::with_capacity(host_checks.len() + mobile_checks.len());
        let mut seen_ids = HashSet::new();
        for s in &host_checks {
            if seen_ids.insert(s.id.clone()) {
                steps.push(s.clone());
            }
        }
        for s in &mobile_checks {
            if seen_ids.insert(s.id.clone()) {
                steps.push(s.clone());
            }
        }
        // Keep stage progression deterministic (PreInstall -> AppInstall -> PostInstallSync -> ControlReady)
        // while preserving relative order within each stage.
        steps.sort_by_key(|s| s.stage);

        let required_steps: Vec<&DynamicReadinessStep> =
            steps.iter().filter(|s| s.required).collect();
        let total_required_count = required_steps.len();
        let completed_required_count = required_steps
            .iter()
            .filter(|s| s.status.is_completed())
            .count();

        let non_completed_required: Vec<&DynamicReadinessStep> = required_steps
            .iter()
            .copied()
            .filter(|s| !s.status.is_completed())
            .collect();

        let has_attention_blocker = non_completed_required.iter().any(|s| {
            matches!(
                s.status,
                StepStatus::NeedsHuman | StepStatus::Failed | StepStatus::Unknown
            )
        });
        let has_in_progress = non_completed_required
            .iter()
            .any(|s| s.status == StepStatus::InProgress);

        let overall_status = if is_offline {
            OverallReadinessStatus::Offline
        } else if total_required_count == 0 {
            OverallReadinessStatus::NeedsAttention { count: 1 }
        } else if non_completed_required.is_empty() {
            OverallReadinessStatus::Ready
        } else if !has_attention_blocker && has_in_progress {
            OverallReadinessStatus::InProgress
        } else {
            OverallReadinessStatus::NeedsAttention {
                count: non_completed_required.len(),
            }
        };

        let all_ready = overall_status.is_ready();
        let next_actionable_step = non_completed_required
            .first()
            .map(|step| NextActionableStep::from_step(step));
        let who_acts = next_actionable_step.as_ref().map(|s| s.who_acts);

        Self {
            device_id: device_id.into(),
            device_name: device_name.into(),
            platform,
            target_kind,
            manufacturer: normalize_opt_str(manufacturer),
            brand: normalize_opt_str(brand),
            model: normalize_opt_str(model),
            os_version: normalize_opt_str(os_version),
            is_mock,
            overall_status,
            all_ready,
            completed_required_count,
            total_required_count,
            mobile_app_installed,
            last_mobile_sync_ms,
            account_slot,
            host_checks,
            mobile_checks,
            steps,
            next_actionable_step,
            who_acts,
        }
    }

    /// Returns `true` when any required step requires human action or attention.
    pub fn needs_human_action(&self) -> bool {
        self.steps.iter().any(|s| {
            s.required
                && matches!(
                    s.status,
                    StepStatus::NeedsHuman | StepStatus::Failed | StepStatus::Unknown
                )
                && matches!(s.who_acts, StepActor::Human | StepActor::Either)
        }) || matches!(
            self.overall_status,
            OverallReadinessStatus::NeedsAttention { .. } | OverallReadinessStatus::Offline
        )
    }
}

fn normalize_opt_str(val: Option<String>) -> Option<String> {
    val.map(|s| s.trim().to_string()).filter(|s| !s.is_empty())
}

/// Fleet-wide live readiness snapshot returned by `GET /api/v2/readiness` and `mgo readiness --json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FleetReadinessReport {
    #[serde(default = "default_dynamic_schema_version")]
    pub schema_version: u32,
    pub node_id: String,
    pub node_name: String,
    pub host_platform: Platform,
    pub generated_at_ms: u64,
    pub is_mock: bool,
    pub all_ready: bool,
    pub needs_human_count: usize,
    pub ready_device_count: usize,
    pub total_device_count: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next_step: Option<NextActionableStep>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub who_acts: Option<StepActor>,
    pub devices: Vec<DeviceReadinessSummary>,
    pub account_slots: Vec<DeviceAccountSlot>,
}

impl FleetReadinessReport {
    pub fn from_devices(
        node_id: impl Into<String>,
        node_name: impl Into<String>,
        host_platform: Platform,
        generated_at_ms: u64,
        is_mock: bool,
        devices: Vec<DeviceReadinessSummary>,
        extra_account_slots: Vec<DeviceAccountSlot>,
    ) -> Self {
        let total_device_count = devices.len();
        let ready_device_count = devices.iter().filter(|d| d.all_ready).count();
        let needs_human_count = devices
            .iter()
            .filter(|d| !d.all_ready && d.needs_human_action())
            .count();
        let all_ready = total_device_count > 0 && ready_device_count == total_device_count;

        let next_step = devices
            .iter()
            .find(|d| !d.all_ready)
            .and_then(|d| d.next_actionable_step.clone());
        let who_acts = next_step.as_ref().map(|s| s.who_acts);

        let mut account_slots = Vec::new();
        let mut seen_keys = HashSet::new();
        for d in &devices {
            if seen_keys.insert(d.account_slot.isolation_key.clone()) {
                account_slots.push(d.account_slot.clone());
            }
        }
        for slot in extra_account_slots {
            if seen_keys.insert(slot.isolation_key.clone()) {
                account_slots.push(slot);
            }
        }

        Self {
            schema_version: DYNAMIC_READINESS_SCHEMA_VERSION,
            node_id: node_id.into(),
            node_name: node_name.into(),
            host_platform,
            generated_at_ms,
            is_mock,
            all_ready,
            needs_human_count,
            ready_device_count,
            total_device_count,
            next_step,
            who_acts,
            devices,
            account_slots,
        }
    }
}

/// Parses the major iOS version number from strings like `"16.7.10"`, `"18.3.1"`, or `"iOS 17.5"`.
pub fn parse_ios_major_version(os_version: Option<&str>) -> Option<u32> {
    let raw = os_version?.trim();
    if raw.is_empty() {
        return None;
    }
    let cleaned = raw
        .strip_prefix("iOS")
        .or_else(|| raw.strip_prefix("ios"))
        .map(str::trim)
        .unwrap_or(raw);
    cleaned.split('.').next()?.trim().parse::<u32>().ok()
}

/// Structured classification of `IosRunnerSupervisor` diagnostic strings for honest step mapping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IosSupervisorDiagnosis {
    /// No Apple ID / signing certificate / development team configured in Xcode or account slot.
    NoAccountsOrSigning,
    /// Provisioning profile is expired or does not include this specific iPhone's UDID.
    ProfileMissingDeviceOrExpired,
    /// iPhone Developer Mode is disabled.
    DeveloperModeDisabled,
    /// Developer certificate is not yet trusted under VPN & Device Management.
    UntrustedDeveloperCert,
    /// iOS 17/18 Automation Mode / UI Automation confirmation is pending on iPhone.
    AutomationModeRequired,
    /// iPhone screen is locked with passcode.
    DeviceLocked,
    /// Automated first-time build, launch, or Xcode device symbol prep in progress.
    BuildingOrLaunching,
    /// Unclassified error.
    OtherFailure,
}

/// Classifies raw `ios_runner_supervisor` / `xcodebuild` diagnostic text into a typed state,
/// accurately distinguishing `No Accounts` / missing UDID provisioning profile vs Automation Mode
/// vs Developer Mode vs untrusted cert vs locked device vs in-progress launch.
pub fn classify_ios_supervisor_diagnostic(diag: &str) -> IosSupervisorDiagnosis {
    let lower = diag.to_ascii_lowercase();

    if lower.contains("developer mode") && (lower.contains("disabled") || lower.contains("enable"))
    {
        return IosSupervisorDiagnosis::DeveloperModeDisabled;
    }

    if lower.contains("automation mode")
        || lower.contains("automationmode-writer")
        || lower.contains("enable ui automation")
        || lower.contains("自动化模式")
        || lower.contains("ui 自动化")
    {
        return IosSupervisorDiagnosis::AutomationModeRequired;
    }

    if lower.contains("trust developer certificate")
        || lower.contains("verify developer app")
        || lower.contains("not been explicitly trusted")
        || lower.contains("untrusted")
        || lower.contains("code signature has not been validated")
    {
        return IosSupervisorDiagnosis::UntrustedDeveloperCert;
    }

    if lower.contains("no accounts")
        || lower.contains("there are no accounts")
        || lower.contains("add a new account")
        || lower.contains("no signing certificate")
        || lower.contains("requires a development team")
        || lower.contains("xcode code signing")
        || lower.contains("sign in to xcode")
        || lower.contains("automatic signing is unable")
        || lower.contains("code signing is required")
        || lower.contains("no profiles for")
    {
        return IosSupervisorDiagnosis::NoAccountsOrSigning;
    }

    if lower.contains("missing this iphone's provisioning profile")
        || lower.contains("doesn't include the currently selected device")
        || lower.contains("does not include the currently selected device")
        || lower.contains("is not included in the provisioning profile")
        || (lower.contains("provisioning profile")
            && (lower.contains("expired") || lower.contains("missing") || lower.contains("stale")))
    {
        return IosSupervisorDiagnosis::ProfileMissingDeviceOrExpired;
    }

    if lower.contains("unlock iphone")
        || lower.contains("device is locked")
        || lower.contains("passcode")
    {
        return IosSupervisorDiagnosis::DeviceLocked;
    }

    if lower.contains("building apple xcuitest")
        || lower.contains("launching apple xcuitest")
        || lower.contains("preparing for development")
        || lower.contains("retrying automatically")
        || lower.contains("rebuilding once")
    {
        return IosSupervisorDiagnosis::BuildingOrLaunching;
    }

    IosSupervisorDiagnosis::OtherFailure
}

fn mobile_check_by_id<'a>(
    mobile_sync: Option<&'a MobileReadinessReport>,
    id: &str,
) -> Option<&'a MobileCheckItem> {
    mobile_sync.and_then(|r| r.checks.iter().find(|c| c.id == id))
}

fn build_mobile_checks(
    platform: Platform,
    mobile_sync: Option<&MobileReadinessReport>,
    host_step_ids: &HashSet<String>,
) -> (bool, Option<u64>, Vec<DynamicReadinessStep>) {
    let Some(report) = mobile_sync else {
        let install_step = DynamicReadinessStep {
            id: "mobile_app_installed".to_string(),
            title: "安装手机端 mgo 应用（可选增强）".to_string(),
            why: "安装手机端 mgo 应用后可实时双向同步权限绿灯，并解锁手机本机自控与局域网协同。"
                .to_string(),
            instructions: match platform {
                Platform::Android => "通过 USB / 电脑端将 mgo Android 安装包安装到手机并打开一次完成权限同步".to_string(),
                Platform::Ios => "完成此设备 Apple ID 签名后安装手机端 mgo 应用，打开后自动回传本地网络与权限状态".to_string(),
                Platform::HarmonyOs | Platform::HarmonyOsDesktop => {
                    "安装 HarmonyOS 版 mgo 应用并打开一次，以启用本机无障碍与权限实时同步".to_string()
                }
                _ => "安装对应端侧 mgo 应用".to_string(),
            },
            status: StepStatus::Unknown,
            required: false,
            who_acts: StepActor::Either,
            stage: ReadinessStage::AppInstall,
            action_hint: Some(StepActionHint::InstallMobileApp),
            detail: Some("尚未收到手机端 mgo 应用同步心跳（USB 基础投屏与控制不强制依赖安装手机端应用）".to_string()),
        };
        return (false, None, vec![install_step]);
    };

    let mut checks = Vec::with_capacity(report.checks.len() + 1);
    let version_note = report
        .app_version
        .as_deref()
        .map(|v| format!("（v{v}）"))
        .unwrap_or_default();
    checks.push(DynamicReadinessStep {
        id: "mobile_app_installed".to_string(),
        title: "手机端 mgo 应用已安装并同步".to_string(),
        why: "手机端 mgo 应用负责上报本机权限状态并支持本机自控协同。".to_string(),
        instructions: "保持手机端 mgo 应用为最新版本即可自动同步权限状态。".to_string(),
        status: StepStatus::Completed,
        required: false,
        who_acts: StepActor::Auto,
        stage: ReadinessStage::AppInstall,
        action_hint: None,
        detail: Some(format!("已收到手机端 mgo{version_note} 实时权限上报")),
    });

    for item in &report.checks {
        if host_step_ids.contains(&item.id) {
            continue;
        }
        let (why, instructions, action_hint) = match item.id.as_str() {
            "mobile_accessibility" => (
                "未开启手机端无障碍服务时，手机脱离电脑后的本机 AI 自控能力不可用。".to_string(),
                match platform {
                    Platform::HarmonyOs | Platform::HarmonyOsDesktop => {
                        "设置 → 辅助功能 → 已安装的服务 → 开启 mgo 无障碍扩展".to_string()
                    }
                    _ => "设置 → 无障碍 → 已下载的应用 → 开启 mgo 服务".to_string(),
                },
                Some(StepActionHint::OpenSystemSettings),
            ),
            "ios_local_network" => (
                "未允许「本地网络」权限时，iPhone 无法进行局域网自动发现与低延迟回传。".to_string(),
                "设置 → 隐私与安全性 → 本地网络 → 为 mgo 打开开关".to_string(),
                Some(StepActionHint::OpenSystemSettings),
            ),
            "mobile_notifications" => (
                "未开启通知权限时，后台连接提示与审批提醒可能被系统折叠。".to_string(),
                "系统设置 → 应用通知 → 为 mgo 开启允许通知".to_string(),
                Some(StepActionHint::OpenSystemSettings),
            ),
            _ => (
                "手机端上报的本机运行前提项，未就绪时可能影响端侧协同能力。".to_string(),
                "在手机端 mgo 应用中按照提示完成对应系统权限开关后点击刷新".to_string(),
                Some(StepActionHint::OpenSystemSettings),
            ),
        };
        let who_acts = if item.status.is_completed() {
            StepActor::Auto
        } else {
            StepActor::Human
        };
        checks.push(DynamicReadinessStep {
            id: item.id.clone(),
            title: item.title.clone(),
            why,
            instructions,
            status: item.status,
            required: item.required,
            who_acts,
            stage: ReadinessStage::PostInstallSync,
            action_hint: (!item.status.is_completed())
                .then_some(action_hint)
                .flatten(),
            detail: item.detail.clone(),
        });
    }

    (true, Some(report.reported_at_ms), checks)
}

/// Live host-side probe input for dynamic Android readiness evaluation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AndroidHostProbeInput {
    pub device_id: String,
    pub device_name: String,
    pub serial: String,
    pub connection_state: ConnectionState,
    pub raw_adb_state: Option<String>,
    pub manufacturer: Option<String>,
    pub brand: Option<String>,
    pub model: Option<String>,
    pub os_version: Option<String>,
    pub has_scrcpy_server: bool,
    pub inject_events_denied: bool,
    pub awake: Option<bool>,
    pub control_verified: bool,
    pub is_mock: bool,
}

/// Evaluates brand-specific, dynamic per-permission Android readiness combining host live probes
/// and optional dual-end mobile sync state.
pub fn evaluate_android_dynamic_readiness(
    input: &AndroidHostProbeInput,
    mobile_sync: Option<&MobileReadinessReport>,
) -> DeviceReadinessSummary {
    let manufacturer = input
        .manufacturer
        .clone()
        .or_else(|| mobile_sync.and_then(|m| m.manufacturer.clone()));
    let brand = input
        .brand
        .clone()
        .or_else(|| mobile_sync.and_then(|m| m.brand.clone()));
    let model = input
        .model
        .clone()
        .or_else(|| mobile_sync.and_then(|m| m.model.clone()))
        .or_else(|| Some(input.device_name.clone()));
    let os_version = input
        .os_version
        .clone()
        .or_else(|| mobile_sync.and_then(|m| m.os_version.clone()));

    let oem = AndroidOemProfile::detect(
        manufacturer.as_deref().unwrap_or(""),
        brand.as_deref().or(Some(input.device_name.as_str())),
    );

    let is_offline = matches!(
        input.connection_state,
        ConnectionState::Offline | ConnectionState::Unavailable
    );
    let usb_seen = matches!(
        input.connection_state,
        ConnectionState::Ready | ConnectionState::Unauthorized
    );

    let usb_debug_instructions = match oem {
        AndroidOemProfile::Oplus => {
            "OPPO / OnePlus (ColorOS)：设置 → 关于本机 → 版本信息（连点「版本号」7次）→ 系统设置 → 开发者选项 → 开启「USB 调试」，并在弹窗勾选「一律允许使用这台计算机进行调试」"
        }
        AndroidOemProfile::Xiaomi => {
            "小米 / Redmi (MIUI / HyperOS)：设置 → 我的设备 → 全部参数与信息（连点「OS 版本 / MIUI 版本」7次）→ 更多设置 → 开发者选项 → 开启「USB 调试」并确认授权"
        }
        AndroidOemProfile::Vivo => {
            "vivo / iQOO (OriginOS)：设置 → 系统管理 → 关于手机 → 软件版本号（连点7次）→ 开发者选项 → 开启「USB 调试」并在弹窗点击允许"
        }
        AndroidOemProfile::HuaweiHonor => {
            "华为 / 荣耀：设置 → 关于手机 → 版本号（连点7次）→ 系统和更新 → 开发人员选项 → 开启「USB 调试」"
        }
        AndroidOemProfile::Standard => {
            "设置 → 关于手机 → 版本号（连点7次）→ 系统 → 开发者选项 → 开启「USB 调试」，连线后在弹窗点击「允许」"
        }
    };

    let mut host_checks = Vec::new();

    // 1. USB physical connection
    host_checks.push(DynamicReadinessStep {
        id: "usb_connected".to_string(),
        title: "USB 数据线连接已识别".to_string(),
        why: "未通过具备数据传输能力的 USB 线连接电脑时，ADB 无法发现设备。".to_string(),
        instructions: "使用支持数据传输的 USB 线将 Android 手机连接至电脑，并将 USB 用途切换为「传输文件」或「仅充电（允许调试）」".to_string(),
        status: if usb_seen {
            StepStatus::Completed
        } else {
            StepStatus::NeedsHuman
        },
        required: true,
        who_acts: if usb_seen {
            StepActor::Auto
        } else {
            StepActor::Human
        },
        stage: ReadinessStage::PreInstall,
        action_hint: (!usb_seen).then_some(StepActionHint::ConnectUsbCable),
        detail: if usb_seen {
            None
        } else {
            Some(format!(
                "当前 ADB 连接状态：{}",
                input.raw_adb_state.as_deref().unwrap_or("offline")
            ))
        },
    });

    // 2. USB debugging & RSA authorization
    let (usb_dbg_status, usb_dbg_detail) = match input.connection_state {
        ConnectionState::Ready => (StepStatus::Completed, None),
        ConnectionState::Unauthorized => (
            StepStatus::NeedsHuman,
            Some("手机端尚未确认「允许 USB 调试」RSA 授权弹窗".to_string()),
        ),
        _ => (
            StepStatus::Unknown,
            Some("请先建立 USB 连接后再验证 USB 调试授权状态".to_string()),
        ),
    };
    host_checks.push(DynamicReadinessStep {
        id: "android_usb_debugging".to_string(),
        title: "开启「USB 调试」并信任此电脑".to_string(),
        why: "未开启 USB 调试或未点击「允许」授权时，电脑无法投屏或向手机发送指令。".to_string(),
        instructions: usb_debug_instructions.to_string(),
        status: usb_dbg_status,
        required: true,
        who_acts: if usb_dbg_status.is_completed() {
            StepActor::Auto
        } else {
            StepActor::Human
        },
        stage: ReadinessStage::PreInstall,
        action_hint: (!usb_dbg_status.is_completed()).then_some(StepActionHint::OpenSystemSettings),
        detail: usb_dbg_detail,
    });

    // 3. Dynamic OEM security injection switch — ONLY generated for OEMs that enforce it!
    if oem != AndroidOemProfile::Standard {
        let (title, instructions) = match oem {
            AndroidOemProfile::Oplus => (
                "开启「禁止权限监控」".to_string(),
                "OPPO / OnePlus (ColorOS)：设置 → 关于本机 → 版本信息(连点7次) → 系统设置 → 开发者选项 → 开启「USB 调试」与底部「禁止权限监控」".to_string(),
            ),
            AndroidOemProfile::Xiaomi => (
                "开启「USB 调试（安全设置）」".to_string(),
                "小米 / Redmi (MIUI / HyperOS)：设置 → 更多设置 → 开发者选项 → 开启「USB 调试（安全设置）」（允许通过 USB 模拟点击与按键）".to_string(),
            ),
            AndroidOemProfile::Vivo => (
                "开启「USB 模拟点击」".to_string(),
                "vivo / iQOO (OriginOS)：设置 → 系统管理 → 开发者选项 → 开启「USB 模拟点击」".to_string(),
            ),
            AndroidOemProfile::HuaweiHonor => (
                "开启「仅充电模式下允许 ADB 调试」".to_string(),
                "华为 / 荣耀：设置 → 系统和更新 → 开发人员选项 → 开启「仅充电模式下允许 ADB 调试」".to_string(),
            ),
            AndroidOemProfile::Standard => unreachable!(),
        };

        let mobile_oem = mobile_check_by_id(mobile_sync, "android_oem_security_input");
        let (oem_status, oem_detail) = if input.inject_events_denied {
            // Host live denial ALWAYS wins (fail-closed).
            (
                StepStatus::NeedsHuman,
                Some(
                    "检测到 INJECT_EVENTS / SecurityException 被系统拦截，无法注入触控或按键"
                        .to_string(),
                ),
            )
        } else if let Some(mc) = mobile_oem {
            (mc.status, mc.detail.clone())
        } else if input.control_verified && input.connection_state == ConnectionState::Ready {
            (StepStatus::Completed, None)
        } else if input.connection_state == ConnectionState::Ready {
            (
                StepStatus::Unknown,
                Some(
                    "该品牌 ROM 需要开启厂商安全输入开关；尚未收到控制通道成功验证或手机端绿灯确认"
                        .to_string(),
                ),
            )
        } else {
            (
                StepStatus::Unknown,
                Some("等待 USB 调试就绪后检测厂商安全输入权限".to_string()),
            )
        };

        host_checks.push(DynamicReadinessStep {
            id: "android_oem_security_input".to_string(),
            title,
            why: "未开启该品牌专属安全输入开关时，电脑与 AI 只能看画面但点击/输入会被系统安全策略拦截。".to_string(),
            instructions,
            status: oem_status,
            required: true,
            who_acts: if oem_status.is_completed() {
                StepActor::Auto
            } else {
                StepActor::Human
            },
            stage: ReadinessStage::PreInstall,
            action_hint: (!oem_status.is_completed()).then_some(StepActionHint::OpenSystemSettings),
            detail: oem_detail,
        });
    }

    // 4. Optional dynamic wake step when host power cache reports screen is currently asleep
    if input.awake == Some(false) && input.connection_state == ConnectionState::Ready {
        host_checks.push(DynamicReadinessStep {
            id: "android_screen_awake".to_string(),
            title: "唤醒设备屏幕".to_string(),
            why: "设备当前处于熄屏休眠状态，点击画面会自动尝试唤醒，如设锁屏密码需先解锁。"
                .to_string(),
            instructions: "点击电脑镜像窗口自动唤醒屏幕，或在手机侧按电源键亮屏并解锁".to_string(),
            status: StepStatus::NeedsHuman,
            required: false,
            who_acts: StepActor::Either,
            stage: ReadinessStage::ControlReady,
            action_hint: Some(StepActionHint::WakeDevice),
            detail: Some("电源状态缓存显示屏幕当前熄屏（asleep）".to_string()),
        });
    }

    // 5. E2E stream & control channel verification
    let (e2e_status, e2e_actor, e2e_hint, e2e_detail) = if !input.has_scrcpy_server {
        (
            StepStatus::Failed,
            StepActor::Human,
            Some(StepActionHint::RetryCheck),
            Some("未在主机找到 scrcpy-server，无法建立实时投屏与控制通道".to_string()),
        )
    } else if input.inject_events_denied {
        (
            StepStatus::NeedsHuman,
            StepActor::Human,
            Some(StepActionHint::OpenSystemSettings),
            Some("输入通道因缺少厂商安全注入权限被系统拒绝".to_string()),
        )
    } else if input.connection_state != ConnectionState::Ready {
        (
            StepStatus::Unknown,
            StepActor::Auto,
            Some(StepActionHint::RetryCheck),
            Some("等待 USB 调试连接就绪后验证实时控制通道".to_string()),
        )
    } else if input.control_verified {
        (StepStatus::Completed, StepActor::Auto, None, None)
    } else if oem == AndroidOemProfile::Standard {
        // Standard Android with ADB Ready + scrcpy-server present is ready for immediate control.
        (StepStatus::Completed, StepActor::Auto, None, None)
    } else {
        let oem_ok = host_checks
            .iter()
            .find(|s| s.id == "android_oem_security_input")
            .is_some_and(|s| s.status.is_completed());
        if oem_ok {
            (StepStatus::Completed, StepActor::Auto, None, None)
        } else {
            (
                StepStatus::Unknown,
                StepActor::Either,
                Some(StepActionHint::RetryCheck),
                Some("等待厂商安全输入开关确认或首次控制握手验证".to_string()),
            )
        }
    };

    host_checks.push(DynamicReadinessStep {
        id: "e2e_control_verified".to_string(),
        title: "端到端实时投屏与控制就绪".to_string(),
        why: "确认电脑端 scrcpy 视频流与触控/键盘注入通道可端到端正常工作。".to_string(),
        instructions: "确保已安装 scrcpy-server 且手机解锁，点击镜像画面即可验证实时控制"
            .to_string(),
        status: e2e_status,
        required: true,
        who_acts: e2e_actor,
        stage: ReadinessStage::ControlReady,
        action_hint: e2e_hint,
        detail: e2e_detail,
    });

    let host_ids: HashSet<String> = host_checks.iter().map(|s| s.id.clone()).collect();
    let (mobile_app_installed, last_mobile_sync_ms, mobile_checks) =
        build_mobile_checks(Platform::Android, mobile_sync, &host_ids);

    DeviceReadinessSummary::build(
        input.device_id.clone(),
        input.device_name.clone(),
        Platform::Android,
        TargetKind::AttachedPhone,
        manufacturer,
        brand,
        model,
        os_version,
        input.is_mock,
        is_offline,
        mobile_app_installed,
        last_mobile_sync_ms,
        DeviceAccountSlot::not_required(format!("android:{}", input.serial)),
        host_checks,
        mobile_checks,
    )
}

/// Live host-side probe input for dynamic iOS readiness evaluation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IosHostProbeInput {
    pub device_id: String,
    pub device_name: String,
    pub udid: String,
    pub model_code: Option<String>,
    pub os_version: Option<String>,
    pub usb_attached: bool,
    pub available: bool,
    pub has_capture_toolchain: bool,
    pub runner_connected: bool,
    pub supervisor_diagnostic: Option<String>,
    pub xcdevice_busy_note: Option<String>,
    pub conflict_apps: Vec<String>,
    pub is_mock: bool,
}

/// Evaluates iOS version-aware, per-UDID isolated dynamic readiness combining `usbmuxd` +
/// `lockdownd` + `ios_runner_supervisor` diagnostics + per-UDID `DeviceAccountSlot` +
/// optional dual-end `MobileReadinessReport`.
pub fn evaluate_ios_dynamic_readiness(
    input: &IosHostProbeInput,
    account_slot: Option<&DeviceAccountSlot>,
    mobile_sync: Option<&MobileReadinessReport>,
) -> DeviceReadinessSummary {
    evaluate_ios_dynamic_readiness_at(input, account_slot, mobile_sync, now_ms())
}

/// Deterministic clock-injected variant of [`evaluate_ios_dynamic_readiness`] evaluating
/// `DeviceAccountSlot.expires_at_ms` against `current_ms`.
pub fn evaluate_ios_dynamic_readiness_at(
    input: &IosHostProbeInput,
    account_slot: Option<&DeviceAccountSlot>,
    mobile_sync: Option<&MobileReadinessReport>,
    current_ms: u64,
) -> DeviceReadinessSummary {
    let os_version = input
        .os_version
        .clone()
        .or_else(|| mobile_sync.and_then(|m| m.os_version.clone()));
    let ios_major = parse_ios_major_version(os_version.as_deref());
    let is_ios17_plus = ios_major.is_none_or(|v| v >= 17);
    let needs_dev_mode = ios_major.is_none_or(|v| v >= 16);

    let diag = input
        .supervisor_diagnostic
        .as_deref()
        .map(classify_ios_supervisor_diagnostic);

    let effective_slot = match account_slot {
        Some(slot) => slot.with_resolved_expiry(current_ms),
        None => DeviceAccountSlot::ios_unbound(&input.udid),
    };

    let is_rebuilding = diag == Some(IosSupervisorDiagnosis::ProfileMissingDeviceOrExpired)
        && input
            .supervisor_diagnostic
            .as_deref()
            .is_some_and(|d| d.to_ascii_lowercase().contains("rebuilding"));

    let expiring_soon_hint = effective_slot
        .expires_at_ms
        .filter(|&exp| exp > current_ms)
        .map(|exp| {
            let rem_hours = exp.saturating_sub(current_ms).div_ceil(3_600_000);
            format!(
                "该设备 Apple ID 签名将在约 {rem_hours} 小时后到期（免费个人证书每 7 天需续签），建议尽快刷新续签"
            )
        })
        .unwrap_or_else(|| "该设备 Apple ID 签名即将到期，建议尽快刷新续签".to_string());

    let is_offline = !input.usb_attached && !input.available && !input.runner_connected;
    let mut host_checks = Vec::new();

    // 1. USB connection via usbmuxd
    host_checks.push(DynamicReadinessStep {
        id: "usb_connected".to_string(),
        title: "USB 数据线连接已识别".to_string(),
        why: "未通过 USB 连接电脑（usbmuxd 未发现设备）时，无法建立低延迟画面采集与控制通道。"
            .to_string(),
        instructions: "使用原装或支持数据传输的 Lightning / USB-C 数据线直接连接 Mac 电脑"
            .to_string(),
        status: if input.usb_attached {
            StepStatus::Completed
        } else if input.available {
            StepStatus::NeedsHuman
        } else {
            StepStatus::Failed
        },
        required: true,
        who_acts: if input.usb_attached {
            StepActor::Auto
        } else {
            StepActor::Human
        },
        stage: ReadinessStage::PreInstall,
        action_hint: (!input.usb_attached).then_some(StepActionHint::ConnectUsbCable),
        detail: if input.usb_attached {
            None
        } else if input.available {
            Some(
                "仅检测到 Wi-Fi/CoreDevice 历史配对记录，尚未检测到 USB usbmuxd 物理连线"
                    .to_string(),
            )
        } else {
            Some("iPhone 当前未连接或已离线".to_string())
        },
    });

    // 2. Trust this computer
    let trusted = input.runner_connected
        || (input.usb_attached
            && (input.model_code.is_some() || os_version.is_some() || input.available));
    let mobile_trust = mobile_check_by_id(mobile_sync, "ios_trust_computer");
    let (trust_status, trust_detail) = if trusted {
        (StepStatus::Completed, None)
    } else if let Some(mc) = mobile_trust {
        (mc.status, mc.detail.clone())
    } else if input.usb_attached {
        (
            StepStatus::NeedsHuman,
            Some("尚未读取到 iPhone 配对信息，请在手机弹窗点击「信任此电脑」".to_string()),
        )
    } else {
        (StepStatus::Unknown, Some("请先连接 USB 数据线".to_string()))
    };
    host_checks.push(DynamicReadinessStep {
        id: "ios_trust_computer".to_string(),
        title: "在 iPhone 上点击「信任此电脑」".to_string(),
        why: "未完成电脑信任配对时，系统会阻止 lockdownd 握手、画面采集与控制服务连接。"
            .to_string(),
        instructions: "解锁 iPhone，在弹出的「要信任此电脑吗？」窗口点击「信任」并输入锁屏密码"
            .to_string(),
        status: trust_status,
        required: true,
        who_acts: if trust_status.is_completed() {
            StepActor::Auto
        } else {
            StepActor::Human
        },
        stage: ReadinessStage::PreInstall,
        action_hint: (!trust_status.is_completed()).then_some(StepActionHint::TrustComputer),
        detail: trust_detail,
    });

    // 3. Developer Mode (iOS 16+)
    if needs_dev_mode {
        let mobile_dev = mobile_check_by_id(mobile_sync, "ios_developer_mode");
        let (dev_status, dev_detail) = if input.runner_connected {
            (StepStatus::Completed, None)
        } else if diag == Some(IosSupervisorDiagnosis::DeveloperModeDisabled) {
            (StepStatus::NeedsHuman, input.supervisor_diagnostic.clone())
        } else if let Some(mc) = mobile_dev {
            (mc.status, mc.detail.clone())
        } else {
            (
                StepStatus::Unknown,
                Some("尚未验证 iOS「开发者模式」是否已开启（iOS 16 及以上必需）".to_string()),
            )
        };
        host_checks.push(DynamicReadinessStep {
            id: "ios_developer_mode".to_string(),
            title: "开启 iOS「开发者模式」".to_string(),
            why: "iOS 16+ 关闭开发者模式时，系统会阻止本地控制服务与自动化测试通道启动。"
                .to_string(),
            instructions: "iPhone：设置 → 隐私与安全性 → 开发者模式 → 打开开关并按提示重启 iPhone"
                .to_string(),
            status: dev_status,
            required: true,
            who_acts: if dev_status.is_completed() {
                StepActor::Auto
            } else {
                StepActor::Human
            },
            stage: ReadinessStage::PreInstall,
            action_hint: (!dev_status.is_completed())
                .then_some(StepActionHint::EnableDeveloperMode),
            detail: dev_detail,
        });
    }

    // 4. Per-Device Apple ID Signing Slot (strictly isolated per UDID)
    let (signing_status, signing_actor, signing_hint, signing_detail) = if diag
        == Some(IosSupervisorDiagnosis::NoAccountsOrSigning)
    {
        (
            StepStatus::NeedsHuman,
            StepActor::Human,
            Some(StepActionHint::SignInAppleId),
            input
                .supervisor_diagnostic
                .clone()
                .or_else(|| Some("Xcode / 签名槽位缺少可用 Apple ID 账号或开发证书".to_string())),
        )
    } else if diag == Some(IosSupervisorDiagnosis::ProfileMissingDeviceOrExpired) {
        if is_rebuilding
            && matches!(
                effective_slot.status,
                AccountSlotStatus::SignedIn | AccountSlotStatus::ExpiringSoon
            )
        {
            (
                StepStatus::InProgress,
                StepActor::Auto,
                None,
                input.supervisor_diagnostic.clone(),
            )
        } else {
            (
                StepStatus::NeedsHuman,
                StepActor::Human,
                Some(StepActionHint::SignInAppleId),
                input.supervisor_diagnostic.clone().or_else(|| {
                    Some(format!(
                        "当前描述文件未包含此设备 UDID（{}）或已过期，请为此设备绑定 Apple ID 重新签名",
                        input.udid
                    ))
                }),
            )
        }
    } else if input.runner_connected {
        match effective_slot.status {
            AccountSlotStatus::Expired => (
                StepStatus::NeedsHuman,
                StepActor::Human,
                Some(StepActionHint::SignInAppleId),
                Some("该设备绑定的签名描述文件已过期，请重新签名".to_string()),
            ),
            AccountSlotStatus::NeedsTwoFactor => (
                StepStatus::NeedsHuman,
                StepActor::Human,
                Some(StepActionHint::SignInAppleId),
                Some("该设备 Apple ID 槽位需要完成双重认证（2FA）".to_string()),
            ),
            AccountSlotStatus::ExpiringSoon => (
                StepStatus::Completed,
                StepActor::Auto,
                None,
                Some(expiring_soon_hint.clone()),
            ),
            _ => (StepStatus::Completed, StepActor::Auto, None, None),
        }
    } else {
        match effective_slot.status {
            AccountSlotStatus::SignedIn => (StepStatus::Completed, StepActor::Auto, None, None),
            AccountSlotStatus::ExpiringSoon => (
                StepStatus::Completed,
                StepActor::Auto,
                None,
                Some(expiring_soon_hint.clone()),
            ),
            AccountSlotStatus::Expired => (
                StepStatus::NeedsHuman,
                StepActor::Human,
                Some(StepActionHint::SignInAppleId),
                Some("该设备 Apple ID 签名已过期（免费个人账号每 7 天需续签一次）".to_string()),
            ),
            AccountSlotStatus::NeedsTwoFactor => (
                StepStatus::NeedsHuman,
                StepActor::Human,
                Some(StepActionHint::SignInAppleId),
                Some("请在设备或电脑端完成该 Apple ID 的双重认证验证码".to_string()),
            ),
            AccountSlotStatus::Unbound | AccountSlotStatus::NotRequired => (
                StepStatus::NeedsHuman,
                StepActor::Human,
                Some(StepActionHint::SignInAppleId),
                Some(format!(
                    "尚未为此 iPhone（{}）绑定独立 Apple ID 签名槽位（多台 iPhone 彼此完全隔离）",
                    effective_slot.isolation_key
                )),
            ),
        }
    };

    host_checks.push(DynamicReadinessStep {
        id: "ios_apple_id_signing".to_string(),
        title: "绑定此 iPhone 专属 Apple ID 签名".to_string(),
        why: "每台 iPhone 需要独立签名的控制服务描述文件（多台 iPhone 可分别绑定不同 Apple ID，互不干扰）。".to_string(),
        instructions: "在电脑端 mgo 设备中心为此 iPhone 绑定 Apple ID 签名槽位（或在 Xcode → 设置 → 账号 中登录 Apple ID 并注册此设备 UDID）".to_string(),
        status: signing_status,
        required: true,
        who_acts: signing_actor,
        stage: ReadinessStage::PreInstall,
        action_hint: signing_hint,
        detail: signing_detail,
    });

    // 5. Trust developer profile on iPhone
    let mobile_profile = mobile_check_by_id(mobile_sync, "ios_trust_profile");
    let (profile_status, profile_detail) = if input.runner_connected {
        (StepStatus::Completed, None)
    } else if diag == Some(IosSupervisorDiagnosis::UntrustedDeveloperCert) {
        (StepStatus::NeedsHuman, input.supervisor_diagnostic.clone())
    } else if let Some(mc) = mobile_profile {
        (mc.status, mc.detail.clone())
    } else {
        (
            StepStatus::Unknown,
            Some("首次签名安装控制服务后，需在 iPhone 信任开发证书".to_string()),
        )
    };
    host_checks.push(DynamicReadinessStep {
        id: "ios_trust_profile".to_string(),
        title: "在 iPhone 信任开发者证书".to_string(),
        why: "未信任个人或企业开发者证书时，iOS 会拒绝启动控制服务 Runner。".to_string(),
        instructions: "iPhone：设置 → 通用 → VPN 与设备管理 → 点击开发者账号 → 点击「信任」"
            .to_string(),
        status: profile_status,
        required: true,
        who_acts: if profile_status.is_completed() {
            StepActor::Auto
        } else {
            StepActor::Human
        },
        stage: ReadinessStage::AppInstall,
        action_hint: (!profile_status.is_completed())
            .then_some(StepActionHint::TrustDeveloperProfile),
        detail: profile_detail,
    });

    // 6. iOS 17+/18+ Automation Mode / UI Automation (OR dynamically added if diagnostic fires on any iOS)
    if is_ios17_plus || diag == Some(IosSupervisorDiagnosis::AutomationModeRequired) {
        let mobile_uia = mobile_check_by_id(mobile_sync, "ios_ui_automation");
        let (uia_status, uia_detail) = if input.runner_connected {
            (StepStatus::Completed, None)
        } else if diag == Some(IosSupervisorDiagnosis::AutomationModeRequired) {
            (StepStatus::NeedsHuman, input.supervisor_diagnostic.clone())
        } else if let Some(mc) = mobile_uia {
            (mc.status, mc.detail.clone())
        } else {
            (
                StepStatus::Unknown,
                Some("iOS 17/18 需开启「启用 UI 自动化」并在连线时允许自动化模式".to_string()),
            )
        };
        host_checks.push(DynamicReadinessStep {
            id: "ios_ui_automation".to_string(),
            title: "开启「启用 UI 自动化」与自动化模式".to_string(),
            why:
                "iOS 17/18 未开启 UI 自动化或未确认自动化模式弹窗时，无法向 iPhone 注入触控与按键。"
                    .to_string(),
            instructions:
                "iPhone：设置 → 开发者 → 开启「启用 UI 自动化」，并在屏幕上确认启用自动化模式提示"
                    .to_string(),
            status: uia_status,
            required: true,
            who_acts: if uia_status.is_completed() {
                StepActor::Auto
            } else {
                StepActor::Human
            },
            stage: ReadinessStage::PreInstall,
            action_hint: (!uia_status.is_completed()).then_some(StepActionHint::EnableUiAutomation),
            detail: uia_detail,
        });
    }

    // 7. iOS 17+/18+ Local Network permission (required when mobile app is installed or explicitly denied)
    if is_ios17_plus || mobile_check_by_id(mobile_sync, "ios_local_network").is_some() {
        let mobile_ln = mobile_check_by_id(mobile_sync, "ios_local_network");
        let (ln_status, ln_required, ln_detail) = if let Some(mc) = mobile_ln {
            (mc.status, mc.required, mc.detail.clone())
        } else {
            (
                StepStatus::Unknown,
                false,
                Some(
                    "安装并打开手机端 mgo 后将自动探测 iOS「本地网络」权限（USB 通道可先行工作）"
                        .to_string(),
                ),
            )
        };
        host_checks.push(DynamicReadinessStep {
            id: "ios_local_network".to_string(),
            title: "允许 iOS「本地网络」权限".to_string(),
            why: "未开启本地网络权限时，手机端 mgo 应用无法在局域网自动发现电脑并实时同步权限。"
                .to_string(),
            instructions: "iPhone：设置 → 隐私与安全性 → 本地网络 → 为 mgo 打开开关".to_string(),
            status: ln_status,
            required: ln_required,
            who_acts: if ln_status.is_completed() {
                StepActor::Auto
            } else {
                StepActor::Human
            },
            stage: ReadinessStage::PostInstallSync,
            action_hint: (!ln_status.is_completed()).then_some(StepActionHint::OpenSystemSettings),
            detail: ln_detail,
        });
    }

    // 8. Dynamic capture conflict warning when macOS iPhone Mirroring / QuickTime holds CoreMediaIO
    if !input.conflict_apps.is_empty() {
        let apps = input.conflict_apps.join("、");
        host_checks.push(DynamicReadinessStep {
            id: "ios_capture_conflict".to_string(),
            title: "关闭占用 USB 画面通道的应用".to_string(),
            why: "iPhone 镜像或 QuickTime Player 正在独占 macOS CoreMediaIO USB 画面通道，可能导致投屏黑屏。".to_string(),
            instructions: format!("请在 Mac 上完全退出 {apps}，然后刷新检测"),
            status: StepStatus::NeedsHuman,
            required: true,
            who_acts: StepActor::Human,
            stage: ReadinessStage::PreInstall,
            action_hint: Some(StepActionHint::CloseConflictingApp),
            detail: Some(format!("检测到冲突应用正在运行：{apps}")),
        });
    }

    // 9. E2E Control Ready (Runner port 8187 + USB CoreMediaIO capture)
    let (e2e_status, e2e_actor, e2e_hint, e2e_detail) = if input.runner_connected {
        (StepStatus::Completed, StepActor::Auto, None, None)
    } else if diag == Some(IosSupervisorDiagnosis::DeviceLocked) {
        (
            StepStatus::NeedsHuman,
            StepActor::Human,
            Some(StepActionHint::UnlockDevice),
            input.supervisor_diagnostic.clone(),
        )
    } else if diag == Some(IosSupervisorDiagnosis::BuildingOrLaunching)
        || input.xcdevice_busy_note.is_some()
        || (is_rebuilding
            && matches!(
                effective_slot.status,
                AccountSlotStatus::SignedIn | AccountSlotStatus::ExpiringSoon
            ))
    {
        (
            StepStatus::InProgress,
            StepActor::Auto,
            None,
            input
                .supervisor_diagnostic
                .clone()
                .or_else(|| input.xcdevice_busy_note.clone()),
        )
    } else if matches!(
        diag,
        Some(
            IosSupervisorDiagnosis::NoAccountsOrSigning
                | IosSupervisorDiagnosis::ProfileMissingDeviceOrExpired
                | IosSupervisorDiagnosis::DeveloperModeDisabled
                | IosSupervisorDiagnosis::UntrustedDeveloperCert
                | IosSupervisorDiagnosis::AutomationModeRequired
        )
    ) {
        (
            StepStatus::NeedsHuman,
            StepActor::Human,
            Some(StepActionHint::RetryCheck),
            input.supervisor_diagnostic.clone(),
        )
    } else if diag == Some(IosSupervisorDiagnosis::OtherFailure) {
        (
            StepStatus::Failed,
            StepActor::Either,
            Some(StepActionHint::RetryCheck),
            input.supervisor_diagnostic.clone(),
        )
    } else if !input.has_capture_toolchain && !input.usb_attached {
        (
            StepStatus::Failed,
            StepActor::Human,
            Some(StepActionHint::ConnectUsbCable),
            Some("未检测到 USB 连接且控制服务未就绪".to_string()),
        )
    } else {
        (
            StepStatus::Unknown,
            StepActor::Either,
            Some(StepActionHint::RetryCheck),
            Some(
                "Apple XCUITest 控制服务（8187 端口）尚未连接，当前仅可只读观察或等待启动"
                    .to_string(),
            ),
        )
    };

    host_checks.push(DynamicReadinessStep {
        id: "e2e_control_verified".to_string(),
        title: "iPhone 实时画面与触控服务就绪".to_string(),
        why: "确认 USB CoreMediaIO 画面采集与 XCUITest 8187 端口控制服务双向打通。".to_string(),
        instructions: "保持 iPhone 亮屏解锁，完成上方签名与权限步骤后系统会自动拉起控制服务"
            .to_string(),
        status: e2e_status,
        required: true,
        who_acts: e2e_actor,
        stage: ReadinessStage::ControlReady,
        action_hint: e2e_hint,
        detail: e2e_detail,
    });

    let host_ids: HashSet<String> = host_checks.iter().map(|s| s.id.clone()).collect();
    let (mobile_app_installed, last_mobile_sync_ms, mobile_checks) =
        build_mobile_checks(Platform::Ios, mobile_sync, &host_ids);

    DeviceReadinessSummary::build(
        input.device_id.clone(),
        input.device_name.clone(),
        Platform::Ios,
        TargetKind::AttachedPhone,
        Some("Apple".to_string()),
        Some("Apple".to_string()),
        input.model_code.clone(),
        os_version,
        input.is_mock,
        is_offline,
        mobile_app_installed,
        last_mobile_sync_ms,
        effective_slot,
        host_checks,
        mobile_checks,
    )
}

/// Live host-side probe input for dynamic HarmonyOS readiness evaluation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HarmonyHostProbeInput {
    pub device_id: String,
    pub device_name: String,
    pub target: String,
    pub is_desktop_2in1: bool,
    pub connection_state: ConnectionState,
    pub raw_hdc_state: Option<String>,
    pub hdc_available: bool,
    pub os_version: Option<String>,
    pub is_mock: bool,
}

/// Evaluates dynamic per-permission HarmonyOS (Phone & 2-in-1 Desktop) readiness.
pub fn evaluate_harmonyos_dynamic_readiness(
    input: &HarmonyHostProbeInput,
    mobile_sync: Option<&MobileReadinessReport>,
) -> DeviceReadinessSummary {
    let platform = if input.is_desktop_2in1 {
        Platform::HarmonyOsDesktop
    } else {
        Platform::HarmonyOs
    };
    let is_offline = matches!(
        input.connection_state,
        ConnectionState::Offline | ConnectionState::Unavailable
    );
    let usb_seen = matches!(
        input.connection_state,
        ConnectionState::Ready | ConnectionState::Unauthorized
    );

    let mut host_checks = Vec::new();

    host_checks.push(DynamicReadinessStep {
        id: "usb_connected".to_string(),
        title: "USB / HDC 物理连接已识别".to_string(),
        why: "未通过 USB 连接电脑或未安装 hdc 工具时，无法发现鸿蒙设备。".to_string(),
        instructions: "使用数据线连接鸿蒙设备并确保本机已安装 HarmonyOS SDK `hdc` 工具".to_string(),
        status: if !input.hdc_available {
            StepStatus::Failed
        } else if usb_seen {
            StepStatus::Completed
        } else {
            StepStatus::NeedsHuman
        },
        required: true,
        who_acts: if input.hdc_available && usb_seen {
            StepActor::Auto
        } else {
            StepActor::Human
        },
        stage: ReadinessStage::PreInstall,
        action_hint: (!usb_seen || !input.hdc_available).then_some(StepActionHint::ConnectUsbCable),
        detail: if !input.hdc_available {
            Some("未在主机检测到 hdc 工具".to_string())
        } else if usb_seen {
            None
        } else {
            Some(format!(
                "当前 HDC 连接状态：{}",
                input.raw_hdc_state.as_deref().unwrap_or("offline")
            ))
        },
    });

    let mobile_dev = mobile_check_by_id(mobile_sync, "harmony_developer_mode");
    let (dev_status, dev_detail) = if input.connection_state == ConnectionState::Ready {
        (StepStatus::Completed, None)
    } else if let Some(mc) = mobile_dev {
        (mc.status, mc.detail.clone())
    } else {
        (
            StepStatus::NeedsHuman,
            Some("请确认已在鸿蒙设备开启「开发者模式」".to_string()),
        )
    };
    host_checks.push(DynamicReadinessStep {
        id: "harmony_developer_mode".to_string(),
        title: "开启 HarmonyOS「开发者模式」".to_string(),
        why: "未开启开发者模式时，无法启用 USB / HDC 调试接口。".to_string(),
        instructions:
            "HarmonyOS：设置 → 关于手机 → 连续点击「版本号」7次开启开发者模式并按提示重启"
                .to_string(),
        status: dev_status,
        required: true,
        who_acts: if dev_status.is_completed() {
            StepActor::Auto
        } else {
            StepActor::Human
        },
        stage: ReadinessStage::PreInstall,
        action_hint: (!dev_status.is_completed()).then_some(StepActionHint::EnableDeveloperMode),
        detail: dev_detail,
    });

    let (hdc_status, hdc_detail) = match input.connection_state {
        ConnectionState::Ready => (StepStatus::Completed, None),
        ConnectionState::Unauthorized => (
            StepStatus::NeedsHuman,
            Some("等待鸿蒙设备屏幕确认「允许 USB 调试」授权弹窗".to_string()),
        ),
        _ => (
            StepStatus::Unknown,
            Some("等待 USB 连接后验证 HDC 调试授权".to_string()),
        ),
    };
    host_checks.push(DynamicReadinessStep {
        id: "harmony_usb_hdc_debugging".to_string(),
        title: "开启「USB 调试（HDC）」并允许此电脑".to_string(),
        why: "未开启 USB 调试或未勾选始终允许时，电脑端 hdc 无法截图或注入触控事件。".to_string(),
        instructions: "HarmonyOS：设置 → 系统和更新 → 开发人员选项 → 开启「USB 调试」，连线后勾选「始终允许此计算机调试」".to_string(),
        status: hdc_status,
        required: true,
        who_acts: if hdc_status.is_completed() {
            StepActor::Auto
        } else {
            StepActor::Human
        },
        stage: ReadinessStage::PreInstall,
        action_hint: (!hdc_status.is_completed()).then_some(StepActionHint::OpenSystemSettings),
        detail: hdc_detail,
    });

    let e2e_status = if input.hdc_available && input.connection_state == ConnectionState::Ready {
        StepStatus::Completed
    } else if !input.hdc_available {
        StepStatus::Failed
    } else {
        StepStatus::Unknown
    };
    host_checks.push(DynamicReadinessStep {
        id: "e2e_control_verified".to_string(),
        title: "HarmonyOS 投屏与控制通道就绪".to_string(),
        why: "确认 hdc snapshot_display 与 uitest uiInput 通道可正常响应。".to_string(),
        instructions: "保持 USB 连接稳定与设备解锁即可开始实时控制".to_string(),
        status: e2e_status,
        required: true,
        who_acts: if e2e_status.is_completed() {
            StepActor::Auto
        } else {
            StepActor::Either
        },
        stage: ReadinessStage::ControlReady,
        action_hint: (!e2e_status.is_completed()).then_some(StepActionHint::RetryCheck),
        detail: (!e2e_status.is_completed()).then(|| "等待 HDC 连接授权就绪".to_string()),
    });

    let host_ids: HashSet<String> = host_checks.iter().map(|s| s.id.clone()).collect();
    let (mobile_app_installed, last_mobile_sync_ms, mobile_checks) =
        build_mobile_checks(platform, mobile_sync, &host_ids);

    DeviceReadinessSummary::build(
        input.device_id.clone(),
        input.device_name.clone(),
        platform,
        TargetKind::AttachedPhone,
        Some("Huawei".to_string()),
        Some("Huawei".to_string()),
        Some(if input.is_desktop_2in1 {
            "HarmonyOS 2-in-1".to_string()
        } else {
            "HarmonyOS".to_string()
        }),
        input
            .os_version
            .clone()
            .or_else(|| mobile_sync.and_then(|m| m.os_version.clone())),
        input.is_mock,
        is_offline,
        mobile_app_installed,
        last_mobile_sync_ms,
        DeviceAccountSlot::not_required(format!("harmony:{}", input.target)),
        host_checks,
        mobile_checks,
    )
}

/// Live host-side probe input for local Desktop (macOS / Linux / Windows) readiness evaluation.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopHostProbeInput {
    pub device_id: String,
    pub device_name: String,
    pub platform: Platform,
    pub connection_state: ConnectionState,
    pub accessibility_trusted: Option<bool>,
    pub screen_recording_granted: Option<bool>,
    pub detail: Option<String>,
    pub is_mock: bool,
}

/// Evaluates dynamic per-permission Desktop host readiness (macOS TCC / Linux X11-Wayland / Windows).
pub fn evaluate_desktop_dynamic_readiness(input: &DesktopHostProbeInput) -> DeviceReadinessSummary {
    let is_offline = matches!(input.connection_state, ConnectionState::Offline);
    let mut host_checks = Vec::new();

    match input.platform {
        Platform::Macos => {
            let (ax_status, ax_detail) = match input.accessibility_trusted {
                Some(true) => (StepStatus::Completed, None),
                Some(false) => (
                    StepStatus::NeedsHuman,
                    Some("macOS Accessibility TCC 未授权（AXIsProcessTrusted=false）".to_string()),
                ),
                None => (
                    StepStatus::Unknown,
                    Some("未能检测 macOS 辅助功能 TCC 状态".to_string()),
                ),
            };
            host_checks.push(DynamicReadinessStep {
                id: "desktop_macos_accessibility".to_string(),
                title: "开启 macOS「辅助功能」权限".to_string(),
                why: "未授权辅助功能（Accessibility TCC）时，mgo 无法向本机桌面窗口注入点击或键盘事件。".to_string(),
                instructions: "macOS：系统设置 → 隐私与安全性 → 辅助功能 → 勾选并启用 mgo".to_string(),
                status: ax_status,
                required: true,
                who_acts: if ax_status.is_completed() {
                    StepActor::Auto
                } else {
                    StepActor::Human
                },
                stage: ReadinessStage::PreInstall,
                action_hint: (!ax_status.is_completed())
                    .then_some(StepActionHint::OpenSystemSettings),
                detail: ax_detail,
            });

            let (sr_status, sr_detail) = match input.screen_recording_granted {
                Some(true) => (StepStatus::Completed, None),
                Some(false) => (
                    StepStatus::NeedsHuman,
                    Some(
                        "macOS Screen Recording TCC 未授权（CGPreflightScreenCaptureAccess=false）"
                            .to_string(),
                    ),
                ),
                None => (
                    StepStatus::Unknown,
                    Some("未能检测 macOS 屏幕录制 TCC 状态".to_string()),
                ),
            };
            host_checks.push(DynamicReadinessStep {
                id: "desktop_macos_screen_recording".to_string(),
                title: "开启 macOS「屏幕录制」权限".to_string(),
                why: "未授权屏幕录制（Screen Recording TCC）时，mgo 无法捕获本机桌面画面与验证操作结果。".to_string(),
                instructions: "macOS：系统设置 → 隐私与安全性 → 录屏与系统录音 → 勾选并启用 mgo（授权后需重启 mgo 生效）".to_string(),
                status: sr_status,
                required: true,
                who_acts: if sr_status.is_completed() {
                    StepActor::Auto
                } else {
                    StepActor::Human
                },
                stage: ReadinessStage::PreInstall,
                action_hint: (!sr_status.is_completed())
                    .then_some(StepActionHint::OpenSystemSettings),
                detail: sr_detail,
            });

            let e2e_ready = ax_status.is_completed()
                && sr_status.is_completed()
                && input.connection_state == ConnectionState::Ready;
            let (e2e_status, e2e_detail) = if e2e_ready {
                (StepStatus::Completed, None)
            } else if !ax_status.is_completed() || !sr_status.is_completed() {
                (
                    StepStatus::NeedsHuman,
                    Some("请先完成上方 macOS 系统隐私权限授权".to_string()),
                )
            } else {
                (
                    StepStatus::Failed,
                    input.detail.clone().or_else(|| {
                        Some("macOS 桌面会话当前不可用（请确保运行在图形 Aqua 会话内）".to_string())
                    }),
                )
            };
            host_checks.push(DynamicReadinessStep {
                id: "e2e_control_verified".to_string(),
                title: "macOS 本机桌面观察与控制就绪".to_string(),
                why: "确认本机图形会话与双项 TCC 权限均已就绪。".to_string(),
                instructions: "完成辅助功能与屏幕录制授权并在 macOS 图形桌面会话运行 mgo"
                    .to_string(),
                status: e2e_status,
                required: true,
                who_acts: if e2e_status.is_completed() {
                    StepActor::Auto
                } else {
                    StepActor::Human
                },
                stage: ReadinessStage::ControlReady,
                action_hint: (!e2e_status.is_completed())
                    .then_some(StepActionHint::OpenSystemSettings),
                detail: e2e_detail,
            });
        }
        Platform::Linux => {
            let ready = input.connection_state == ConnectionState::Ready;
            host_checks.push(DynamicReadinessStep {
                id: "desktop_linux_display_session".to_string(),
                title: "Linux 桌面显示会话与 Portal 权限".to_string(),
                why: "未运行在 X11 会话或未授权 Wayland xdg-desktop-portal RemoteDesktop 时无法控制桌面。".to_string(),
                instructions: "Linux：在 X11 会话运行（设置 DISPLAY）或在 Wayland 会话授权 xdg-desktop-portal RemoteDesktop".to_string(),
                status: if ready {
                    StepStatus::Completed
                } else {
                    StepStatus::NeedsHuman
                },
                required: true,
                who_acts: if ready {
                    StepActor::Auto
                } else {
                    StepActor::Human
                },
                stage: ReadinessStage::PreInstall,
                action_hint: (!ready).then_some(StepActionHint::OpenSystemSettings),
                detail: (!ready).then(|| {
                    input
                        .detail
                        .clone()
                        .unwrap_or_else(|| "Linux 桌面图形会话未就绪".to_string())
                }),
            });
            host_checks.push(DynamicReadinessStep {
                id: "e2e_control_verified".to_string(),
                title: "Linux 本机桌面观察与控制就绪".to_string(),
                why: "确认本机桌面采集与输入注入通道可用。".to_string(),
                instructions: "保持 X11 / Wayland 图形桌面会话活跃即可".to_string(),
                status: if ready {
                    StepStatus::Completed
                } else {
                    StepStatus::Unknown
                },
                required: true,
                who_acts: if ready {
                    StepActor::Auto
                } else {
                    StepActor::Either
                },
                stage: ReadinessStage::ControlReady,
                action_hint: (!ready).then_some(StepActionHint::RetryCheck),
                detail: (!ready).then(|| "等待 Linux 桌面显示会话就绪".to_string()),
            });
        }
        Platform::Windows => {
            let ready = input.connection_state == ConnectionState::Ready;
            host_checks.push(DynamicReadinessStep {
                id: "desktop_windows_session".to_string(),
                title: "Windows 交互式桌面会话权限".to_string(),
                why: "锁屏、UAC 安全桌面或非交互会话会阻止 Windows 画面采集与输入注入。"
                    .to_string(),
                instructions:
                    "Windows：请在已解锁的交互式桌面会话中运行 mgo，并关闭 UAC 安全桌面弹窗"
                        .to_string(),
                status: if ready {
                    StepStatus::Completed
                } else {
                    StepStatus::NeedsHuman
                },
                required: true,
                who_acts: if ready {
                    StepActor::Auto
                } else {
                    StepActor::Human
                },
                stage: ReadinessStage::PreInstall,
                action_hint: (!ready).then_some(StepActionHint::UnlockDevice),
                detail: (!ready).then(|| {
                    input
                        .detail
                        .clone()
                        .unwrap_or_else(|| "Windows 桌面会话未就绪".to_string())
                }),
            });
            host_checks.push(DynamicReadinessStep {
                id: "e2e_control_verified".to_string(),
                title: "Windows 本机桌面观察与控制就绪".to_string(),
                why: "确认本机 GDI/DXGI 画面采集与 SendInput 控制通道可用。".to_string(),
                instructions: "保持交互式 Windows 桌面已解锁".to_string(),
                status: if ready {
                    StepStatus::Completed
                } else {
                    StepStatus::Unknown
                },
                required: true,
                who_acts: if ready {
                    StepActor::Auto
                } else {
                    StepActor::Either
                },
                stage: ReadinessStage::ControlReady,
                action_hint: (!ready).then_some(StepActionHint::RetryCheck),
                detail: (!ready).then(|| "等待 Windows 交互式桌面就绪".to_string()),
            });
        }
        _ => {
            let ready = input.connection_state == ConnectionState::Ready;
            host_checks.push(DynamicReadinessStep {
                id: "e2e_control_verified".to_string(),
                title: "本机控制通道就绪".to_string(),
                why: "确认设备观察与控制通道已打通。".to_string(),
                instructions: "检查设备连接状态后重试".to_string(),
                status: if ready {
                    StepStatus::Completed
                } else {
                    StepStatus::Unknown
                },
                required: true,
                who_acts: if ready {
                    StepActor::Auto
                } else {
                    StepActor::Either
                },
                stage: ReadinessStage::ControlReady,
                action_hint: (!ready).then_some(StepActionHint::RetryCheck),
                detail: input.detail.clone(),
            });
        }
    }

    let manufacturer = match input.platform {
        Platform::Macos => Some("Apple".to_string()),
        Platform::Windows => Some("Microsoft".to_string()),
        Platform::Linux => Some("Linux".to_string()),
        _ => None,
    };

    DeviceReadinessSummary::build(
        input.device_id.clone(),
        input.device_name.clone(),
        input.platform,
        TargetKind::LocalDesktop,
        manufacturer,
        None,
        None,
        None,
        input.is_mock,
        is_offline,
        false,
        None,
        DeviceAccountSlot::not_required(input.device_id.clone()),
        host_checks,
        Vec::new(),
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

    #[test]
    fn dynamic_steps_vary_honestly_by_brand_os_and_ios_version() {
        // 1. OPPO Android (ColorOS): includes dynamic `android_oem_security_input` for 禁止权限监控
        let oppo = evaluate_android_dynamic_readiness(
            &AndroidHostProbeInput {
                device_id: "android:OPPO01".into(),
                device_name: "OPPO Find X8".into(),
                serial: "OPPO01".into(),
                connection_state: ConnectionState::Ready,
                raw_adb_state: Some("device".into()),
                manufacturer: Some("OPPO".into()),
                brand: Some("OPPO".into()),
                model: Some("PKB110".into()),
                os_version: Some("15".into()),
                has_scrcpy_server: true,
                inject_events_denied: false,
                awake: Some(true),
                control_verified: false,
                is_mock: false,
            },
            None,
        );
        // 2. Xiaomi Android (HyperOS): includes dynamic `android_oem_security_input` for USB 调试（安全设置）
        let xiaomi = evaluate_android_dynamic_readiness(
            &AndroidHostProbeInput {
                device_id: "android:MI01".into(),
                device_name: "Xiaomi 15".into(),
                serial: "MI01".into(),
                connection_state: ConnectionState::Ready,
                raw_adb_state: Some("device".into()),
                manufacturer: Some("Xiaomi".into()),
                brand: Some("Redmi".into()),
                model: Some("24129PN74C".into()),
                os_version: Some("15".into()),
                has_scrcpy_server: true,
                inject_events_denied: true,
                awake: Some(false),
                control_verified: false,
                is_mock: false,
            },
            None,
        );
        // 3. Standard AOSP/Pixel Android: does NOT emit OEM security switch (fewer host steps!)
        let pixel = evaluate_android_dynamic_readiness(
            &AndroidHostProbeInput {
                device_id: "android:PIX01".into(),
                device_name: "Pixel 9".into(),
                serial: "PIX01".into(),
                connection_state: ConnectionState::Ready,
                raw_adb_state: Some("device".into()),
                manufacturer: Some("Google".into()),
                brand: Some("google".into()),
                model: Some("Pixel 9".into()),
                os_version: Some("15".into()),
                has_scrcpy_server: true,
                inject_events_denied: false,
                awake: Some(true),
                control_verified: true,
                is_mock: false,
            },
            None,
        );
        // 4. iOS 16 iPhone 8 Plus (no iOS 17+ UI Automation / Local Network step)
        let ios16 = evaluate_ios_dynamic_readiness(
            &IosHostProbeInput {
                device_id: "ios:40charlegacyudid000000000000000000000001".into(),
                device_name: "iPhone 8 Plus".into(),
                udid: "40charlegacyudid000000000000000000000001".into(),
                model_code: Some("iPhone10,2".into()),
                os_version: Some("16.7.10".into()),
                usb_attached: true,
                available: true,
                has_capture_toolchain: true,
                runner_connected: false,
                supervisor_diagnostic: Some("Xcode code signing/provisioning failed".into()),
                xcdevice_busy_note: None,
                conflict_apps: vec![],
                is_mock: false,
            },
            None,
            None,
        );
        // 5. iOS 18 iPhone 12 Pro (adds iOS 17+/18+ `ios_ui_automation` + `ios_local_network`)
        let ios18 = evaluate_ios_dynamic_readiness(
            &IosHostProbeInput {
                device_id: "ios:00008101-001234567890001E".into(),
                device_name: "iPhone 12 Pro".into(),
                udid: "00008101-001234567890001E".into(),
                model_code: Some("iPhone13,3".into()),
                os_version: Some("18.3.1".into()),
                usb_attached: true,
                available: true,
                has_capture_toolchain: true,
                runner_connected: false,
                supervisor_diagnostic: Some("Unlock iPhone and approve Automation Mode".into()),
                xcdevice_busy_note: None,
                conflict_apps: vec!["iPhone Mirroring".into()],
                is_mock: false,
            },
            None,
            None,
        );
        // 6. HarmonyOS
        let harmony = evaluate_harmonyos_dynamic_readiness(
            &HarmonyHostProbeInput {
                device_id: "harmony:HM01".into(),
                device_name: "HarmonyOS (HM01)".into(),
                target: "HM01".into(),
                is_desktop_2in1: false,
                connection_state: ConnectionState::Unauthorized,
                raw_hdc_state: Some("Unauthorized".into()),
                hdc_available: true,
                os_version: Some("5.0".into()),
                is_mock: false,
            },
            None,
        );
        // 7. macOS Desktop
        let macos = evaluate_desktop_dynamic_readiness(&DesktopHostProbeInput {
            device_id: "desktop:macos-local".into(),
            device_name: "MacBook Pro".into(),
            platform: Platform::Macos,
            connection_state: ConnectionState::Ready,
            accessibility_trusted: true.into(),
            screen_recording_granted: false.into(),
            detail: None,
            is_mock: false,
        });

        // Brand-exact instructions and dynamic step counts
        let oppo_oem = oppo
            .host_checks
            .iter()
            .find(|s| s.id == "android_oem_security_input")
            .expect("OPPO must have OEM step");
        assert!(oppo_oem.title.contains("禁止权限监控"));
        assert!(oppo_oem.instructions.contains("ColorOS"));
        assert_eq!(oppo_oem.status, StepStatus::Unknown);
        assert!(!oppo.all_ready, "Unknown OEM step must NEVER fake green");

        let xiaomi_oem = xiaomi
            .host_checks
            .iter()
            .find(|s| s.id == "android_oem_security_input")
            .expect("Xiaomi must have OEM step");
        assert!(xiaomi_oem.title.contains("USB 调试（安全设置）"));
        assert!(xiaomi_oem.instructions.contains("HyperOS"));
        assert_eq!(xiaomi_oem.status, StepStatus::NeedsHuman);
        assert!(
            xiaomi
                .host_checks
                .iter()
                .any(|s| s.id == "android_screen_awake"),
            "asleep Android emits dynamic wake step"
        );
        assert_eq!(xiaomi.host_checks.len(), 5);
        assert_eq!(oppo.host_checks.len(), 4);

        // Pixel (Standard Android) has NO OEM security step -> 3 host steps, immediately ready
        assert_eq!(pixel.host_checks.len(), 3);
        assert!(
            !pixel
                .host_checks
                .iter()
                .any(|s| s.id == "android_oem_security_input")
        );
        assert!(pixel.all_ready);
        assert_eq!(pixel.overall_status, OverallReadinessStatus::Ready);

        // iOS 16 vs iOS 18 have genuinely different step lists & counts
        assert_eq!(ios16.host_checks.len(), 6);
        assert!(
            !ios16
                .host_checks
                .iter()
                .any(|s| s.id == "ios_ui_automation")
        );
        assert!(ios16.account_slot.required);

        assert_eq!(ios18.host_checks.len(), 9); // +ios_ui_automation +ios_local_network +ios_capture_conflict
        assert!(
            ios18
                .host_checks
                .iter()
                .any(|s| s.id == "ios_ui_automation")
        );
        assert!(
            ios18
                .host_checks
                .iter()
                .any(|s| s.id == "ios_local_network")
        );
        assert!(
            ios18
                .host_checks
                .iter()
                .any(|s| s.id == "ios_capture_conflict")
        );
        let ios18_uia = ios18
            .host_checks
            .iter()
            .find(|s| s.id == "ios_ui_automation")
            .unwrap();
        assert_eq!(ios18_uia.status, StepStatus::NeedsHuman);
        assert_eq!(
            ios18_uia.action_hint,
            Some(StepActionHint::EnableUiAutomation)
        );

        // HarmonyOS has 4 host steps & non-required account slot
        assert_eq!(harmony.host_checks.len(), 4);
        assert!(!harmony.account_slot.required);
        assert!(!harmony.all_ready);

        // macOS Desktop has 3 host steps (Accessibility + Screen Recording + E2E), zero mobile checks
        assert_eq!(macos.host_checks.len(), 3);
        assert!(macos.mobile_checks.is_empty());
        assert!(!macos.all_ready);
        assert_eq!(
            macos
                .next_actionable_step
                .as_ref()
                .map(|s| s.step_id.as_str()),
            Some("desktop_macos_screen_recording")
        );
        assert_eq!(macos.who_acts, Some(StepActor::Human));
    }

    #[test]
    fn strict_no_fake_green_invariant_for_all_non_completed_statuses() {
        for bad_status in [
            StepStatus::Unknown,
            StepStatus::NeedsHuman,
            StepStatus::Failed,
            StepStatus::InProgress,
        ] {
            let summary = DeviceReadinessSummary::build(
                "test:dev",
                "Test Device",
                Platform::Android,
                TargetKind::AttachedPhone,
                None,
                None,
                None,
                None,
                false,
                false,
                false,
                None,
                DeviceAccountSlot::not_required("test:dev"),
                vec![
                    DynamicReadinessStep {
                        id: "step_ok".into(),
                        title: "OK".into(),
                        why: "ok".into(),
                        instructions: "ok".into(),
                        status: StepStatus::Completed,
                        required: true,
                        who_acts: StepActor::Auto,
                        stage: ReadinessStage::PreInstall,
                        action_hint: None,
                        detail: None,
                    },
                    DynamicReadinessStep {
                        id: "step_pending".into(),
                        title: "Pending".into(),
                        why: "pending".into(),
                        instructions: "fix".into(),
                        status: bad_status,
                        required: true,
                        who_acts: StepActor::Human,
                        stage: ReadinessStage::ControlReady,
                        action_hint: Some(StepActionHint::RetryCheck),
                        detail: None,
                    },
                ],
                vec![],
            );
            assert!(
                !summary.all_ready,
                "status {bad_status:?} must NEVER produce all_ready=true"
            );
            assert_ne!(
                summary.overall_status,
                OverallReadinessStatus::Ready,
                "status {bad_status:?} must NEVER produce Ready"
            );
            assert_eq!(
                summary
                    .next_actionable_step
                    .as_ref()
                    .map(|s| s.step_id.as_str()),
                Some("step_pending")
            );
            if bad_status == StepStatus::InProgress {
                assert_eq!(summary.overall_status, OverallReadinessStatus::InProgress);
            } else {
                assert_eq!(
                    summary.overall_status,
                    OverallReadinessStatus::NeedsAttention { count: 1 }
                );
            }
        }

        // Empty required steps also fail closed
        let empty = DeviceReadinessSummary::build(
            "test:empty",
            "Empty",
            Platform::Android,
            TargetKind::AttachedPhone,
            None,
            None,
            None,
            None,
            false,
            false,
            false,
            None,
            DeviceAccountSlot::not_required("test:empty"),
            vec![],
            vec![],
        );
        assert!(!empty.all_ready);
        assert_ne!(empty.overall_status, OverallReadinessStatus::Ready);
    }

    #[test]
    fn multi_iphone_per_udid_account_slot_isolation() {
        let slot_a = DeviceAccountSlot::for_ios(
            "UDID-IPHONE-A",
            Some("a@example.com".into()),
            Some("TEAMA12345".into()),
            Some(1_900_000_000_000),
            AccountSlotStatus::SignedIn,
        );
        let slot_b = DeviceAccountSlot::for_ios(
            "UDID-IPHONE-B",
            Some("b@example.com".into()),
            Some("TEAMB67890".into()),
            Some(1_700_000_000_000),
            AccountSlotStatus::Expired,
        );

        assert_eq!(slot_a.isolation_key, "ios:UDID-IPHONE-A");
        assert_eq!(slot_b.isolation_key, "ios:UDID-IPHONE-B");
        assert_ne!(slot_a.isolation_key, slot_b.isolation_key);

        let dev_a = evaluate_ios_dynamic_readiness(
            &IosHostProbeInput {
                device_id: "ios:UDID-IPHONE-A".into(),
                device_name: "iPhone A".into(),
                udid: "UDID-IPHONE-A".into(),
                model_code: Some("iPhone13,3".into()),
                os_version: Some("18.3".into()),
                usb_attached: true,
                available: true,
                has_capture_toolchain: true,
                runner_connected: true,
                supervisor_diagnostic: None,
                xcdevice_busy_note: None,
                conflict_apps: vec![],
                is_mock: false,
            },
            Some(&slot_a),
            None,
        );
        let dev_b = evaluate_ios_dynamic_readiness(
            &IosHostProbeInput {
                device_id: "ios:UDID-IPHONE-B".into(),
                device_name: "iPhone B".into(),
                udid: "UDID-IPHONE-B".into(),
                model_code: Some("iPhone10,2".into()),
                os_version: Some("16.7.10".into()),
                usb_attached: true,
                available: true,
                has_capture_toolchain: true,
                runner_connected: false,
                supervisor_diagnostic: None,
                xcdevice_busy_note: None,
                conflict_apps: vec![],
                is_mock: false,
            },
            Some(&slot_b),
            None,
        );

        assert!(dev_a.all_ready);
        assert_eq!(
            dev_a.account_slot.bound_account_label.as_deref(),
            Some("a@example.com")
        );
        assert!(!dev_b.all_ready);
        assert_eq!(
            dev_b.account_slot.bound_account_label.as_deref(),
            Some("b@example.com")
        );
        let b_sign = dev_b
            .host_checks
            .iter()
            .find(|s| s.id == "ios_apple_id_signing")
            .unwrap();
        assert_eq!(b_sign.status, StepStatus::NeedsHuman);
        assert_eq!(b_sign.action_hint, Some(StepActionHint::SignInAppleId));
    }

    #[test]
    fn ios_supervisor_diagnostic_classification_is_accurate() {
        assert_eq!(
            classify_ios_supervisor_diagnostic(
                "error: No Accounts: Add a new account in Accounts settings"
            ),
            IosSupervisorDiagnosis::NoAccountsOrSigning
        );
        assert_eq!(
            classify_ios_supervisor_diagnostic(
                "Cached iOS XCUITest runner bundle is stale, expired, or missing this iPhone's provisioning profile; rebuilding once"
            ),
            IosSupervisorDiagnosis::ProfileMissingDeviceOrExpired
        );
        assert_eq!(
            classify_ios_supervisor_diagnostic(
                "Unlock iPhone and approve Automation Mode (请在 iPhone 屏幕上确认自动化模式)"
            ),
            IosSupervisorDiagnosis::AutomationModeRequired
        );
        assert_eq!(
            classify_ios_supervisor_diagnostic(
                "Enable Developer Mode on iPhone (Settings -> Privacy & Security -> Developer Mode)"
            ),
            IosSupervisorDiagnosis::DeveloperModeDisabled
        );
        assert_eq!(
            classify_ios_supervisor_diagnostic(
                "Trust developer certificate on iPhone (Settings -> General -> VPN & Device Management)"
            ),
            IosSupervisorDiagnosis::UntrustedDeveloperCert
        );
        assert_eq!(
            classify_ios_supervisor_diagnostic(
                "Unlock iPhone screen so the XCUITest control runner can start"
            ),
            IosSupervisorDiagnosis::DeviceLocked
        );
        assert_eq!(
            classify_ios_supervisor_diagnostic(
                "launching Apple XCUITest control runner on port 8187"
            ),
            IosSupervisorDiagnosis::BuildingOrLaunching
        );
    }

    #[test]
    fn mobile_sync_merges_green_lights_without_overriding_host_denials() {
        let sync = MobileReadinessReport {
            device_id: "android:OPPO01".into(),
            platform: Platform::Android,
            app_version: Some("0.2.0".into()),
            os_version: Some("14".into()),
            manufacturer: Some("OPPO".into()),
            brand: Some("OPPO".into()),
            model: Some("PDYM20".into()),
            reported_at_ms: 1_750_000_000_000,
            checks: vec![
                MobileCheckItem {
                    id: "android_oem_security_input".into(),
                    title: "禁止权限监控".into(),
                    status: StepStatus::Completed,
                    required: true,
                    detail: None,
                },
                MobileCheckItem {
                    id: "mobile_accessibility".into(),
                    title: "mgo 本机无障碍服务".into(),
                    status: StepStatus::Completed,
                    required: false,
                    detail: None,
                },
            ],
        };
        assert!(sync.validate().is_ok());

        // When host has NO denial, mobile Completed turns Unknown OEM step into Completed -> Ready!
        let merged_ok = evaluate_android_dynamic_readiness(
            &AndroidHostProbeInput {
                device_id: "android:OPPO01".into(),
                device_name: "OPPO PDYM20".into(),
                serial: "OPPO01".into(),
                connection_state: ConnectionState::Ready,
                raw_adb_state: Some("device".into()),
                manufacturer: Some("OPPO".into()),
                brand: Some("OPPO".into()),
                model: Some("PDYM20".into()),
                os_version: Some("14".into()),
                has_scrcpy_server: true,
                inject_events_denied: false,
                awake: Some(true),
                control_verified: false,
                is_mock: false,
            },
            Some(&sync),
        );
        assert!(merged_ok.mobile_app_installed);
        assert_eq!(merged_ok.last_mobile_sync_ms, Some(1_750_000_000_000));
        assert!(merged_ok.all_ready);
        assert!(
            merged_ok
                .mobile_checks
                .iter()
                .any(|s| s.id == "mobile_accessibility" && s.status == StepStatus::Completed)
        );

        // When host observes live INJECT_EVENTS denial, stale mobile green MUST NOT override host failure!
        let host_denied = evaluate_android_dynamic_readiness(
            &AndroidHostProbeInput {
                device_id: "android:OPPO01".into(),
                device_name: "OPPO PDYM20".into(),
                serial: "OPPO01".into(),
                connection_state: ConnectionState::Ready,
                raw_adb_state: Some("device".into()),
                manufacturer: Some("OPPO".into()),
                brand: Some("OPPO".into()),
                model: Some("PDYM20".into()),
                os_version: Some("14".into()),
                has_scrcpy_server: true,
                inject_events_denied: true,
                awake: Some(true),
                control_verified: false,
                is_mock: false,
            },
            Some(&sync),
        );
        assert!(!host_denied.all_ready);
        let oem = host_denied
            .host_checks
            .iter()
            .find(|s| s.id == "android_oem_security_input")
            .unwrap();
        assert_eq!(oem.status, StepStatus::NeedsHuman);
    }

    #[test]
    fn account_binding_rejects_secret_fields_and_mobile_sync_validates_bounds() {
        // Metadata-only AccountBindingRequest strictly forbids password/token fields
        let bad_secret = r#"{"bound_account_label":"a@example.com","password":"secret"}"#;
        assert!(serde_json::from_str::<AccountBindingRequest>(bad_secret).is_err());

        let bad_token = r#"{"bound_account_label":"a@example.com","token":"abc123"}"#;
        assert!(serde_json::from_str::<AccountBindingRequest>(bad_token).is_err());

        // Path traversal / invalid device_id rejected
        assert!(validate_readiness_device_id("../etc/passwd").is_err());
        assert!(validate_readiness_device_id("").is_err());
        assert!(validate_readiness_device_id("ios:00008101-001234567890001E").is_ok());

        // Oversized checks list rejected
        let too_many = MobileReadinessReport {
            device_id: "android:S1".into(),
            platform: Platform::Android,
            app_version: None,
            os_version: None,
            manufacturer: None,
            brand: None,
            model: None,
            reported_at_ms: 0,
            checks: (0..=MAX_MOBILE_SYNC_CHECKS)
                .map(|i| MobileCheckItem {
                    id: format!("check_{i}"),
                    title: format!("Check {i}"),
                    status: StepStatus::Completed,
                    required: false,
                    detail: None,
                })
                .collect(),
        };
        assert!(too_many.validate().is_err());
    }

    #[test]
    fn account_slot_expiry_enforces_expired_and_expiring_soon_against_now_ms() {
        let base_now: u64 = 1_800_000_000_000;
        let probe = IosHostProbeInput {
            device_id: "ios:UDID-EXPIRY-TEST".into(),
            device_name: "iPhone 12 Pro".into(),
            udid: "UDID-EXPIRY-TEST".into(),
            model_code: Some("iPhone13,3".into()),
            os_version: Some("18.3".into()),
            usb_attached: true,
            available: true,
            has_capture_toolchain: true,
            runner_connected: true,
            supervisor_diagnostic: None,
            xcdevice_busy_note: None,
            conflict_apps: vec![],
            is_mock: false,
        };

        // 1. >48h remaining -> stays SignedIn and Ready
        let fresh_slot = DeviceAccountSlot::for_ios(
            "UDID-EXPIRY-TEST",
            Some("fresh@example.com".into()),
            Some("TEAM123456".into()),
            Some(base_now + ACCOUNT_SLOT_EXPIRING_SOON_WINDOW_MS + 3_600_000),
            AccountSlotStatus::SignedIn,
        );
        let fresh = evaluate_ios_dynamic_readiness_at(&probe, Some(&fresh_slot), None, base_now);
        assert_eq!(fresh.account_slot.status, AccountSlotStatus::SignedIn);
        assert!(fresh.all_ready);

        // 2. <=48h remaining (e.g. 24h) -> dynamically becomes ExpiringSoon with renewal hint
        let soon_slot = DeviceAccountSlot::for_ios(
            "UDID-EXPIRY-TEST",
            Some("soon@example.com".into()),
            Some("TEAM123456".into()),
            Some(base_now + 24 * 3_600 * 1_000),
            AccountSlotStatus::SignedIn,
        );
        let soon = evaluate_ios_dynamic_readiness_at(&probe, Some(&soon_slot), None, base_now);
        assert_eq!(soon.account_slot.status, AccountSlotStatus::ExpiringSoon);
        let soon_step = soon
            .host_checks
            .iter()
            .find(|s| s.id == "ios_apple_id_signing")
            .unwrap();
        assert_eq!(soon_step.status, StepStatus::Completed);
        assert!(
            soon_step
                .detail
                .as_deref()
                .is_some_and(|d| d.contains("24") && d.contains("续签"))
        );

        // 3. now_ms >= expires_at_ms -> MUST flip to Expired + NeedsHuman (NEVER green, even if runner_connected!)
        let expired_slot = DeviceAccountSlot::for_ios(
            "UDID-EXPIRY-TEST",
            Some("expired@example.com".into()),
            Some("TEAM123456".into()),
            Some(base_now),
            AccountSlotStatus::SignedIn,
        );
        let expired =
            evaluate_ios_dynamic_readiness_at(&probe, Some(&expired_slot), None, base_now);
        assert_eq!(expired.account_slot.status, AccountSlotStatus::Expired);
        assert!(
            !expired.all_ready,
            "Expired account slot must NEVER be Ready"
        );
        let exp_step = expired
            .host_checks
            .iter()
            .find(|s| s.id == "ios_apple_id_signing")
            .unwrap();
        assert_eq!(exp_step.status, StepStatus::NeedsHuman);
        assert_eq!(exp_step.action_hint, Some(StepActionHint::SignInAppleId));
    }

    #[test]
    fn ios_rebuilding_supervisor_state_aligns_cleanly_to_in_progress() {
        let base_now: u64 = 1_800_000_000_000;
        let slot = DeviceAccountSlot::for_ios(
            "UDID-REBUILD-TEST",
            Some("builder@example.com".into()),
            Some("TEAM123456".into()),
            Some(base_now + 5 * 24 * 3_600 * 1_000),
            AccountSlotStatus::SignedIn,
        );
        let probe = IosHostProbeInput {
            device_id: "ios:UDID-REBUILD-TEST".into(),
            device_name: "iPhone 12 Pro".into(),
            udid: "UDID-REBUILD-TEST".into(),
            model_code: Some("iPhone13,3".into()),
            os_version: Some("16.7.10".into()),
            usb_attached: true,
            available: true,
            has_capture_toolchain: true,
            runner_connected: false,
            supervisor_diagnostic: Some(
                "Cached iOS XCUITest runner bundle is stale, expired, or missing this iPhone's provisioning profile; rebuilding once".into(),
            ),
            xcdevice_busy_note: None,
            conflict_apps: vec![],
            is_mock: false,
        };
        let summary = evaluate_ios_dynamic_readiness_at(&probe, Some(&slot), None, base_now);
        let sign_step = summary
            .host_checks
            .iter()
            .find(|s| s.id == "ios_apple_id_signing")
            .unwrap();
        let e2e_step = summary
            .host_checks
            .iter()
            .find(|s| s.id == "e2e_control_verified")
            .unwrap();
        assert_eq!(sign_step.status, StepStatus::InProgress);
        assert_eq!(sign_step.who_acts, StepActor::Auto);
        assert_eq!(e2e_step.status, StepStatus::InProgress);
        assert_eq!(e2e_step.who_acts, StepActor::Auto);
        assert!(!summary.all_ready);
    }
}
