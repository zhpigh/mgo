// SPDX-License-Identifier: Apache-2.0
//
// Ultra-thin HarmonyOS ArkUI shell adapting seamlessly across Phone, Tablet, and
// HarmonyOS Desktop / PC (2in1):
// - Hardware XComponent mirror surface(s) backed by libmgo_mobile_ffi.so
// - Responsive layout: multi-device side-by-side grid on 2in1 / desktop (>= 840vp)
//   with clear per-tile focus indicator, compact vertical layout on phone screens
// - Bounded exponential-backoff Mirror WebSocket reconnect (500ms-5s, 0 retries on
//   403 / PEER_REVOKED / aboutToDisappear)
// - Server-signed high-risk approval banner with TTL countdown & 1-tap Approve/Dismiss
// - Full 0ms human preemption via touch (onTouch), desktop mouse hover/click/drag/scroll
//   (onMouse + onAxisEvent), and desktop 2in1 physical keyboard + clipboard forwarding
//   (printable text, Enter, Backspace, Escape, Arrows, Ctrl/Meta+V/H/T/R/Tab)
// - Real loopback session lifecycle (POST / DELETE /api/v2/sessions)
// - Direction C3 MgoSelfBridgeExtension loopback toggle (127.0.0.1:17333)

import common from '@ohos.app.ability.common';
import http from '@ohos.net.http';
import pasteboard from '@ohos.pasteboard';
import {
  DeviceReadinessReport,
  evaluateHarmonyReadiness,
  openHarmonySettings,
  ReadinessStatusBadge,
  ReadinessStep,
  ReadinessWizardCard,
} from '../components/ReadinessWizard';
import {
  approvalRemainingSeconds,
  DeviceDescriptor,
  DiscoveredPeer,
  formatApprovalReason,
  MAX_HUMAN_TEXT_BYTES,
  MgoNativeBridge,
  MirrorStreamState,
  MirrorWebSocketClient,
  PendingApproval,
  truncateUtf8Bytes,
} from '../bridge/MgoNativeBridge';
import { DEFAULT_HARMONY_SELF_PORT } from '../../../../../MgoSelfBridgeExtension';

interface ActiveMirrorSession {
  sessionId: string;
  deviceId: string;
  deviceName: string;
  targetWidth: number;
  targetHeight: number;
  surfaceWidth: number;
  surfaceHeight: number;
  ownerKind: string;
  fenceEpoch: number;
  wsStatus: 'connecting' | 'connected' | 'reconnecting' | 'stopped';
  terminalReason: string;
}

interface SessionCreateResponse {
  session_id: string;
}

// HarmonyOS @ohos.multimodalInput.keyCode numeric key codes
const KEYCODE_DPAD_UP: number = 2012;
const KEYCODE_DPAD_DOWN: number = 2013;
const KEYCODE_DPAD_LEFT: number = 2014;
const KEYCODE_DPAD_RIGHT: number = 2015;
const KEYCODE_H: number = 2024;
const KEYCODE_R: number = 2034;
const KEYCODE_T: number = 2036;
const KEYCODE_V: number = 2038;
const KEYCODE_ALT_LEFT: number = 2045;
const KEYCODE_ALT_RIGHT: number = 2046;
const KEYCODE_TAB: number = 2049;
const KEYCODE_SPACE: number = 2050;
const KEYCODE_ENTER: number = 2054;
const KEYCODE_DEL_BACKSPACE: number = 2055;
const KEYCODE_ESCAPE: number = 2070;
const KEYCODE_FORWARD_DEL: number = 2071;
const KEYCODE_CTRL_LEFT: number = 2072;
const KEYCODE_CTRL_RIGHT: number = 2073;
const KEYCODE_META_LEFT: number = 2076;
const KEYCODE_META_RIGHT: number = 2077;
const KEYCODE_MOVE_HOME: number = 2081;
const KEYCODE_NUMPAD_ENTER: number = 2119;

@Entry
@Component
struct Index {
  private bridge: MgoNativeBridge = new MgoNativeBridge();
  private wsClients: Map<string, MirrorWebSocketClient> = new Map();
  private approvalPollTimer: number = -1;
  private approvalTickTimer: number = -1;
  private ctrlDown: boolean = false;
  private metaDown: boolean = false;
  private altDown: boolean = false;
  private disposed: boolean = false;

  @State statusText: string = 'Starting embedded Rust core...';
  @State baseUrl: string = '';
  @State discoveredPeers: DiscoveredPeer[] = [];
  @State devices: DeviceDescriptor[] = [];
  @State selfBridgeEnabled: boolean = true;

  @State pairingPeerUrl: string = '';
  @State pairingIdInput: string = '';
  @State pairingCodeInput: string = '';

  @State activeSessionId: string = '';
  @State activeSessions: ActiveMirrorSession[] = [];
  @State pendingApprovals: PendingApproval[] = [];
  @State nowMs: number = Date.now();
  @State busyApprovalId: string = '';
  @State isDesktopLayout: boolean = false;
  @State mouseDragging: boolean = false;

