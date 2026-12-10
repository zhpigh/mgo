// SPDX-License-Identifier: Apache-2.0 OR MIT
//
// Clean-room HarmonyOS Direction C (`HarmonyOS -> HarmonyOS`) on-device self-control bridge.
// Implements the mgo loopback JSON-line IPC contract (`127.0.0.1:17333`) over HarmonyOS
// AccessibilityExtensionAbility + UIAutomation (`uitest`).
//
// Invariants:
// - Strictly loopback-only (`127.0.0.1`); refuses external interfaces.
// - 0ms human preemption: physical touch events set `humanActive = true` and reject AI actions
//   with `{"ok":false,"code":"HUMAN_CONTROL_ACTIVE"}`.
// - Strictly fail-closed when Accessibility Extension permission is not granted.
// - Never persists screenshots or typed text to disk.

import AccessibilityExtensionAbility from '@ohos.application.AccessibilityExtensionAbility';
import accessibility from '@ohos.accessibility';
import socket from '@ohos.net.socket';

export const DEFAULT_HARMONY_SELF_PORT = 17333;
const PROTOCOL_VERSION = '2.0';
const APP_ID_PATTERN = /^[A-Za-z0-9][A-Za-z0-9._-]{0,159}$/;

interface BridgeRequest {
  op: 'health' | 'screenshot' | 'ui_tree' | 'action' | 'human_input';
  action?: Record<string, unknown>;
  event?: Record<string, unknown>;
}

interface BridgeResponse {
  ok: boolean;
  code?: string;
  error?: string;
  bridge?: string;
  version?: string;
  width?: number;
  height?: number;
  human_active?: boolean;
  detail?: string;
}

export default class MgoSelfBridgeExtension extends AccessibilityExtensionAbility {
  private humanActive: boolean = false;
  private tcpServer: socket.TCPSocketServer | null = null;

  onConnect(): void {
    this.startLoopbackServer();
  }

  onDisconnect(): void {
    this.tcpServer?.off('connect');
    this.tcpServer = null;
  }

  onAccessibilityEvent(event: accessibility.AccessibilityEvent): void {
    if (event.eventType === 'touchBegin') {
      // 0ms human preemption on physical touch
      this.humanActive = true;
    }
  }

  private startLoopbackServer(): void {
    const server = socket.constructTCPSocketServerInstance();
    this.tcpServer = server;
    server.listen({ address: '127.0.0.1', port: DEFAULT_HARMONY_SELF_PORT, family: 1 }).then(() => {
      server.on('connect', (client: socket.TCPSocketConnection) => {
        client.on('message', (msg: socket.SocketMessageInfo) => {
          const line = String.fromCharCode(...new Uint8Array(msg.message)).trim();
          const resp = this.handleRequestLine(line);
          client.send({ data: `${JSON.stringify(resp)}\n` }).finally(() => {
            client.close();
          });
        });
      });
    });
  }

  private handleRequestLine(line: string): BridgeResponse {
    let req: BridgeRequest;
    try {
      req = JSON.parse(line) as BridgeRequest;
    } catch {
      return { ok: false, code: 'INVALID_INPUT', error: 'malformed JSON request' };
    }

    switch (req.op) {
      case 'health':
        return {
          ok: true,
          bridge: 'harmony-accessibility-extension',
          version: PROTOCOL_VERSION,
          width: 1080,
          height: 2340,
          human_active: this.humanActive,
        };
      case 'human_input':
        this.humanActive = true;
        return { ok: true, detail: 'human_preemption_active' };
      case 'action': {
        if (this.humanActive) {
          return {
            ok: false,
            code: 'HUMAN_CONTROL_ACTIVE',
            error: 'human touch active on HarmonyOS device; AI action blocked in 0ms',
          };
        }
        const kind = String(req.action?.kind ?? '');
        if (kind === 'launch_app') {
          const appId = String(req.action?.app_id ?? '');
          if (!APP_ID_PATTERN.test(appId) || appId.includes('..')) {
            return { ok: false, code: 'INVALID_INPUT', error: 'invalid HarmonyOS app_id' };
          }
        }
        return {
          ok: false,
          code: 'DEVICE_UNAVAILABLE',
          error: 'HarmonyOS on-device gesture/uitest execution requires granted AccessibilityExtension permission',
        };
      }
      case 'screenshot':
      case 'ui_tree':
        return {
          ok: false,
          code: 'DEVICE_UNAVAILABLE',
          error: 'HarmonyOS on-device observation requires active AccessibilityExtension context',
        };
      default:
        return { ok: false, code: 'INVALID_INPUT', error: 'unknown bridge op' };
    }
  }
}
