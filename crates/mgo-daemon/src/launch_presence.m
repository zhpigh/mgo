// No helper process, AppleScript, accessibility click or environment override
// is accepted as user presence. Use only the system biometric policy; no passcode
// fallback or reuse of a previous unlock. Unsupported, cancelled, timed-out and
// unavailable authentication all deny the request.
#import <LocalAuthentication/LocalAuthentication.h>
#import <dispatch/dispatch.h>
#import <AppKit/AppKit.h>
#import <unistd.h>

// This is the separate UI process, on its main thread. No Apple events,
// accessibility hooks or host input synthesis. A click is a request, not proof.
int mgo_stop_window(int fd, const uint8_t *binding, size_t length) {
    @autoreleasepool {
        NSApplication *app = [NSApplication sharedApplication];
        if (![app setActivationPolicy:NSApplicationActivationPolicyAccessory] || !NSScreen.mainScreen) return 0;
        [app finishLaunching];
        NSAlert *panel = [NSAlert new];
        panel.messageText = @"MGO: one pending USB app launch";
        panel.informativeText = @"Choose Stop to request release-only control. Confirm with Touch ID. A launch already sent cannot be undone.";
        [panel addButtonWithTitle:@"Stop AI launch"];
        [panel.buttons.firstObject setKeyEquivalent:@""];
        NSWindow *window = panel.window;
        window.level = NSFloatingWindowLevel;
        window.collectionBehavior = NSWindowCollectionBehaviorCanJoinAllSpaces;
        [window center];
        // The modal loop is servicing this window before advertising readiness.
        __block BOOL ready = NO;
        CFRunLoopPerformBlock(CFRunLoopGetCurrent(), (__bridge CFStringRef)NSModalPanelRunLoopMode, ^{
            ready = window.isVisible && (window.occlusionState & NSWindowOcclusionStateVisible) && write(fd, binding, length) == (ssize_t)length;
            if (!ready) [app abortModal];
        });
        return [panel runModal] == NSAlertFirstButtonReturn && ready;
    }
}

int mgo_confirm_launch(const char *reason) {
    @autoreleasepool {
        LAContext *ctx = [LAContext new];
        ctx.touchIDAuthenticationAllowableReuseDuration = 0;
        ctx.localizedFallbackTitle = @"";
        if (![ctx canEvaluatePolicy:LAPolicyDeviceOwnerAuthenticationWithBiometrics error:NULL]) return -1;
        dispatch_semaphore_t done = dispatch_semaphore_create(0);
        __block BOOL accepted = NO;
        [ctx evaluatePolicy:LAPolicyDeviceOwnerAuthenticationWithBiometrics
            localizedReason:[NSString stringWithUTF8String:reason]
            reply:^(BOOL ok, NSError *error) { accepted = ok && error == nil; dispatch_semaphore_signal(done); }];
        long wait = dispatch_semaphore_wait(done, dispatch_time(DISPATCH_TIME_NOW, 8 * NSEC_PER_SEC));
        [ctx invalidate];
        return wait == 0 && accepted;
    }
}