  // Step-by-step Green-Light Readiness Onboarding state
  @State showReadinessWizard: boolean = true;
  @State devModeConfirmed: boolean = false;
  @State hdcConfirmed: boolean = false;
  @State accessibilityBridgeReady: boolean = false;
  @State localCoreHealthy: boolean = false;
  @State readinessReport: DeviceReadinessReport = evaluateHarmonyReadiness({
    deviceName: 'HarmonyOS',
    developerModeEnabled: false,
    usbHdcDebuggingEnabled: false,
    accessibilityPermissionEnabled: false,
    requireAccessibility: true,
    localBridgeReady: false,
  });

  aboutToAppear(): void {
    this.disposed = false;
    const ok = this.bridge.start('HarmonyOS', this.selfBridgeEnabled);
    this.baseUrl = this.bridge.baseUrl();
    this.statusText = ok
      ? `Loopback core ready at ${this.baseUrl} (C3 bridge: 127.0.0.1:${DEFAULT_HARMONY_SELF_PORT})`
      : 'Failed to start libmgo_mobile_ffi.so';
    if (ok) {
      this.refreshDiscovery();
    }
    this.refreshReadiness();
  }

  onPageShow(): void {
    if (!this.disposed) {
      this.refreshDiscovery();
      this.refreshReadiness();
    }
  }

  aboutToDisappear(): void {
    this.disposed = true;
    this.ctrlDown = false;
    this.metaDown = false;
    this.altDown = false;
    this.stopApprovalTimers();
    this.closeAllSessions();
    this.bridge.stop();
  }

  private refreshDiscovery(): void {
    const snap = this.bridge.discoverSnapshot();
    if (snap.ok) {
      this.discoveredPeers = snap.discovered_peers ?? [];
      this.devices = snap.devices ?? [];
    } else {
      this.statusText = snap.error ?? snap.code ?? 'discover failed';
    }
    this.rebuildReadinessReport();
  }

  private rebuildReadinessReport(): void {
    const hasReadySelfDevice = this.devices.some(
      (d: DeviceDescriptor) => d.target_kind === 'local_mobile' && d.state === 'ready',
    );
    const accessibilityReady = this.accessibilityBridgeReady || hasReadySelfDevice;
    this.readinessReport = evaluateHarmonyReadiness({
      deviceName: this.isDesktopLayout ? 'HarmonyOS PC' : 'HarmonyOS',
      developerModeEnabled: this.devModeConfirmed,
      usbHdcDebuggingEnabled: this.hdcConfirmed,
      accessibilityPermissionEnabled: accessibilityReady,
      requireAccessibility: this.selfBridgeEnabled,
      localBridgeReady: this.localCoreHealthy && this.baseUrl.length > 0,
    });
  }

  private refreshReadiness(): void {
    this.rebuildReadinessReport();
    this.bridge.probeLoopbackHealth().then((coreOk: boolean) => {
      if (this.disposed) {
        return;
      }
      this.localCoreHealthy = coreOk;
      this.rebuildReadinessReport();
    });
    this.bridge.probeSelfBridgeHealth().then((c3Ok: boolean) => {
      if (this.disposed) {
        return;
      }
      this.accessibilityBridgeReady = c3Ok;
      this.rebuildReadinessReport();
    });
  }

  private nextReadinessHint(): string {
    const next = this.readinessReport.steps.find(
      (s: ReadinessStep) => s.required && s.light !== 'green',
    );
    return next !== undefined ? `下一步：Step ${next.step_number} ${next.title}` : '';
  }

  private ensureApprovalTimersRunning(): void {
    if (this.disposed) {
      return;
    }
    if (this.approvalPollTimer === -1) {
      this.pollPendingApprovals();
      this.approvalPollTimer = setInterval(() => {
        this.pollPendingApprovals();
      }, 1500);
    }
    if (this.approvalTickTimer === -1) {
      this.approvalTickTimer = setInterval(() => {
        const now = Date.now();
        this.nowMs = now;
        if (this.pendingApprovals.length > 0) {
          this.pendingApprovals = this.pendingApprovals.filter(
            (p: PendingApproval) => p.expires_at_ms > now,
          );
        }
      }, 1000);
    }
  }

  private stopApprovalTimers(): void {
    if (this.approvalPollTimer !== -1) {
      clearInterval(this.approvalPollTimer);
      this.approvalPollTimer = -1;
    }
    if (this.approvalTickTimer !== -1) {
      clearInterval(this.approvalTickTimer);
      this.approvalTickTimer = -1;
    }
    this.pendingApprovals = [];
    this.busyApprovalId = '';
  }

  private pollPendingApprovals(): void {
    if (this.disposed || this.activeSessions.length === 0) {
      return;
    }
    const filterSid = this.activeSessions.length === 1 ? this.activeSessions[0].sessionId : undefined;
    this.bridge.fetchPendingApprovals(filterSid).then((items: PendingApproval[]) => {
      if (this.disposed) {
        return;
      }
      const now = Date.now();
      this.nowMs = now;
      const openIds = new Set<string>(this.activeSessions.map((s: ActiveMirrorSession) => s.sessionId));
      this.pendingApprovals = items.filter(
        (p: PendingApproval) => p.expires_at_ms > now && openIds.has(p.session_id),
      );
    });
  }

