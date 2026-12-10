// SPDX-License-Identifier: Apache-2.0
//
// Ultra-thin HarmonyOS ArkUI page using hardware XComponent surface + libmgo_mobile_ffi.so
// + Direction C3 MgoSelfBridgeExtension loopback status & 0ms touch preemption.

import { DeviceDescriptor, DiscoveredPeer, MgoNativeBridge } from '../bridge/MgoNativeBridge';
import { DEFAULT_HARMONY_SELF_PORT } from '../../../../../MgoSelfBridgeExtension';

@Entry
@Component
struct Index {
  private bridge: MgoNativeBridge = new MgoNativeBridge();
  private xComponentController: XComponentController = new XComponentController();

  @State statusText: string = 'Starting embedded Rust core...';
  @State baseUrl: string = '';
  @State discoveredPeers: DiscoveredPeer[] = [];
  @State devices: DeviceDescriptor[] = [];
  @State selfBridgeEnabled: boolean = true;

  @State pairingPeerUrl: string = '';
  @State pairingIdInput: string = '';
  @State pairingCodeInput: string = '';
  @State activeSessionId: string = '';
  @State targetWidth: number = 1080;
  @State targetHeight: number = 2340;
  @State surfaceWidth: number = 360;
  @State surfaceHeight: number = 640;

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

  private handleSurfaceTouch(event: TouchEvent): void {
    if (this.activeSessionId.length === 0 || event.touches.length === 0) {
      return;
    }
    const touch = event.touches[0];
    let evtType = 'pointer_move';
    if (event.type === TouchType.Down) {
      evtType = 'pointer_down';
    } else if (event.type === TouchType.Up || event.type === TouchType.Cancel) {
      evtType = 'pointer_up';
    }
    const nx = Math.max(0, Math.min(1, touch.x / Math.max(1, this.surfaceWidth)));
    const ny = Math.max(0, Math.min(1, touch.y / Math.max(1, this.surfaceHeight)));
    const tx = Math.round(nx * this.targetWidth);
    const ty = Math.round(ny * this.targetHeight);
    this.bridge.sendActionJson(
      this.activeSessionId,
      JSON.stringify({ type: evtType, x: tx, y: ty }),
    );
  }

  build() {
    Stack() {
      Column({ space: 12 }) {
        Text('mgo')
          .fontSize(24)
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

        // Hardware-decoded live mirror XComponent surface (native OH_NativeXComponent / AVCodec)
        XComponent({
          id: 'mgo_mirror_surface',
          type: XComponentType.SURFACE,
          libraryname: 'mgo_mobile_ffi',
          controller: this.xComponentController,
        })
          .width('100%')
          .height(260)
          .backgroundColor('#000000')
          .borderRadius(12)
          .onAreaChange((_oldArea: Area, newArea: Area) => {
            this.surfaceWidth = Number(newArea.width);
            this.surfaceHeight = Number(newArea.height);
          })
          .onTouch((event: TouchEvent) => this.handleSurfaceTouch(event))

        if (this.activeSessionId.length > 0) {
          Button('0ms Human Takeover')
            .backgroundColor('#DC2626')
            .fontColor('#FFFFFF')
            .onClick(() => {
              this.bridge.humanTakeoverJson(this.activeSessionId);
            })
        }

        Text('Discovered LAN Peers')
          .fontSize(14)
          .fontWeight(FontWeight.Medium)
          .fontColor('#CBD5E1')
          .width('100%')

        ForEach(this.discoveredPeers, (peer: DiscoveredPeer) => {
          Row() {
            Column({ space: 2 }) {
              Text(peer.display_name).fontSize(14).fontColor('#FFFFFF')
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
          .fontSize(14)
          .fontWeight(FontWeight.Medium)
          .fontColor('#CBD5E1')
          .width('100%')

        ForEach(this.devices, (dev: DeviceDescriptor) => {
          Row() {
            Column({ space: 2 }) {
              Text(dev.name).fontSize(14).fontColor('#FFFFFF')
              Text(`${dev.platform} • ${dev.state}`).fontSize(11).fontColor('#9AA4B2')
            }
            Blank()
            Text(dev.state)
              .fontSize(11)
              .fontColor(dev.state === 'ready' ? '#4ADE80' : '#94A3B8')
          }
          .width('100%')
          .padding(10)
          .backgroundColor('#161A20')
          .borderRadius(8)
        })
      }
      .width('100%')
      .height('100%')
      .padding(16)
      .backgroundColor('#0D0F12')
    }
    .width('100%')
    .height('100%')
  }
}
