# ADR 0001: Phase 0 conservative Android scope

Status: accepted 2026-12-06

Android injection is deliberately not implemented until a dedicated device and safe test fixture are available. Tool discovery and mock-backed lease/fencing paths are implemented. This keeps the Phase 0 branch reviewable without claiming real-device control or performance. Future device tests must be read-only/synthetic and avoid accounts, messages, or data changes unless separately authorized.