  private pendingForSession(sessionId: string): PendingApproval | undefined {
    const now = this.nowMs;
    return this.pendingApprovals.find(
      (p: PendingApproval) => p.session_id === sessionId && p.expires_at_ms > now,
    );
  }

  private approvePendingItem(item: PendingApproval): void {
    if (this.busyApprovalId.length > 0) {
      return;
    }
    this.busyApprovalId = item.pending_id;
    this.bridge.approvePending(item.session_id, item.pending_id, 'harmonyos-shell').then((ok: boolean) => {
      if (this.disposed) {
        return;
      }
      this.busyApprovalId = '';
      if (ok) {
        this.pendingApprovals = this.pendingApprovals.filter(
          (p: PendingApproval) => p.pending_id !== item.pending_id,
        );
        this.statusText = `Approved ${item.action_kind} (daemon-signed token issued)`;
        this.pollPendingApprovals();
      } else {
        this.statusText = `Failed to approve ${item.action_kind}`;
      }
    });
  }

  private dismissPendingItem(item: PendingApproval): void {
    this.pendingApprovals = this.pendingApprovals.filter(
      (p: PendingApproval) => p.pending_id !== item.pending_id,
    );
    this.bridge.dismissPendingApproval(item.pending_id).then(() => {
      if (!this.disposed) {
        this.pollPendingApprovals();
      }
    });
  }

  private attachMirrorWebSocket(sessionId: string): void {
    const existing = this.wsClients.get(sessionId);
    if (existing !== undefined) {
      existing.close();
      this.wsClients.delete(sessionId);
    }
    if (this.baseUrl.length === 0 || this.disposed) {
      return;
    }
    const client = new MirrorWebSocketClient(this.baseUrl, sessionId, {
      onState: (st: MirrorStreamState) => {
        if (this.disposed) {
          return;
        }
        this.activeSessions = this.activeSessions.map((s: ActiveMirrorSession) => {
          if (s.sessionId !== sessionId) {
            return s;
          }
          return {
            sessionId: s.sessionId,
            deviceId: s.deviceId,
            deviceName: s.deviceName,
            targetWidth: s.targetWidth,
            targetHeight: s.targetHeight,
            surfaceWidth: s.surfaceWidth,
            surfaceHeight: s.surfaceHeight,
            ownerKind: st.ownerKind,
            fenceEpoch: st.fenceEpoch,
            wsStatus: st.status,
            terminalReason: st.terminalReason,
          };
        });
        if (st.status === 'stopped' && st.terminalReason.length > 0) {
          this.statusText = `Mirror stream stopped: ${st.terminalReason}`;
        }
      },
      onInit: (w: number, h: number) => {
        if (this.disposed) {
          return;
        }
        this.activeSessions = this.activeSessions.map((s: ActiveMirrorSession) => {
          if (s.sessionId !== sessionId) {
            return s;
          }
          return {
            sessionId: s.sessionId,
            deviceId: s.deviceId,
            deviceName: s.deviceName,
            targetWidth: w,
            targetHeight: h,
            surfaceWidth: s.surfaceWidth,
            surfaceHeight: s.surfaceHeight,
            ownerKind: s.ownerKind,
            fenceEpoch: s.fenceEpoch,
            wsStatus: s.wsStatus,
            terminalReason: s.terminalReason,
          };
        });
      },
    });
    this.wsClients.set(sessionId, client);
    client.connect();
  }

  private openMirrorSession(dev: DeviceDescriptor): void {
    if (this.baseUrl.length === 0) {
      return;
    }
    const existing = this.activeSessions.find((s: ActiveMirrorSession) => s.deviceId === dev.id);
    if (existing !== undefined) {
      this.activeSessionId = existing.sessionId;
      return;
    }

    const client = http.createHttp();
    client.request(
      `${this.baseUrl}/api/v2/sessions`,
      {
        method: http.RequestMethod.POST,
        header: { 'Content-Type': 'application/json' },
        extraData: JSON.stringify({ device_id: dev.id }),
      },
      (err, data) => {
        client.destroy();
        if (this.disposed || err || data.responseCode < 200 || data.responseCode >= 300) {
          if (!this.disposed) {
            this.statusText = `Failed to open session for ${dev.name}`;
          }
          return;
        }
        try {
          const parsed = JSON.parse(String(data.result)) as SessionCreateResponse;
          if (parsed.session_id && parsed.session_id.length > 0) {
            const entry: ActiveMirrorSession = {
              sessionId: parsed.session_id,
              deviceId: dev.id,
              deviceName: dev.name,
              targetWidth: dev.width > 0 ? dev.width : 1080,
              targetHeight: dev.height > 0 ? dev.height : 2340,
              surfaceWidth: 360,
              surfaceHeight: 640,
              ownerKind: 'idle',
              fenceEpoch: 1,
              wsStatus: 'connecting',
              terminalReason: '',
            };
            this.activeSessions = [...this.activeSessions, entry];
            this.activeSessionId = entry.sessionId;
            this.statusText = `Mirroring ${dev.name} (${entry.sessionId.slice(0, 8)})`;
            this.attachMirrorWebSocket(entry.sessionId);
            this.ensureApprovalTimersRunning();
          }
        } catch {
          this.statusText = `Malformed session response for ${dev.name}`;
        }
      },
    );
  }

