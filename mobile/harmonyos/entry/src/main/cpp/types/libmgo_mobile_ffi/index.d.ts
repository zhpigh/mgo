// SPDX-License-Identifier: Apache-2.0
// N-API TypeScript declarations matching crates/mgo-mobile-ffi/include/mgo_mobile.h.

export const mgoMobileStart: (configJson?: string) => number;
export const mgoMobileStop: (handle: number) => void;
export const mgoMobileBaseUrl: (handle: number) => string | null;
export const mgoMobileDiscoverPeersJson: (handle: number) => string;
export const mgoMobilePairConfirmJson: (handle: number, peerUrl: string, code: string) => string;
export const mgoMobileSendActionJson: (handle: number, sessionId: string, actionJson: string) => string;
export const mgoMobileHumanTakeoverJson: (handle: number, sessionId: string) => string;
