# Device/tool probe

- Date: 2026-12-05
- Checkout before implementation: `1b10bbe5661cf3290ed180b661acf9483dd52b1a`
- Host: macOS Darwin 24.6.0 (arm64)
- Probe command: `command -v adb; command -v scrcpy; command -v emulator; gh auth status`
- Result: no path output for `adb`, `scrcpy`, or `emulator`; GitHub CLI authenticated (not a device capability).
- No physical Android device has been established or tested. Device model, OS/build, backend version: unavailable.
- No emulator, account, message, or data-changing tests were run.
- Safe to reproduce: install Android platform tools and scrcpy, connect a dedicated test device, then run `adb devices -l` and collect model/build properties without interacting with accounts or app data. Do not report this as input/stream verification.