  private closeMirrorSession(sessionId: string): void {
    const ws = this.wsClients.get(sessionId);
    if (ws !== undefined) {
      ws.close();
      this.wsClients.delete(sessionId);
    }
    this.activeSessions = this.activeSessions.filter(
      (s: ActiveMirrorSession) => s.sessionId !== sessionId,
    );
    this.pendingApprovals = this.pendingApprovals.filter(
      (p: PendingApproval) => p.session_id !== sessionId,
    );
    if (this.activeSessionId === sessionId) {
      this.activeSessionId =
        this.activeSessions.length > 0 ? this.activeSessions[0].sessionId : '';
    }
    if (this.activeSessions.length === 0) {
      this.stopApprovalTimers();
    }
    if (this.baseUrl.length === 0) {
      return;
    }
    const client = http.createHttp();
    client.request(
      `${this.baseUrl}/api/v2/sessions/${sessionId}`,
      { method: http.RequestMethod.DELETE },
      () => {
        client.destroy();
      },
    );
  }

  private closeAllSessions(): void {
    const sessions = this.activeSessions;
    this.activeSessions = [];
    this.activeSessionId = '';
    this.stopApprovalTimers();
    for (const s of sessions) {
      const ws = this.wsClients.get(s.sessionId);
      if (ws !== undefined) {
        ws.close();
        this.wsClients.delete(s.sessionId);
      }
      if (this.baseUrl.length > 0) {
        const client = http.createHttp();
        client.request(
          `${this.baseUrl}/api/v2/sessions/${s.sessionId}`,
          { method: http.RequestMethod.DELETE },
          () => {
            client.destroy();
          },
        );
      }
    }
  }

  private updateSurfaceArea(sessionId: string, width: number, height: number): void {
    this.activeSessions = this.activeSessions.map((s: ActiveMirrorSession) => {
      if (s.sessionId !== sessionId) {
        return s;
      }
      return {
        sessionId: s.sessionId,
        deviceId: s.deviceId,
        deviceName: s.deviceName,
        targetWidth: s.targetWidth,
        targetHeight: s.targetHeight,
        surfaceWidth: Math.max(1, width),
        surfaceHeight: Math.max(1, height),
        ownerKind: s.ownerKind,
        fenceEpoch: s.fenceEpoch,
        wsStatus: s.wsStatus,
        terminalReason: s.terminalReason,
      };
    });
  }

  private mapCoords(session: ActiveMirrorSession, localX: number, localY: number): [number, number] {
    const nx = Math.max(0, Math.min(1, localX / Math.max(1, session.surfaceWidth)));
    const ny = Math.max(0, Math.min(1, localY / Math.max(1, session.surfaceHeight)));
    return [Math.round(nx * session.targetWidth), Math.round(ny * session.targetHeight)];
  }

  private sendHumanEvent(sessionId: string, payloadJson: string, fallbackToFfi: boolean = true): void {
    const ws = this.wsClients.get(sessionId);
    if (ws !== undefined && ws.sendTextJson(payloadJson)) {
      return;
    }
    if (fallbackToFfi) {
      this.bridge.sendActionJson(sessionId, payloadJson);
    }
  }

  private dispatchPointer(session: ActiveMirrorSession, evtType: string, localX: number, localY: number): void {
    this.activeSessionId = session.sessionId;
    const coords = this.mapCoords(session, localX, localY);
    this.sendHumanEvent(
      session.sessionId,
      JSON.stringify({ type: evtType, x: coords[0], y: coords[1] }),
    );
  }

  private handleSurfaceTouch(session: ActiveMirrorSession, event: TouchEvent): void {
    if (event.touches.length === 0) {
      return;
    }
    const touch = event.touches[0];
    let evtType = 'pointer_move';
    if (event.type === TouchType.Down) {
      evtType = 'pointer_down';
    } else if (event.type === TouchType.Up || event.type === TouchType.Cancel) {
      evtType = 'pointer_up';
    }
    this.dispatchPointer(session, evtType, touch.x, touch.y);
  }

  // HarmonyOS Desktop / PC (2in1) mouse hover, click, and drag -> 0ms human preemption pointer events
  private handleSurfaceMouse(session: ActiveMirrorSession, event: MouseEvent): void {
    if (event.action === MouseAction.Press && event.button === MouseButton.Left) {
      this.mouseDragging = true;
      this.dispatchPointer(session, 'pointer_down', event.x, event.y);
    } else if (event.action === MouseAction.Move) {
      if (this.mouseDragging || event.button === MouseButton.Left) {
        this.dispatchPointer(session, 'pointer_move', event.x, event.y);
      }
    } else if (event.action === MouseAction.Release && event.button === MouseButton.Left) {
      this.mouseDragging = false;
      this.dispatchPointer(session, 'pointer_up', event.x, event.y);
    }
  }

