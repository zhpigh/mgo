// Native AppKit presentation for the mgo phone mirror.
//
// Presentation only. Frame bytes are copied into an in-memory NSData and never
// written anywhere. The view reports gestures it receives from the window
// server for its own window; it never synthesizes, posts or observes host-wide
// pointer or keyboard events. Every entry point requires the main thread and
// fails closed otherwise.
#import <AppKit/AppKit.h>
#include <stdint.h>
#include <string.h>

typedef void (*mgo_mirror_event_fn)(void *context, uint32_t kind, uint64_t sequence,
                                    uint32_t x1, uint32_t y1, uint32_t x2, uint32_t y2,
                                    uint32_t view_width, uint32_t view_height);

enum { MGO_EVENT_TAP = 0, MGO_EVENT_SWIPE = 1, MGO_EVENT_WINDOW_CLOSED = 2 };
static const CGFloat MGO_TAP_SLOP = 6.0;

@interface MGOMirrorView : NSView
@property(nonatomic, strong) NSImage *image;
@property(nonatomic) uint64_t sequence;
@property(nonatomic) BOOL hasFrame;
@property(nonatomic) mgo_mirror_event_fn callback;
@property(nonatomic) void *context;
@end

@implementation MGOMirrorView {
    BOOL _tracking;
    uint64_t _downSequence;
    NSPoint _downPoint;
}

- (BOOL)isFlipped { return YES; }

// The first click only focuses the window; it is never forwarded to the phone.
- (BOOL)acceptsFirstMouse:(NSEvent *)event { return NO; }

- (NSRect)imageRect {
    NSSize size = self.image.size;
    NSRect bounds = self.bounds;
    if (!self.image || size.width <= 0 || size.height <= 0 || bounds.size.width <= 0 || bounds.size.height <= 0) {
        return NSZeroRect;
    }
    CGFloat scale = MIN(bounds.size.width / size.width, bounds.size.height / size.height);
    NSSize drawn = NSMakeSize(floor(size.width * scale), floor(size.height * scale));
    return NSMakeRect(floor((bounds.size.width - drawn.width) / 2.0),
                      floor((bounds.size.height - drawn.height) / 2.0), drawn.width, drawn.height);
}

- (void)drawRect:(NSRect)dirtyRect {
    [[NSColor blackColor] setFill];
    NSRectFill(self.bounds);
    if (self.hasFrame && self.image) {
        [self.image drawInRect:[self imageRect] fromRect:NSZeroRect operation:NSCompositingOperationCopy
                      fraction:1.0 respectFlipped:YES hints:nil];
    }
}

- (BOOL)localPoint:(NSPoint)point inRect:(NSRect)rect x:(uint32_t *)x y:(uint32_t *)y {
    CGFloat lx = floor(point.x - rect.origin.x);
    CGFloat ly = floor(point.y - rect.origin.y);
    if (lx < 0 || ly < 0 || lx >= rect.size.width || ly >= rect.size.height) return NO;
    *x = (uint32_t)lx;
    *y = (uint32_t)ly;
    return YES;
}

- (void)mouseDown:(NSEvent *)event {
    _tracking = self.hasFrame && self.callback != NULL;
    _downSequence = self.sequence;
    _downPoint = [self convertPoint:event.locationInWindow fromView:nil];
}

- (void)mouseUp:(NSEvent *)event {
    if (!_tracking) return;
    _tracking = NO;
    // A frame change mid-gesture invalidates the gesture; nothing is retargeted.
    if (!self.hasFrame || self.callback == NULL || self.sequence != _downSequence) return;
    NSPoint up = [self convertPoint:event.locationInWindow fromView:nil];
    NSRect rect = [self imageRect];
    uint32_t x1, y1, x2, y2;
    if (![self localPoint:_downPoint inRect:rect x:&x1 y:&y1]) return;
    if (![self localPoint:up inRect:rect x:&x2 y:&y2]) return;
    uint32_t width = (uint32_t)rect.size.width, height = (uint32_t)rect.size.height;
    BOOL tap = hypot(up.x - _downPoint.x, up.y - _downPoint.y) <= MGO_TAP_SLOP;
    self.callback(self.context, tap ? MGO_EVENT_TAP : MGO_EVENT_SWIPE, _downSequence, x1, y1,
                  tap ? x1 : x2, tap ? y1 : y2, width, height);
}

- (void)clearFrame {
    self.image = nil;
    self.hasFrame = NO;
    self.sequence = 0;
    _tracking = NO;
    [self setNeedsDisplay:YES];
}
@end

@interface MGOMirrorHandle : NSObject <NSWindowDelegate>
@property(nonatomic, strong) NSWindow *window;
@property(nonatomic, strong) MGOMirrorView *view;
@end

