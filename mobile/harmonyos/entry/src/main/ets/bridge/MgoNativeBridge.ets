// SPDX-License-Identifier: Apache-2.0
//
// Ultra-thin ArkTS N-API bridge wrapping libmgo_mobile_ffi.so (crates/mgo-mobile-ffi),
// wiring the Direction C3 MgoSelfBridgeExtension loopback contract, server-signed
// high-risk approval REST helpers, and bounded exponential-backoff Mirror WebSocket client.

import http from '@ohos.net.http';
import socket from '@ohos.net.socket';
import webSocket from '@ohos.net.webSocket';
import mgoNative from 'libmgo_mobile_ffi.so';
import { DEFAULT_HARMONY_SELF_PORT } from '../../../../../MgoSelfBridgeExtension';

export const MAX_HUMAN_TEXT_BYTES: number = 4096;
export const WS_RECONNECT_BACKOFF_MS: number[] = [500, 1000, 2000, 4000, 5000];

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

export interface PendingApproval {
  pending_id: string;
  session_id: string;
  device_id: string;
  app_id?: string;
  action_kind: string;
  payload_digest: string;
  reason?: string;
  created_at_ms: number;
  expires_at_ms: number;
}

export interface MirrorStreamState {
  status: 'connecting' | 'connected' | 'reconnecting' | 'stopped';
  ownerKind: string;
  fenceEpoch: number;
  terminalReason: string;
}

export interface MirrorWsCallbacks {
  onState: (state: MirrorStreamState) => void;
  onInit?: (width: number, height: number) => void;
  onBinaryFrame?: (payload: ArrayBuffer) => void;
}

interface WsControlOwner {
  kind?: string;
}

interface WsControlMessage {
  type?: string;
  width?: number;
  height?: number;
  owner?: WsControlOwner;
  fence_epoch?: number;
  code?: string;
  error?: string;
}

export function formatApprovalReason(item: PendingApproval): string {
  if (item.reason !== undefined && item.reason.trim().length > 0) {
    return item.reason.trim();
  }
  const shortDigest = item.payload_digest.slice(0, 12);
  if (item.app_id !== undefined && item.app_id.trim().length > 0) {
    return `High-risk action in ${item.app_id} • digest ${shortDigest}…`;
  }
  return `High-risk action requires human approval • digest ${shortDigest}…`;
}

export function approvalRemainingSeconds(item: PendingApproval, nowMs: number): number {
  if (item.expires_at_ms <= nowMs) {
    return 0;
  }
  return Math.max(0, Math.ceil((item.expires_at_ms - nowMs) / 1000));
}

/**
 * Strips NUL characters and bounds UTF-8 byte length to `maxBytes` (default 4096)
 * so pasted clipboard text always satisfies `mgo-daemon`'s `MAX_HUMAN_TEXT_BYTES`.
 */
export function truncateUtf8Bytes(input: string, maxBytes: number = MAX_HUMAN_TEXT_BYTES): string {
  const clean = input.replace(/\0/g, '');
  let bytes = 0;
  let end = 0;
  while (end < clean.length) {
    const cp = clean.codePointAt(end);
    if (cp === undefined) {
      break;
    }
    const charBytes = cp <= 0x7F ? 1 : (cp <= 0x7FF ? 2 : (cp <= 0xFFFF ? 3 : 4));
    if (bytes + charBytes > maxBytes) {
      break;
    }
    bytes += charBytes;
    end += cp > 0xFFFF ? 2 : 1;
  }
  return clean.slice(0, end);
}

export function classifyWsTerminalError(code: number | undefined, message: string): string | null {
  if (code === 403) {
    return 'PEER_REVOKED (HTTP 403)';
  }
  if (code === 404) {
    return 'Session closed (HTTP 404)';
  }
  if (code === 4003) {
    return 'PEER_REVOKED';
  }
  const upper = message.toUpperCase();
  if (upper.includes('PEER_REVOKED')) {
    return 'PEER_REVOKED';
  }
  if (upper.includes('HTTP 403') || upper.includes('STATUS 403') || upper.includes('FORBIDDEN')) {
    return 'PEER_REVOKED (403)';
  }
  return null;
}