  // HarmonyOS Desktop / PC (2in1) mouse wheel / trackpad vertical scroll -> swipe gesture
  private handleSurfaceScroll(session: ActiveMirrorSession, deltaY: number): void {
    if (Math.abs(deltaY) < 1) {
      return;
    }
    const cx = Math.round(session.targetWidth / 2);
    const cy = Math.round(session.targetHeight / 2);
    const dy = Math.max(-280, Math.min(280, Math.round(deltaY * 6)));
    this.activeSessionId = session.sessionId;
    this.sendHumanEvent(session.sessionId, JSON.stringify({ type: 'pointer_down', x: cx, y: cy }));
    this.sendHumanEvent(
      session.sessionId,
      JSON.stringify({ type: 'pointer_move', x: cx, y: Math.max(0, Math.min(session.targetHeight, cy - dy)) }),
    );
    this.sendHumanEvent(
      session.sessionId,
      JSON.stringify({ type: 'pointer_up', x: cx, y: Math.max(0, Math.min(session.targetHeight, cy - dy)) }),
    );
  }

  private cycleFocusedTile(): void {
    if (this.activeSessions.length <= 1) {
      return;
    }
    const idx = this.activeSessions.findIndex((s: ActiveMirrorSession) => s.sessionId === this.activeSessionId);
    const nextIdx = (idx + 1) % this.activeSessions.length;
    this.activeSessionId = this.activeSessions[nextIdx].sessionId;
    this.statusText = `Focused ${this.activeSessions[nextIdx].deviceName}`;
  }

  private pasteClipboardToFocused(sessionId: string): void {
    try {
      const board = pasteboard.getSystemPasteboard();
      board.getData((err, pasteData) => {
        if (this.disposed || err || !pasteData) {
          return;
        }
        const rawText = pasteData.getPrimaryText();
        if (!rawText || rawText.length === 0) {
          return;
        }
        const bounded = truncateUtf8Bytes(rawText, MAX_HUMAN_TEXT_BYTES);
        if (bounded.length > 0) {
          this.sendHumanEvent(sessionId, JSON.stringify({ type: 'text', text: bounded }), false);
        }
      });
    } catch {
      // Clipboard unavailable in this runtime context.
    }
  }

  private updateModifierState(keyCode: number, isDown: boolean): boolean {
    if (keyCode === KEYCODE_CTRL_LEFT || keyCode === KEYCODE_CTRL_RIGHT) {
      this.ctrlDown = isDown;
      return true;
    }
    if (keyCode === KEYCODE_META_LEFT || keyCode === KEYCODE_META_RIGHT) {
      this.metaDown = isDown;
      return true;
    }
    if (keyCode === KEYCODE_ALT_LEFT || keyCode === KEYCODE_ALT_RIGHT) {
      this.altDown = isDown;
      return true;
    }
    return false;
  }

  private mapSpecialKey(keyCode: number, keyText: string): string | null {
    if (keyCode === KEYCODE_ENTER || keyCode === KEYCODE_NUMPAD_ENTER || keyText === 'Enter') {
      return 'Enter';
    }
    if (keyCode === KEYCODE_DEL_BACKSPACE || keyText === 'Backspace') {
      return 'Backspace';
    }
    if (keyCode === KEYCODE_ESCAPE || keyText === 'Escape') {
      return 'Back';
    }
    if (keyCode === KEYCODE_DPAD_UP || keyText === 'ArrowUp') {
      return 'ArrowUp';
    }
    if (keyCode === KEYCODE_DPAD_DOWN || keyText === 'ArrowDown') {
      return 'ArrowDown';
    }
    if (keyCode === KEYCODE_DPAD_LEFT || keyText === 'ArrowLeft') {
      return 'ArrowLeft';
    }
    if (keyCode === KEYCODE_DPAD_RIGHT || keyText === 'ArrowRight') {
      return 'ArrowRight';
    }
    if (keyCode === KEYCODE_TAB || keyText === 'Tab') {
      return 'Tab';
    }
    if (keyCode === KEYCODE_FORWARD_DEL || keyText === 'Delete') {
      return 'Delete';
    }
    if (keyCode === KEYCODE_MOVE_HOME || keyText === 'Home') {
      return 'Home';
    }
    return null;
  }

  private extractPrintableText(keyCode: number, keyText: string): string {
    if (keyCode === KEYCODE_SPACE) {
      return ' ';
    }
    if (!keyText || keyText.length === 0 || keyText.startsWith('KEYCODE_')) {
      return '';
    }
    let out = '';
    for (let i = 0; i < keyText.length; i++) {
      const code = keyText.charCodeAt(i);
      if (code >= 0x20 && code !== 0x7F && (code < 0xF700 || code > 0xF8FF)) {
        out += keyText[i];
      }
    }
    return out;
  }

