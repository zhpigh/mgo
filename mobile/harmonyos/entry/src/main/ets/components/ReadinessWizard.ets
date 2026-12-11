// SPDX-License-Identifier: Apache-2.0
//
// Step-by-step "All Green Lights" Permission & Readiness Onboarding Wizard for mgo HarmonyOS.
// Mirrors crates/mgo-core/src/readiness.rs schema 1-to-1 for both humans and AI harnesses.

import common from '@ohos.app.ability.common';

export type ReadinessLight = 'green' | 'amber' | 'red';

export interface ReadinessStep {
  step_number: number;
  id: string;
  title: string;
  description: string;
  light: ReadinessLight;
  required: boolean;
  action_hint: string;
  oem_hint?: string;
  settings_uri_or_path?: string;
}

export interface AiRemediation {
  ready_for_connection: boolean;
  blocking_step_ids: string[];
  next_step_id?: string;
  next_human_instruction?: string;
  suggested_commands: string[];
  can_auto_remediate: boolean;
}

export interface DeviceReadinessReport {
  schema_version: number;
  platform: string;
  device_name: string;
  manufacturer?: string;
  all_green: boolean;
  required_green_count: number;
  required_total_count: number;
  summary: string;
  steps: ReadinessStep[];
  ai_remediation: AiRemediation;
}

export interface HarmonyReadinessInput {
  deviceName: string;
  developerModeEnabled: boolean;
  usbHdcDebuggingEnabled: boolean;
  accessibilityPermissionEnabled: boolean;
  requireAccessibility: boolean;
  localBridgeReady: boolean;
}

export function evaluateHarmonyReadiness(input: HarmonyReadinessInput): DeviceReadinessReport {
  const step3Light: ReadinessLight = input.accessibilityPermissionEnabled
    ? 'green'
    : (input.requireAccessibility ? 'red' : 'amber');

  const steps: ReadinessStep[] = [
    {
      step_number: 1,
      id: 'developer_mode',
      title: '开启「开发者模式」',
      description: input.developerModeEnabled
        ? 'HarmonyOS 开发者模式已开启。'
        : '前往「设置 → 关于手机」连续点击版本号 7 次开启开发者模式。',
      light: input.developerModeEnabled ? 'green' : 'red',
      required: true,
      action_hint: '前往「设置 → 关于手机」，连续点击版本号 7 次开启开发者模式',
      oem_hint: 'HarmonyOS：开启开发者模式后按系统提示重启设备生效',
      settings_uri_or_path: 'settings://about_device',
    },
    {
      step_number: 2,
      id: 'usb_hdc_debugging',
      title: '开启「USB / HDC 调试」',
      description: input.usbHdcDebuggingEnabled
        ? 'USB / HDC 调试已开启，电脑 hdc 可直接发现设备。'
        : '前往「设置 → 系统 → 开发者选项」开启「USB 调试」并在连线弹窗点击允许。',
      light: input.usbHdcDebuggingEnabled ? 'green' : 'red',
      required: true,
      action_hint: '前往「开发者选项」开启「USB 调试（HDC）」',
      oem_hint: 'HarmonyOS：连线后在弹窗勾选「始终允许此计算机调试」',
      settings_uri_or_path: 'settings://developer_options',
    },
    {
      step_number: 3,
      id: 'accessibility_and_control',
      title: input.requireAccessibility ? '无障碍与控制权限' : '无障碍与控制权限（可选）',
      description: input.accessibilityPermissionEnabled
        ? 'MgoSelfBridgeExtension 无障碍控制扩展已就绪（127.0.0.1:17333）。'
        : '前往「设置 → 辅助功能 → 已安装的服务」启用 mgo 无障碍扩展以支持本机 AI 自控（C3）。',
      light: step3Light,
      required: input.requireAccessibility,
      action_hint: '前往「辅助功能 → 已安装的服务」开启 mgo',
      settings_uri_or_path: 'settings://accessibility',
    },
    {
      step_number: 4,
      id: 'local_bridge_ready',
      title: '本机桥接就绪',
      description: input.localBridgeReady
        ? 'mgo 嵌入式 Rust 桥接核心健康运行中，可连接电脑与 AI 协同。'
        : '本机 Rust 桥接核心未响应，请点击刷新检测。',
      light: input.localBridgeReady ? 'green' : 'red',
      required: true,
      action_hint: '点击「刷新检测」验证 libmgo_mobile_ffi 环回健康状态',
      settings_uri_or_path: 'tcp://127.0.0.1:17333',
    },
  ];

  const requiredSteps: ReadinessStep[] = steps.filter((s: ReadinessStep) => s.required);
  const greenCount: number = requiredSteps.filter((s: ReadinessStep) => s.light === 'green').length;
  const totalCount: number = requiredSteps.length;
  const allGreen: boolean = totalCount > 0 && greenCount === totalCount;
  const blocking: ReadinessStep[] = requiredSteps.filter((s: ReadinessStep) => s.light !== 'green');
  const next: ReadinessStep | undefined = blocking.length > 0 ? blocking[0] : undefined;

  const summary: string = allGreen
    ? '全部绿灯 · 已就绪，现在可以连接电脑与 AI 协同'
    : `连接电脑前准备：已就绪 ${greenCount}/${totalCount}`;

  const remediation: AiRemediation = {
    ready_for_connection: allGreen,
    blocking_step_ids: blocking.map((s: ReadinessStep) => s.id),
    next_step_id: next !== undefined ? next.id : undefined,
    next_human_instruction: next !== undefined
      ? `Step ${next.step_number} (${next.title}): ${next.action_hint}`
      : undefined,
    suggested_commands: ['hdc list targets', 'mgo doctor --json'],
    can_auto_remediate: false,
  };

  return {
    schema_version: 1,
    platform: 'harmony_os',
    device_name: input.deviceName,
    manufacturer: 'Huawei',
    all_green: allGreen,
    required_green_count: greenCount,
    required_total_count: totalCount,
    summary,
    steps,
    ai_remediation: remediation,
  };
}

