# iOS Direction C (`iOS -> iOS`) On-Device Self-Control Bridge

`IosSelfBackend` (`crates/mgo-backends/src/mobile_self.rs`) connects strictly over device loopback (`http://127.0.0.1:8187`, override via `MGO_IOS_SELF_URL`) to the clean-room MIT **`MgoRunnerServer`** XCUITest bridge already shipped in [`ios-runner/MgoRunnerUITests/MgoRunnerServer.swift`](../../ios-runner/MgoRunnerUITests/MgoRunnerServer.swift).

## Honest Platform Boundary (Developer Mode / Non-App-Store)

- **Standard App Store Sandbox**: iOS strictly prohibits background cross-app touch injection or system-wide screenshot capture from a regular sandboxed app. When `MgoRunnerServer` is not running on `127.0.0.1:8187`, `IosSelfBackend` reports `ConnectionState::Unavailable` (`touch: false`) and **fails closed** on every observe/control request.
- **Developer Mode XCUITest Loopback**: On a Developer Mode iPhone where the MIT `MgoRunnerServer` XCUITest runner is active on device loopback (`127.0.0.1:8187`), `IosSelfBackend` speaks the exact same HTTP/1.1 wire contract as Direction B2 (`GET /health`, `GET /screenshot`, `GET /tree`, `POST /tap`, `POST /swipe`, `POST /key`, `POST /text`, `POST /launch`).
- **Hardware Status**: Direction C2 (`iOS -> iOS`) is currently **code-implemented & deterministically verified over loopback**; physical on-device iOS-self hardware verification remains **unverified** (`0/1`).