@implementation MGOMirrorHandle
- (void)windowWillClose:(NSNotification *)notification {
    MGOMirrorView *view = self.view;
    [view clearFrame];
    mgo_mirror_event_fn callback = view.callback;
    void *context = view.context;
    view.callback = NULL;
    view.context = NULL;
    if (callback) callback(context, MGO_EVENT_WINDOW_CLOSED, 0, 0, 0, 0, 0, 0, 0);
}
@end

void *mgo_mirror_surface_open(const char *title, mgo_mirror_event_fn callback, void *context) {
    if (!NSThread.isMainThread || title == NULL || callback == NULL) return NULL;
    @autoreleasepool {
        NSApplication *app = [NSApplication sharedApplication];
        if (!NSScreen.mainScreen) return NULL;
        if (app.activationPolicy == NSApplicationActivationPolicyProhibited) {
            [app setActivationPolicy:NSApplicationActivationPolicyRegular];
        }
        static BOOL launched = NO;
        if (!launched) {
            [app finishLaunching];
            launched = YES;
        }
        NSString *name = [NSString stringWithUTF8String:title];
        if (!name) return NULL;
        NSWindow *window = [[NSWindow alloc]
            initWithContentRect:NSMakeRect(0, 0, 390, 844)
                      styleMask:NSWindowStyleMaskTitled | NSWindowStyleMaskClosable |
                                NSWindowStyleMaskMiniaturizable | NSWindowStyleMaskResizable
                        backing:NSBackingStoreBuffered
                          defer:NO];
        window.releasedWhenClosed = NO;
        window.title = name;
        // Keep phone pixels out of other apps' window captures where honoured.
        window.sharingType = NSWindowSharingNone;
        MGOMirrorView *view = [[MGOMirrorView alloc] initWithFrame:window.contentView.bounds];
        view.autoresizingMask = NSViewWidthSizable | NSViewHeightSizable;
        view.callback = callback;
        view.context = context;
        window.contentView = view;
        MGOMirrorHandle *handle = [MGOMirrorHandle new];
        handle.window = window;
        handle.view = view;
        window.delegate = handle;
        [window center];
        [window makeKeyAndOrderFront:nil];
        return (__bridge_retained void *)handle;
    }
}

int mgo_mirror_surface_render(void *opaque, uint64_t sequence, const uint8_t *bytes, size_t length,
                              uint32_t width, uint32_t height, const char *codec) {
    if (!NSThread.isMainThread || opaque == NULL || bytes == NULL || length == 0 || codec == NULL) return -1;
    if (strcmp(codec, "png") != 0 && strcmp(codec, "jpeg") != 0) return -1;
    @autoreleasepool {
        MGOMirrorHandle *handle = (__bridge MGOMirrorHandle *)opaque;
        NSData *data = [NSData dataWithBytes:bytes length:length];
        NSBitmapImageRep *rep = [NSBitmapImageRep imageRepWithData:data];
        if (!rep || rep.pixelsWide != (NSInteger)width || rep.pixelsHigh != (NSInteger)height) {
            [handle.view clearFrame];
            return -1;
        }
        NSImage *image = [[NSImage alloc] initWithSize:NSMakeSize(width, height)];
        rep.size = NSMakeSize(width, height);
        [image addRepresentation:rep];
        handle.view.image = image;
        handle.view.sequence = sequence;
        handle.view.hasFrame = YES;
        handle.window.contentAspectRatio = NSMakeSize(width, height);
        [handle.view setNeedsDisplay:YES];
        return 0;
    }
}

void mgo_mirror_surface_clear(void *opaque) {
    if (!NSThread.isMainThread || opaque == NULL) return;
    MGOMirrorHandle *handle = (__bridge MGOMirrorHandle *)opaque;
    [handle.view clearFrame];
}

void mgo_mirror_surface_close(void *opaque) {
    if (opaque == NULL) return;
    MGOMirrorHandle *handle = (__bridge_transfer MGOMirrorHandle *)opaque;
    // Detach first so no callback can reach the Rust context after return.
    handle.view.callback = NULL;
    handle.view.context = NULL;
    [handle.view clearFrame];
    handle.window.delegate = nil;
    if (NSThread.isMainThread) [handle.window close];
}

void mgo_mirror_app_pump(uint32_t wait_ms) {
    if (!NSThread.isMainThread) return;
    @autoreleasepool {
        NSDate *until = [NSDate dateWithTimeIntervalSinceNow:wait_ms / 1000.0];
        NSEvent *event;
        while ((event = [NSApp nextEventMatchingMask:NSEventMaskAny untilDate:until
                                              inMode:NSDefaultRunLoopMode dequeue:YES])) {
            [NSApp sendEvent:event];
            until = [NSDate distantPast];
        }
        [NSApp updateWindows];
    }
}