export function openHarmonySettings(context: common.UIAbilityContext | undefined, uri?: string): void {
  if (context === undefined) {
    return;
  }
  const openFallback = (): void => {
    try {
      context.startAbility({
        action: 'ohos.settings.system',
      }).catch(() => {
        // No-op: guidance text remains visible in the wizard step card.
      });
    } catch {
      // No-op: guidance text remains visible in the wizard step card.
    }
  };
  try {
    context.startAbility({
      bundleName: 'com.huawei.hmos.settings',
      abilityName: 'com.huawei.hmos.settings.MainAbility',
      uri: uri ?? '',
    }).catch(() => {
      openFallback();
    });
  } catch {
    openFallback();
  }
}

@Component
export struct ReadinessStatusBadge {
  @Prop allGreen: boolean = false;
  @Prop greenCount: number = 0;
  @Prop totalCount: number = 4;
  @Prop nextStepText: string = '';
  @Prop expanded: boolean = false;
  onToggleExpand: () => void = () => {};

  build() {
    Row({ space: 10 }) {
      Circle({ width: 10, height: 10 })
        .fill(this.allGreen ? '#22C55E' : '#F59E0B')

      Column({ space: 2 }) {
        Text(
          this.allGreen
            ? '✓ 全部绿灯 · 已就绪，可连接电脑与 AI 协同'
            : `连接电脑前准备：已就绪 ${this.greenCount}/${this.totalCount}`,
        )
          .fontSize(12)
          .fontWeight(FontWeight.Bold)
          .fontColor('#FFFFFF')
          .width('100%')

        Text(
          this.allGreen
            ? '点击查看就绪详情'
            : (this.nextStepText.length > 0 ? this.nextStepText : '点击展开一步一步绿灯向导'),
        )
          .fontSize(11)
          .fontColor(this.allGreen ? '#BBF7D0' : '#FDE68A')
          .width('100%')
          .maxLines(1)
      }
      .layoutWeight(1)
      .alignItems(HorizontalAlign.Start)

      Text(this.expanded ? '收起' : '向导 ›')
        .fontSize(11)
        .fontWeight(FontWeight.Medium)
        .fontColor('#E2E8F0')
    }
    .width('100%')
    .padding(12)
    .backgroundColor(this.allGreen ? '#14532D' : '#2A1B0A')
    .borderRadius(12)
    .border({
      width: 1,
      color: this.allGreen ? '#22C55E' : '#F59E0B',
    })
    .onClick(() => this.onToggleExpand())
  }
}

@Component
export struct ReadinessWizardCard {
  @Prop report: DeviceReadinessReport = evaluateHarmonyReadiness({
    deviceName: 'HarmonyOS',
    developerModeEnabled: false,
    usbHdcDebuggingEnabled: false,
    accessibilityPermissionEnabled: false,
    requireAccessibility: false,
    localBridgeReady: false,
  });
  @Prop devModeConfirmed: boolean = false;
  @Prop hdcConfirmed: boolean = false;
  onToggleDevMode: () => void = () => {};
  onToggleHdc: () => void = () => {};
  onOpenSettings: (uri: string) => void = () => {};
  onRefresh: () => void = () => {};
  onDismiss: () => void = () => {};

  private lightAccentColor(light: ReadinessLight): string {
    if (light === 'green') {
      return '#22C55E';
    }
    if (light === 'amber') {
      return '#F59E0B';
    }
    return '#EF4444';
  }

  private lightLabel(step: ReadinessStep): string {
    if (step.light === 'green') {
      return '✓ 绿灯已就绪';
    }
    if (step.light === 'amber') {
      return step.required ? '● 待确认' : '● 可选';
    }
    return '● 待开启';
  }