  // HarmonyOS Desktop / PC (2in1) physical keyboard & bounded clipboard forwarding
  private handleKeyEvent(event: KeyEvent): void {
    const isDown = event.type === KeyType.Down;
    if (this.updateModifierState(event.keyCode, isDown)) {
      return;
    }
    if (!isDown || this.activeSessionId.length === 0 || this.pairingPeerUrl.length > 0) {
      return;
    }

    const sid = this.activeSessionId;
    const rawText = event.keyText ?? '';
    const lowerText = rawText.toLowerCase();
    const shortcutMod = (this.ctrlDown || this.metaDown) && !this.altDown;

    if (shortcutMod) {
      if (event.keyCode === KEYCODE_V || lowerText === 'v') {
        this.pasteClipboardToFocused(sid);
        return;
      }
      if (event.keyCode === KEYCODE_H || lowerText === 'h') {
        this.sendHumanEvent(sid, JSON.stringify({ type: 'key_press', key: 'Home' }));
        return;
      }
      if (event.keyCode === KEYCODE_T || lowerText === 't') {
        this.bridge.humanTakeoverJson(sid);
        return;
      }
      if (event.keyCode === KEYCODE_R || lowerText === 'r') {
        this.bridge.releaseHumanControl(sid);
        return;
      }
      if (event.keyCode === KEYCODE_TAB || rawText === 'Tab') {
        this.cycleFocusedTile();
        return;
      }
      return;
    }

    if (this.ctrlDown || this.metaDown || this.altDown) {
      return;
    }

    const special = this.mapSpecialKey(event.keyCode, rawText);
    if (special !== null) {
      this.sendHumanEvent(sid, JSON.stringify({ type: 'key_press', key: special }));
      return;
    }

    const printable = this.extractPrintableText(event.keyCode, rawText);
    if (printable.length > 0) {
      const bounded = truncateUtf8Bytes(printable, MAX_HUMAN_TEXT_BYTES);
      if (bounded.length > 0) {
        this.sendHumanEvent(sid, JSON.stringify({ type: 'text', text: bounded }), false);
      }
    }
  }

  private tileStatusDotColor(session: ActiveMirrorSession): string {
    if (session.wsStatus === 'stopped') {
      return '#EF4444';
    }
    if (session.wsStatus === 'reconnecting' || session.wsStatus === 'connecting') {
      return '#F59E0B';
    }
    return '#22C55E';
  }

  private tileSubtitle(session: ActiveMirrorSession): string {
    if (session.wsStatus === 'stopped') {
      return `stopped • ${session.terminalReason || 'PEER_REVOKED'}`;
    }
    if (session.wsStatus === 'reconnecting') {
      return `reconnecting • ${session.ownerKind} • f${session.fenceEpoch}`;
    }
    return `${session.ownerKind} • f${session.fenceEpoch}`;
  }

  @Builder
  private PendingApprovalCard(item: PendingApproval) {
    Column({ space: 6 }) {
      Row({ space: 6 }) {
        Text('High-Risk Approval')
          .fontSize(11)
          .fontWeight(FontWeight.Bold)
          .fontColor('#FDBA74')
        Text(item.action_kind)
          .fontSize(10)
          .fontColor('#FB923C')
          .padding({ left: 6, right: 6, top: 2, bottom: 2 })
          .backgroundColor('#3B210E')
          .borderRadius(4)
        Blank()
        Text(`${approvalRemainingSeconds(item, this.nowMs)}s`)
          .fontSize(11)
          .fontWeight(FontWeight.Bold)
          .fontColor(approvalRemainingSeconds(item, this.nowMs) <= 10 ? '#EF4444' : '#FB923C')
      }
      .width('100%')

      Text(formatApprovalReason(item))
        .fontSize(11)
        .fontColor('#F1F5F9')
        .width('100%')
        .maxLines(2)

      Row({ space: 8 }) {
        Button(this.busyApprovalId === item.pending_id ? 'Signing...' : 'Approve')
          .fontSize(11)
          .backgroundColor('#16A34A')
          .fontColor('#FFFFFF')
          .enabled(this.busyApprovalId.length === 0 && approvalRemainingSeconds(item, this.nowMs) > 0)
          .layoutWeight(1)
          .onClick(() => this.approvePendingItem(item))
        Button('Dismiss')
          .fontSize(11)
          .backgroundColor('#334155')
          .fontColor('#FFFFFF')
          .enabled(this.busyApprovalId.length === 0)
          .onClick(() => this.dismissPendingItem(item))
      }
      .width('100%')
    }
    .width('100%')
    .padding(10)
    .backgroundColor('#23160B')
    .borderRadius(10)
    .border({ width: 1, color: '#EA580C' })
  }

