# Agent guidance

- Treat the RSI plan as goals, not verified capability.
- Never use desktop coordinates or host pointer/keyboard APIs for device control.
- Android backend is read-only probe until explicit safe device tests are designed; do not perform message/account/data-changing tests.
- Default to synthetic/mock data. Never persist frame or free-text content; redact logs.
- Every action goes through daemon lease/fencing. Fail closed on ambiguity.
- Run `just check`; record exact SHA, versions, commands, outcomes and limitations in `evidence/`.
- Never claim L2+ without named-device evidence. iPhone/Harmony remain unverified.