/**
 * Bounded exponential-backoff Mirror WebSocket client (`500ms -> 1s -> 2s -> 4s -> 5s`).
 * Stops immediately with 0 retries on `403`, `404`, WS close `4003`, `PEER_REVOKED`,
 * explicit `close()`, or page teardown (`aboutToDisappear`).
 */
export class MirrorWebSocketClient {
  private readonly baseUrl: string;
  private readonly sessionId: string;
  private readonly callbacks: MirrorWsCallbacks;

  private ws: webSocket.WebSocket | null = null;
  private isOpen: boolean = false;
  private disposed: boolean = false;
  private generation: number = 0;
  private backoffIndex: number = 0;
  private reconnectTimer: number = -1;
  private ownerKind: string = 'idle';
  private fenceEpoch: number = 1;

  constructor(baseUrl: string, sessionId: string, callbacks: MirrorWsCallbacks) {
    this.baseUrl = baseUrl;
    this.sessionId = sessionId;
    this.callbacks = callbacks;
  }

  connect(): void {
    if (this.disposed) {
      return;
    }
    this.backoffIndex = 0;
    this.generation += 1;
    this.openAttempt(this.generation);
  }

  sendTextJson(payload: string): boolean {
    if (this.disposed || !this.isOpen || this.ws === null) {
      return false;
    }
    try {
      this.ws.send(payload);
      return true;
    } catch {
      return false;
    }
  }

  close(): void {
    this.disposed = true;
    this.generation += 1;
    this.isOpen = false;
    if (this.reconnectTimer !== -1) {
      clearTimeout(this.reconnectTimer);
      this.reconnectTimer = -1;
    }
    if (this.ws !== null) {
      const sock = this.ws;
      this.ws = null;
      try {
        sock.close();
      } catch {
        // Ignore teardown errors.
      }
    }
  }