  @Builder
  private MirrorTile(session: ActiveMirrorSession) {
    Column({ space: 8 }) {
      Row({ space: 8 }) {
        Column({ space: 2 }) {
          Row({ space: 6 }) {
            Circle({ width: 7, height: 7 })
              .fill(this.tileStatusDotColor(session))
            Text(session.deviceName)
              .fontSize(13)
              .fontWeight(FontWeight.Medium)
              .fontColor('#FFFFFF')
            if (this.activeSessionId === session.sessionId) {
              Text(this.isDesktopLayout ? 'FOCUSED • KB' : 'ACTIVE')
                .fontSize(9)
                .fontWeight(FontWeight.Bold)
                .fontColor('#93C5FD')
                .padding({ left: 6, right: 6, top: 2, bottom: 2 })
                .backgroundColor('#1E3A8A')
                .borderRadius(4)
            } else if (this.isDesktopLayout) {
              Text('Click to focus')
                .fontSize(9)
                .fontColor('#64748B')
            }
          }
          Text(this.tileSubtitle(session))
            .fontSize(10)
            .fontColor(session.wsStatus === 'stopped' ? '#F87171' : '#9AA4B2')
        }
        .alignItems(HorizontalAlign.Start)

        Blank()

        Button('Takeover')
          .fontSize(11)
          .backgroundColor('#DC2626')
          .fontColor('#FFFFFF')
          .onClick(() => {
            this.activeSessionId = session.sessionId;
            this.bridge.humanTakeoverJson(session.sessionId);
          })
        if (session.ownerKind === 'human') {
          Button('Release')
            .fontSize(11)
            .backgroundColor('#334155')
            .fontColor('#FFFFFF')
            .onClick(() => {
              this.bridge.releaseHumanControl(session.sessionId);
            })
        }
        Button('Close')
          .fontSize(11)
          .onClick(() => this.closeMirrorSession(session.sessionId))
      }
      .width('100%')

      if (this.pendingForSession(session.sessionId) !== undefined) {
        this.PendingApprovalCard(this.pendingForSession(session.sessionId) as PendingApproval)
      }

      XComponent({
        id: `mgo_mirror_${session.sessionId}`,
        type: XComponentType.SURFACE,
        libraryname: 'mgo_mobile_ffi',
      })
        .width('100%')
        .height(this.isDesktopLayout ? 460 : 280)
        .backgroundColor('#000000')
        .borderRadius(12)
        .focusable(true)
        .onAreaChange((_oldArea: Area, newArea: Area) => {
          this.updateSurfaceArea(session.sessionId, Number(newArea.width), Number(newArea.height));
        })
        .onTouch((event: TouchEvent) => this.handleSurfaceTouch(session, event))
        .onMouse((event: MouseEvent) => this.handleSurfaceMouse(session, event))
        .onAxisEvent((event: AxisEvent) => {
          const vertical = event.getVerticalAxisValue();
          this.handleSurfaceScroll(session, vertical);
        })
    }
    .padding(10)
    .backgroundColor(this.activeSessionId === session.sessionId ? '#171E2B' : '#14181F')
    .borderRadius(14)
    .border({
      width: this.activeSessionId === session.sessionId ? 2 : 1,
      color: this.activeSessionId === session.sessionId ? '#3B82F6' : '#232934',
    })
    .onClick(() => {
      this.activeSessionId = session.sessionId;
    })
  }

  @Builder
  private ControlSidebar() {
    Column({ space: 12 }) {
      Text('mgo')
        .fontSize(22)
        .fontWeight(FontWeight.Bold)
        .fontColor('#FFFFFF')
        .width('100%')

      Text(this.statusText)
        .fontSize(12)
        .fontColor('#9AA4B2')
        .width('100%')

      // Live "All Green Lights" readiness badge + collapsible onboarding wizard
      ReadinessStatusBadge({
        allGreen: this.readinessReport.all_green,
        greenCount: this.readinessReport.required_green_count,
        totalCount: this.readinessReport.required_total_count,
        nextStepText: this.nextReadinessHint(),
        expanded: this.showReadinessWizard,
        onToggleExpand: () => {
          this.showReadinessWizard = !this.showReadinessWizard;
          if (this.showReadinessWizard) {
            this.refreshReadiness();
          }
        },
      })

      if (this.showReadinessWizard) {
        ReadinessWizardCard({
          report: this.readinessReport,
          devModeConfirmed: this.devModeConfirmed,
          hdcConfirmed: this.hdcConfirmed,
          onToggleDevMode: () => {
            this.devModeConfirmed = !this.devModeConfirmed;
            this.rebuildReadinessReport();
          },
          onToggleHdc: () => {
            this.hdcConfirmed = !this.hdcConfirmed;
            this.rebuildReadinessReport();
          },
          onOpenSettings: (uri: string) => {
            const ctx = getContext(this) as common.UIAbilityContext;
            openHarmonySettings(ctx, uri);
          },
          onRefresh: () => {
            this.refreshDiscovery();
            this.refreshReadiness();
          },
          onDismiss: () => {
            this.showReadinessWizard = false;
          },
        })
      }

      Row({ space: 10 }) {
        Button('Refresh')
          .onClick(() => {
            this.refreshDiscovery();
            this.refreshReadiness();
          })

        Toggle({ type: ToggleType.Switch, isOn: this.selfBridgeEnabled })
          .onChange((isOn: boolean) => {
            this.selfBridgeEnabled = isOn;
            this.closeAllSessions();
            this.bridge.stop();
            this.bridge.start('HarmonyOS', isOn);
            this.baseUrl = this.bridge.baseUrl();
            this.refreshDiscovery();
            this.refreshReadiness();
          })
        Text('C3 Self-Bridge')
          .fontSize(12)
          .fontColor('#CBD5E1')
      }
      .width('100%')

      Text('Discovered LAN Peers')
        .fontSize(13)
        .fontWeight(FontWeight.Medium)
        .fontColor('#CBD5E1')
        .width('100%')

      ForEach(this.discoveredPeers, (peer: DiscoveredPeer) => {
        Row() {
          Column({ space: 2 }) {
            Text(peer.display_name).fontSize(13).fontColor('#FFFFFF')
            Text(`${peer.platform} • ${peer.peer_addr}`).fontSize(11).fontColor('#9AA4B2')
          }
          Blank()
          Button('Pair')
            .onClick(() => {
              this.pairingPeerUrl = peer.peer_addr;
            })
        }
        .width('100%')
        .padding(10)
        .backgroundColor('#161A20')
        .borderRadius(8)
      })

      if (this.pairingPeerUrl.length > 0) {
        Column({ space: 8 }) {
          Text(`Mutual-Consent Pairing (${this.pairingPeerUrl})`)
            .fontSize(12)
            .fontColor('#E2E8F0')
          TextInput({ placeholder: 'Pairing ID (UUID)', text: this.pairingIdInput })
            .onChange((val: string) => { this.pairingIdInput = val; })
          TextInput({ placeholder: '6-Digit Code', text: this.pairingCodeInput })
            .onChange((val: string) => { this.pairingCodeInput = val; })
          Row({ space: 8 }) {
            Button('Confirm')
              .onClick(() => {
                const res = this.bridge.pairConfirmJson(
                  this.pairingPeerUrl,
                  this.pairingIdInput,
                  this.pairingCodeInput,
                );
                this.statusText = `Pair result: ${res}`;
                this.pairingPeerUrl = '';
                this.refreshDiscovery();
              })
            Button('Cancel')
              .onClick(() => { this.pairingPeerUrl = ''; })
          }
        }
        .width('100%')
        .padding(12)
        .backgroundColor('#1E242D')
        .borderRadius(10)
      }

      Text('Devices (C3 Self & Paired)')
        .fontSize(13)
        .fontWeight(FontWeight.Medium)
        .fontColor('#CBD5E1')
        .width('100%')

      ForEach(this.devices, (dev: DeviceDescriptor) => {
        Row() {
          Column({ space: 2 }) {
            Text(dev.name).fontSize(13).fontColor('#FFFFFF')
            Text(`${dev.platform} • ${dev.state}`).fontSize(11).fontColor('#9AA4B2')
          }
          Blank()
          Button(dev.state === 'ready' ? 'Mirror' : dev.state)
            .enabled(dev.state === 'ready')
            .onClick(() => this.openMirrorSession(dev))
        }
        .width('100%')
        .padding(10)
        .backgroundColor('#161A20')
        .borderRadius(8)
      })
    }
  }