  build() {
    Column({ space: 10 }) {
      // Top dynamic status header
      Column({ space: 4 }) {
        Text(
          this.report.all_green
            ? '✓ 全部绿灯 · 已就绪，现在可以连接电脑与 AI 协同'
            : `连接电脑前准备：已就绪 ${this.report.required_green_count}/${this.report.required_total_count}`,
        )
          .fontSize(14)
          .fontWeight(FontWeight.Bold)
          .fontColor('#FFFFFF')
          .width('100%')

        Text(
          this.report.all_green
            ? `${this.report.device_name} · 所有必需项已通过检测`
            : '按顺序完成以下步骤后返回 mgo，将自动刷新并亮绿灯。',
        )
          .fontSize(11)
          .fontColor(this.report.all_green ? '#BBF7D0' : '#FDE68A')
          .width('100%')
      }
      .width('100%')
      .padding(12)
      .backgroundColor(this.report.all_green ? '#14532D' : '#2A1B0A')
      .borderRadius(12)
      .border({
        width: 1,
        color: this.report.all_green ? '#22C55E' : '#F59E0B',
      })

      // Step cards (1..4)
      ForEach(this.report.steps, (step: ReadinessStep) => {
        Column({ space: 6 }) {
          Row({ space: 8 }) {
            Text(step.light === 'green' ? '✓' : `${step.step_number}`)
              .fontSize(11)
              .fontWeight(FontWeight.Bold)
              .fontColor('#FFFFFF')
              .textAlign(TextAlign.Center)
              .width(22)
              .height(22)
              .backgroundColor(this.lightAccentColor(step.light))
              .borderRadius(11)

            Text(step.title)
              .fontSize(13)
              .fontWeight(FontWeight.Medium)
              .fontColor('#FFFFFF')
              .layoutWeight(1)

            Text(this.lightLabel(step))
              .fontSize(10)
              .fontWeight(FontWeight.Bold)
              .fontColor(this.lightAccentColor(step.light))
          }
          .width('100%')

          Text(step.description)
            .fontSize(11)
            .fontColor('#CBD5E1')
            .width('100%')

          if (step.oem_hint !== undefined && step.oem_hint.length > 0) {
            Text(step.oem_hint)
              .fontSize(10)
              .fontColor('#FDE68A')
              .width('100%')
              .padding({ left: 8, right: 8, top: 5, bottom: 5 })
              .backgroundColor('#2B2110')
              .borderRadius(6)
          }

          Row({ space: 8 }) {
            if (step.id === 'developer_mode') {
              Button('去系统设置')
                .fontSize(11)
                .backgroundColor('#2563EB')
                .fontColor('#FFFFFF')
                .onClick(() => this.onOpenSettings(step.settings_uri_or_path ?? ''))
              Button(this.devModeConfirmed ? '已开启 ✓' : '我已开启')
                .fontSize(11)
                .backgroundColor(this.devModeConfirmed ? '#166534' : '#334155')
                .fontColor('#FFFFFF')
                .onClick(() => this.onToggleDevMode())
            } else if (step.id === 'usb_hdc_debugging') {
              Button('去开发者选项')
                .fontSize(11)
                .backgroundColor('#2563EB')
                .fontColor('#FFFFFF')
                .onClick(() => this.onOpenSettings(step.settings_uri_or_path ?? ''))
              Button(this.hdcConfirmed ? '已开启 ✓' : '我已开启')
                .fontSize(11)
                .backgroundColor(this.hdcConfirmed ? '#166534' : '#334155')
                .fontColor('#FFFFFF')
                .onClick(() => this.onToggleHdc())
            } else if (step.id === 'accessibility_and_control') {
              Button('去开启无障碍')
                .fontSize(11)
                .backgroundColor(step.light === 'green' ? '#334155' : '#2563EB')
                .fontColor('#FFFFFF')
                .onClick(() => this.onOpenSettings(step.settings_uri_or_path ?? ''))
            } else {
              Button('立即自检')
                .fontSize(11)
                .backgroundColor(step.light === 'green' ? '#166534' : '#2563EB')
                .fontColor('#FFFFFF')
                .onClick(() => this.onRefresh())
            }
          }
          .width('100%')
        }
        .width('100%')
        .padding(11)
        .backgroundColor('#131720')
        .borderRadius(12)
        .border({
          width: 1,
          color: this.lightAccentColor(step.light),
        })
      }, (step: ReadinessStep) => `${step.step_number}_${step.id}_${step.light}_${step.required}`)

      // Footer controls (non-blocking)
      Row({ space: 8 }) {
        Button('刷新检测')
          .fontSize(12)
          .backgroundColor('#1E293B')
          .fontColor('#FFFFFF')
          .layoutWeight(1)
          .onClick(() => this.onRefresh())

        Button(this.report.all_green ? '开始使用 mgo' : '稍后配置')
          .fontSize(12)
          .backgroundColor(this.report.all_green ? '#16A34A' : '#334155')
          .fontColor('#FFFFFF')
          .layoutWeight(1)
          .onClick(() => this.onDismiss())
      }
      .width('100%')
    }
    .width('100%')
    .padding(12)
    .backgroundColor('#0F131A')
    .borderRadius(14)
    .border({ width: 1, color: '#232934' })
  }
}
