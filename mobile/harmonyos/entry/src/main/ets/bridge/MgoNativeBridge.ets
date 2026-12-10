// SPDX-License-Identifier: Apache-2.0
//
// Ultra-thin ArkTS N-API bridge wrapping libmgo_mobile_ffi.so (crates/mgo-mobile-ffi)
// and wiring the existing Direction C3 MgoSelfBridgeExtension loopback contract.

import mgoNative from 'libmgo_mobile_ffi.so';
import { DEFAULT_HARMONY_SELF_PORT } from '../../../../../MgoSelfBridgeExtension';

export interface DiscoveredPeer {
  node_id: string;
  display_name: string;
  platform: string;
  peer_addr: string;
  protocol_version: number;
  identity_pubkey_hex: string;
  last_seen_ms: number;
}

export interface DeviceDescriptor {
  id: string;
  name: string;
  platform: string;
  target_kind: string;
  state: string;
  width: number;
  height: number;
  detail?: string;
}

export interface DiscoverSnapshot {
  ok: boolean;
  base_url?: string;
  discovered_peers?: DiscoveredPeer[];
  devices?: DeviceDescriptor[];
  code?: string;
  error?: string;
}

export class MgoNativeBridge {
  private handle: number = 0;

  start(nodeName: string = 'HarmonyOS', enableSelfBridge: boolean = true): boolean {
    if (this.handle !== 0) {
      return true;
    }
    const cfg: Record<string, Object> = {
      'bind_addr': '127.0.0.1:0',
      'mock': false,
      'node_name': nodeName,
      'platform': 'harmony_os',
      'enable_lan_discovery': true,
    };
    if (enableSelfBridge) {
      cfg['harmony_self_addr'] = `127.0.0.1:${DEFAULT_HARMONY_SELF_PORT}`;
    }
    const ptr = mgoNative.mgoMobileStart(JSON.stringify(cfg));
    if (ptr === 0) {
      return false;
    }
    this.handle = ptr;
    return true;
  }

  stop(): void {
    if (this.handle !== 0) {
      const h = this.handle;
      this.handle = 0;
      mgoNative.mgoMobileStop(h);
    }
  }

  baseUrl(): string {
    if (this.handle === 0) {
      return '';
    }
    return mgoNative.mgoMobileBaseUrl(this.handle) ?? '';
  }

  discoverSnapshot(): DiscoverSnapshot {
    if (this.handle === 0) {
      return { ok: false, code: 'DEVICE_UNAVAILABLE', error: 'engine not running' };
    }
    try {
      return JSON.parse(mgoNative.mgoMobileDiscoverPeersJson(this.handle)) as DiscoverSnapshot;
    } catch {
      return { ok: false, code: 'INTERNAL', error: 'invalid discover JSON' };
    }
  }

  pairConfirmJson(peerUrl: string, pairingId: string, sixDigitCode: string): string {
    if (this.handle === 0) {
      return '{"ok":false,"code":"DEVICE_UNAVAILABLE","error":"engine not running"}';
    }
    const payload = pairingId.trim().length > 0 ? `${pairingId.trim()}:${sixDigitCode.trim()}` : sixDigitCode.trim();
    return mgoNative.mgoMobilePairConfirmJson(this.handle, peerUrl, payload);
  }

  sendActionJson(sessionId: string, actionJson: string): string {
    if (this.handle === 0) {
      return '{"ok":false,"code":"DEVICE_UNAVAILABLE","error":"engine not running"}';
    }
    return mgoNative.mgoMobileSendActionJson(this.handle, sessionId, actionJson);
  }

  humanTakeoverJson(sessionId: string): string {
    if (this.handle === 0) {
      return '{"ok":false,"code":"DEVICE_UNAVAILABLE","error":"engine not running"}';
    }
    return mgoNative.mgoMobileHumanTakeoverJson(this.handle, sessionId);
  }
}
