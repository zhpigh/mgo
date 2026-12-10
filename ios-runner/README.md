# mgo iOS XCUITest Runner (`ios-runner`)

Clean-room MIT/Apache-2.0 Apple XCUITest device-level control runner for `mgo` (`B2: macOS -> iOS`).

- **Zero third-party dependencies**: uses only Apple `XCTest`, `UIKit`, `Foundation`, and `Network.framework`.
- **Transport**: binds strictly to device loopback `127.0.0.1:8187` (override port via `MGO_RUNNER_PORT`) and rejects any non-loopback peer; macOS connects over USB via `/var/run/usbmuxd`.
- **Privacy**: never persists screenshots or typed/UI text to disk.

## Endpoints

- `GET /health` — runner readiness, screen point/pixel dimensions, Retina scale, active bundle ID
- `GET /screenshot` — raw PNG frame from `XCUIScreen.main.screenshot()`
- `GET /tree` — structured accessibility hierarchy from `XCUIElementSnapshot`
- `POST /tap` — `{"x", "y", "frame_width"?, "frame_height"?}`
- `POST /swipe` — `{"x1", "y1", "x2", "y2", "duration_ms"?, "frame_width"?, "frame_height"?}`
- `POST /key` — `{"key": "home" | "back" | "volume_up" | "volume_down"}`
- `POST /text` — `{"text": "..."}`
- `POST /launch` — `{"bundle_id": "..."}` (generic `XCUIApplication(bundleIdentifier:).activate()`, zero app hardcoding)
- `POST /shutdown` — cleanly stops the runner test loop

## Build & Run on a Connected iPhone (macOS + Xcode)

```bash
cd ios-runner
# Regenerate Xcode project if project.yml changed (optional; MgoIosRunner.xcodeproj is committed):
xcodegen generate

# Build & sign with your Apple Development Team ID:
xcodebuild build-for-testing \
  -project MgoIosRunner.xcodeproj \
  -scheme MgoRunnerUITests \
  -destination "id=<IPHONE_UDID>" \
  DEVELOPMENT_TEAM=<YOUR_TEAM_ID> \
  MGO_HOST_BUNDLE_ID=com.<your-org>.mgo.iosrunner.host \
  MGO_RUNNER_BUNDLE_ID=com.<your-org>.mgo.iosrunner.uitests \
  -allowProvisioningUpdates \
  -derivedDataPath /tmp/mgo-ios-runner-dd

# Start the runner on the connected iPhone:
xcodebuild test-without-building \
  -project MgoIosRunner.xcodeproj \
  -scheme MgoRunnerUITests \
  -destination "id=<IPHONE_UDID>" \
  -derivedDataPath /tmp/mgo-ios-runner-dd \
  -only-testing:MgoRunnerUITests/MgoRunnerServerTests/testRunMgoControlServer
```

Once running, `mgo daemon` automatically detects the runner over `/var/run/usbmuxd` (or `MGO_IOS_RUNNER_URL` if set) and pairs it with the native macOS CoreMediaIO USB video stream (`mgo-ios-capture`).