  @Builder
  private MirrorStage() {
    if (this.activeSessions.length === 0) {
      Column({ space: 8 }) {
        Text('Select a ready device to open a hardware-accelerated mirror')
          .fontSize(14)
          .fontColor('#9AA4B2')
        Text('Supports side-by-side multi-device mirroring, mouse click/drag/scroll, keyboard + clipboard input, high-risk approvals, and 0ms human preemption on HarmonyOS Desktop (2in1).')
          .fontSize(12)
          .fontColor('#64748B')
      }
      .width('100%')
      .height('100%')
      .justifyContent(FlexAlign.Center)
      .alignItems(HorizontalAlign.Center)
      .padding(24)
    } else if (this.isDesktopLayout) {
      // Multi-device side-by-side desktop grid on HarmonyOS PC / 2in1
      Column({ space: 10 }) {
        Grid() {
          ForEach(this.activeSessions, (session: ActiveMirrorSession) => {
            GridItem() {
              this.MirrorTile(session)
            }
          }, (s: ActiveMirrorSession) => s.sessionId)
        }
        .columnsTemplate(this.activeSessions.length === 1 ? '1fr' : '1fr 1fr')
        .columnsGap(14)
        .rowsGap(14)
        .width('100%')
        .layoutWeight(1)

        Text('2in1 Shortcuts: Ctrl/Meta+V Paste • Ctrl/Meta+H Home • Ctrl/Meta+T Takeover • Ctrl/Meta+R Release • Ctrl/Meta+Tab Switch Tile')
          .fontSize(11)
          .fontColor('#64748B')
          .width('100%')
      }
      .width('100%')
      .height('100%')
    } else {
      Column({ space: 12 }) {
        ForEach(this.activeSessions, (session: ActiveMirrorSession) => {
          this.MirrorTile(session)
        }, (s: ActiveMirrorSession) => s.sessionId)
      }
      .width('100%')
    }
  }

  build() {
    Stack() {
      if (this.isDesktopLayout) {
        Row({ space: 16 }) {
          Scroll() {
            this.ControlSidebar()
          }
          .width(340)
          .height('100%')

          Column() {
            this.MirrorStage()
          }
          .layoutWeight(1)
          .height('100%')
        }
        .width('100%')
        .height('100%')
        .padding(18)
        .backgroundColor('#0D0F12')
      } else {
        Scroll() {
          Column({ space: 14 }) {
            this.ControlSidebar()
            if (this.activeSessions.length > 0) {
              this.MirrorStage()
            }
          }
          .width('100%')
          .padding(16)
        }
        .width('100%')
        .height('100%')
        .backgroundColor('#0D0F12')
      }
    }
    .width('100%')
    .height('100%')
    .onAreaChange((_oldArea: Area, newArea: Area) => {
      this.isDesktopLayout = Number(newArea.width) >= 840;
    })
    .onKeyEvent((event: KeyEvent) => this.handleKeyEvent(event))
  }
}
