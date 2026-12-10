// SPDX-License-Identifier: Apache-2.0
//
// Ultra-thin HarmonyOS ArkUI shell adapting seamlessly across Phone, Tablet, and
// HarmonyOS Desktop / PC (2in1):
// - Hardware XComponent mirror surface(s) backed by libmgo_mobile_ffi.so
// - Responsive layout: multi-device side-by-side grid on 2in1 / desktop (>= 840vp),
//   compact vertical layout on phone screens
// - Full 0ms human preemption via touch (onTouch), desktop mouse hover/click/drag/scroll
//   (onMouse + onAxisEvent), and physical keyboard (onKeyEvent)
// - Real loopback session lifecycle (POST / DELETE /api/v2/sessions) wiring activeSessionId
// - Direction C3 MgoSelfBridgeExtension loopback toggle (127.0.0.1:17333)

import http from '@ohos.net.http';
import { DeviceDescriptor, DiscoveredPeer, MgoNativeBridge } from '../bridge/MgoNativeBridge';
import { DEFAULT_HARMONY_SELF_PORT } from '../../../../../MgoSelfBridgeExtension';

interface ActiveMirrorSession {
  sessionId: string;
  deviceId: string;
  deviceName: string;
  targetWidth: number;
  targetHeight: number;
  surfaceWidth: number;
  surfaceHeight: number;
}

interface SessionCreateResponse {
  session_id: string;
}

@Entry
@Component
struct Index {
  private bridge: MgoNativeBridge = new MgoNativeBridge();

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
  @State isDesktopLayout: boolean = false;
  @State mouseDragging: boolean = false;

  aboutToAppear(): void {
    const ok = this.bridge.start('HarmonyOS', this.selfBridgeEnabled);
    this.baseUrl = this.bridge.baseUrl();
    this.statusText = ok
      ? `Loopback core ready at ${this.baseUrl} (C3 bridge: 127.0.0.1:${DEFAULT_HARMONY_SELF_PORT})`
      : 'Failed to start libmgo_mobile_ffi.so';
    if (ok) {
      this.refreshDiscovery();
    }
  }

  aboutToDisappear(): void {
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
        if (err || data.responseCode < 200 || data.responseCode >= 300) {
          this.statusText = `Failed to open session for ${dev.name}`;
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
            };
            this.activeSessions = [...this.activeSessions, entry];
            this.activeSessionId = entry.sessionId;
            this.statusText = `Mirroring ${dev.name} (${entry.sessionId.slice(0, 8)})`;
          }
        } catch {
          this.statusText = `Malformed session response for ${dev.name}`;
        }
      },
    );
  }

  private closeMirrorSession(sessionId: string): void {
    this.activeSessions = this.activeSessions.filter(
      (s: ActiveMirrorSession) => s.sessionId !== sessionId,
    );
    if (this.activeSessionId === sessionId) {
      this.activeSessionId =
        this.activeSessions.length > 0 ? this.activeSessions[0].sessionId : '';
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
    for (const s of sessions) {
      this.closeMirrorSession(s.sessionId);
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
      };
    });
  }

  private mapCoords(session: ActiveMirrorSession, localX: number, localY: number): [number, number] {
    const nx = Math.max(0, Math.min(1, localX / Math.max(1, session.surfaceWidth)));
    const ny = Math.max(0, Math.min(1, localY / Math.max(1, session.surfaceHeight)));
    return [Math.round(nx * session.targetWidth), Math.round(ny * session.targetHeight)];
  }

  private dispatchPointer(session: ActiveMirrorSession, evtType: string, localX: number, localY: number): void {
    this.activeSessionId = session.sessionId;
    const coords = this.mapCoords(session, localX, localY);
    this.bridge.sendActionJson(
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
    this.bridge.sendActionJson(session.sessionId, JSON.stringify({ type: 'pointer_down', x: cx, y: cy }));
    this.bridge.sendActionJson(
      session.sessionId,
      JSON.stringify({ type: 'pointer_move', x: cx, y: Math.max(0, Math.min(session.targetHeight, cy - dy)) }),
    );
    this.bridge.sendActionJson(
      session.sessionId,
      JSON.stringify({ type: 'pointer_up', x: cx, y: Math.max(0, Math.min(session.targetHeight, cy - dy)) }),
    );
  }

  // HarmonyOS Desktop / PC (2in1) physical keyboard input -> 0ms human key_press event
  private handleKeyEvent(event: KeyEvent): void {
    if (event.type !== KeyType.Down || this.activeSessionId.length === 0) {
      return;
    }
    const keyName = event.keyText && event.keyText.length > 0
      ? event.keyText
      : `keycode_${event.keyCode}`;
    this.bridge.sendActionJson(
      this.activeSessionId,
      JSON.stringify({ type: 'key_press', key: keyName }),
    );
  }

  @Builder
  private MirrorTile(session: ActiveMirrorSession) {
    Column({ space: 6 }) {
      Row({ space: 8 }) {
        Text(session.deviceName)
          .fontSize(13)
          .fontWeight(FontWeight.Medium)
          .fontColor('#FFFFFF')
        Blank()
        Button('Takeover')
          .fontSize(11)
          .backgroundColor('#DC2626')
          .fontColor('#FFFFFF')
          .onClick(() => {
            this.bridge.humanTakeoverJson(session.sessionId);
          })
        Button('Close')
          .fontSize(11)
          .onClick(() => this.closeMirrorSession(session.sessionId))
      }
      .width('100%')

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
    .backgroundColor('#14181F')
    .borderRadius(14)
    .border({
      width: this.activeSessionId === session.sessionId ? 1.5 : 1,
      color: this.activeSessionId === session.sessionId ? '#3B82F6' : '#232934',
    })
  }

  @Builder
  private ControlSidebar() {
    Column({ space: 12 }) {
      Text(this.isDesktopLayout ? 'mgo • HarmonyOS Desktop' : 'mgo')
        .fontSize(22)
        .fontWeight(FontWeight.Bold)
        .fontColor('#FFFFFF')
        .width('100%')

      Text(this.statusText)
        .fontSize(12)
        .fontColor('#9AA4B2')
        .width('100%')

      Row({ space: 10 }) {
        Button('Refresh')
          .onClick(() => this.refreshDiscovery())

        Toggle({ type: ToggleType.Switch, isOn: this.selfBridgeEnabled })
          .onChange((isOn: boolean) => {
            this.selfBridgeEnabled = isOn;
            this.closeAllSessions();
            this.bridge.stop();
            this.bridge.start('HarmonyOS', isOn);
            this.baseUrl = this.bridge.baseUrl();
            this.refreshDiscovery();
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
        Text('Supports side-by-side multi-device mirroring, mouse click/drag/scroll, keyboard input, and 0ms human preemption on HarmonyOS Desktop (2in1).')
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