  private openAttempt(gen: number): void {
    if (this.disposed || this.generation !== gen) {
      return;
    }
    const wsBase = this.baseUrl
      .replace(/^https:\/\//i, 'wss://')
      .replace(/^http:\/\//i, 'ws://');
    const url = `${wsBase}/ws/v2/sessions/${this.sessionId}/mirror`;

    this.callbacks.onState({
      status: this.backoffIndex === 0 ? 'connecting' : 'reconnecting',
      ownerKind: this.ownerKind,
      fenceEpoch: this.fenceEpoch,
      terminalReason: '',
    });

    const sock = webSocket.createWebSocket();
    this.ws = sock;
    this.isOpen = false;

    sock.on('open', () => {
      if (this.disposed || this.generation !== gen) {
        try {
          sock.close();
        } catch {
          // Ignore stale close.
        }
        return;
      }
      this.isOpen = true;
      this.backoffIndex = 0;
      this.callbacks.onState({
        status: 'connected',
        ownerKind: this.ownerKind,
        fenceEpoch: this.fenceEpoch,
        terminalReason: '',
      });
    });

    sock.on('message', (_err, value: string | ArrayBuffer) => {
      if (this.disposed || this.generation !== gen) {
        return;
      }
      if (typeof value === 'string') {
        this.handleTextFrame(gen, value);
      } else if (this.callbacks.onBinaryFrame !== undefined) {
        this.callbacks.onBinaryFrame(value);
      }
    });

    sock.on('close', (_err, value) => {
      const reason = value?.reason ? String(value.reason) : '';
      const code = value?.code;
      const terminal = classifyWsTerminalError(code, reason);
      this.handleDisconnect(gen, terminal);
    });

    sock.on('error', (err) => {
      const msg = err?.message ? String(err.message) : '';
      const code = err?.code;
      const terminal = classifyWsTerminalError(code, msg);
      this.handleDisconnect(gen, terminal);
    });

    sock.connect(url, (err) => {
      if (err) {
        const msg = err.message ? String(err.message) : '';
        const terminal = classifyWsTerminalError(err.code, msg);
        this.handleDisconnect(gen, terminal);
      }
    });
  }

  private handleTextFrame(gen: number, raw: string): void {
    if (raw.toUpperCase().includes('PEER_REVOKED')) {
      this.handleDisconnect(gen, 'PEER_REVOKED');
      return;
    }
    try {
      const msg = JSON.parse(raw) as WsControlMessage;
      if (msg.code === 'PEER_REVOKED') {
        this.handleDisconnect(gen, 'PEER_REVOKED');
        return;
      }
      if (msg.type === 'init') {
        this.backoffIndex = 0;
        const w = msg.width ?? 0;
        const h = msg.height ?? 0;
        if (w > 0 && h > 0 && this.callbacks.onInit !== undefined) {
          this.callbacks.onInit(w, h);
        }
      }
      if (msg.owner?.kind && msg.owner.kind.length > 0) {
        this.ownerKind = msg.owner.kind;
      }
      if (msg.fence_epoch !== undefined && msg.fence_epoch >= 0) {
        this.fenceEpoch = msg.fence_epoch;
      }
      this.callbacks.onState({
        status: 'connected',
        ownerKind: this.ownerKind,
        fenceEpoch: this.fenceEpoch,
        terminalReason: '',
      });
    } catch {
      // Ignore non-JSON control text.
    }
  }

  private handleDisconnect(gen: number, terminalReason: string | null): void {
    if (this.disposed || this.generation !== gen) {
      return;
    }
    this.isOpen = false;
    this.generation += 1;
    const nextGen = this.generation;

    if (this.ws !== null) {
      const old = this.ws;
      this.ws = null;
      try {
        old.close();
      } catch {
        // Ignore close errors.
      }
    }

    if (terminalReason !== null) {
      // Fail closed: 0 retries on 403 / PEER_REVOKED / closed session.
      this.disposed = true;
      this.callbacks.onState({
        status: 'stopped',
        ownerKind: this.ownerKind,
        fenceEpoch: this.fenceEpoch,
        terminalReason,
      });
      return;
    }

    const idx = Math.min(this.backoffIndex, WS_RECONNECT_BACKOFF_MS.length - 1);
    const delayMs = WS_RECONNECT_BACKOFF_MS[idx];
    if (this.backoffIndex + 1 < WS_RECONNECT_BACKOFF_MS.length) {
      this.backoffIndex += 1;
    }

    this.callbacks.onState({
      status: 'reconnecting',
      ownerKind: this.ownerKind,
      fenceEpoch: this.fenceEpoch,
      terminalReason: '',
    });

    if (this.reconnectTimer !== -1) {
      clearTimeout(this.reconnectTimer);
    }
    this.reconnectTimer = setTimeout(() => {
      this.reconnectTimer = -1;
      if (!this.disposed && this.generation === nextGen) {
        this.openAttempt(nextGen);
      }
    }, delayMs);
  }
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

  fetchPendingApprovals(sessionId?: string): Promise<PendingApproval[]> {
    const base = this.baseUrl();
    if (base.length === 0) {
      return Promise.resolve([]);
    }
    const query = sessionId && sessionId.length > 0
      ? `?session_id=${encodeURIComponent(sessionId)}`
      : '';
    return new Promise<PendingApproval[]>((resolve) => {
      const client = http.createHttp();
      client.request(
        `${base}/api/v2/approvals/pending${query}`,
        {
          method: http.RequestMethod.GET,
          connectTimeout: 3000,
          readTimeout: 3000,
        },
        (err, data) => {
          client.destroy();
          if (err || data.responseCode < 200 || data.responseCode >= 300) {
            resolve([]);
            return;
          }
          try {
            const parsed = JSON.parse(String(data.result)) as PendingApproval[];
            resolve(Array.isArray(parsed) ? parsed : []);
          } catch {
            resolve([]);
          }
        },
      );
    });
  }

  approvePending(
    sessionId: string,
    pendingId: string,
    approver: string = 'harmonyos-shell',
  ): Promise<boolean> {
    const base = this.baseUrl();
    if (base.length === 0) {
      return Promise.resolve(false);
    }
    return new Promise<boolean>((resolve) => {
      const client = http.createHttp();
      client.request(
        `${base}/api/v2/sessions/${sessionId}/human/approve`,
        {
          method: http.RequestMethod.POST,
          header: { 'Content-Type': 'application/json' },
          extraData: JSON.stringify({
            pending_id: pendingId,
            approver,
          }),
          connectTimeout: 3000,
          readTimeout: 5000,
        },
        (err, data) => {
          client.destroy();
          resolve(!err && data.responseCode >= 200 && data.responseCode < 300);
        },
      );
    });
  }

  dismissPendingApproval(pendingId: string): Promise<boolean> {
    const base = this.baseUrl();
    if (base.length === 0) {
      return Promise.resolve(false);
    }
    return new Promise<boolean>((resolve) => {
      const client = http.createHttp();
      client.request(
        `${base}/api/v2/approvals/pending/${pendingId}`,
        {
          method: http.RequestMethod.DELETE,
          connectTimeout: 3000,
          readTimeout: 3000,
        },
        (err, data) => {
          client.destroy();
          resolve(!err && data.responseCode >= 200 && data.responseCode < 300);
        },
      );
    });
  }

  releaseHumanControl(sessionId: string): Promise<boolean> {
    const base = this.baseUrl();
    if (base.length === 0) {
      return Promise.resolve(false);
    }
    return new Promise<boolean>((resolve) => {
      const client = http.createHttp();
      client.request(
        `${base}/api/v2/sessions/${sessionId}/human/release`,
        {
          method: http.RequestMethod.POST,
          connectTimeout: 3000,
          readTimeout: 3000,
        },
        (err, data) => {
          client.destroy();
          resolve(!err && data.responseCode >= 200 && data.responseCode < 300);
        },
      );
    });
  }

  /** Probes embedded Rust loopback core health (`GET /api/v2/health`). */
  probeLoopbackHealth(): Promise<boolean> {
    const base = this.baseUrl();
    if (base.length === 0) {
      return Promise.resolve(false);
    }
    return new Promise<boolean>((resolve) => {
      const client = http.createHttp();
      client.request(
        `${base}/api/v2/health`,
        {
          method: http.RequestMethod.GET,
          connectTimeout: 1200,
          readTimeout: 1200,
        },
        (err, data) => {
          client.destroy();
          resolve(!err && data.responseCode >= 200 && data.responseCode < 300);
        },
      );
    });
  }

  /**
   * Probes Direction C3 local Accessibility self-bridge loopback endpoint over raw TCP
   * JSON-line (`{"op":"health"}\n` on `127.0.0.1:17333`), matching MgoSelfBridgeExtension.ets.
   */
  probeSelfBridgeHealth(): Promise<boolean> {
    return new Promise<boolean>((resolve) => {
      let settled: boolean = false;
      let buffer: string = '';
      const tcp = socket.constructTCPSocketInstance();

      let timerId: number = -1;
      const finish = (ok: boolean): void => {
        if (settled) {
          return;
        }
        settled = true;
        if (timerId !== -1) {
          clearTimeout(timerId);
          timerId = -1;
        }
        try {
          tcp.off('message');
          tcp.off('error');
          tcp.off('close');
          tcp.close().catch(() => {});
        } catch {
          // Ignore teardown errors on already-closed socket.
        }
        resolve(ok);
      };

      timerId = setTimeout(() => finish(false), 800);

      tcp.on('message', (info: socket.SocketMessageInfo) => {
        if (settled) {
          return;
        }
        const bytes = new Uint8Array(info.message);
        for (let i = 0; i < bytes.length; i++) {
          buffer += String.fromCharCode(bytes[i]);
        }
        const newlineIdx = buffer.indexOf('\n');
        const line = (newlineIdx >= 0 ? buffer.slice(0, newlineIdx) : buffer).trim();
        if (newlineIdx >= 0 || line.endsWith('}')) {
          try {
            const parsed = JSON.parse(line) as Record<string, Object>;
            finish(parsed['ok'] === true);
          } catch {
            finish(false);
          }
        }
      });

      tcp.on('error', () => finish(false));
      tcp.on('close', () => finish(false));

      tcp.connect({
        address: {
          address: '127.0.0.1',
          port: DEFAULT_HARMONY_SELF_PORT,
          family: 1,
        },
        timeout: 800,
      }).then(() => {
        if (settled) {
          return;
        }
        tcp.send({ data: '{"op":"health"}\n' }).catch(() => finish(false));
      }).catch(() => {
        finish(false);
      });
    });
  }
}
