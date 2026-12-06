# Reproducible device checks

Prerequisites: dedicated Android test device, Android platform-tools, scrcpy, model/OS/build recorded in evidence. Run only read-only probes:

```sh
adb devices -l
adb shell getprop ro.product.model
adb shell getprop ro.build.version.release
adb shell getprop ro.build.version.sdk
adb shell getprop ro.build.fingerprint
scrcpy --version
adb version
```

No input/stream/takeover test is currently authorized or implemented. Do not connect personal messaging/account sessions or run destructive tests. Record unavailable probes as unavailable; never infer support from tool presence.
