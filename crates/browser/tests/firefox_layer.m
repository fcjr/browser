// Opt-in pixel check. Sample only this process's own test window below the
// desktop. CGWindowListCreateImage omits cross-process CALayerHost content.
#import <AppKit/AppKit.h>
#import <ScreenCaptureKit/ScreenCaptureKit.h>

extern bool browser_layer_attach(NSView *, uint32_t);

// Same orientation as RuneNativeViewContainer.
@interface TestSlot : NSView
@end
@implementation TestSlot
- (BOOL)isFlipped { return YES; }
@end

static BOOL matches(NSBitmapImageRep *rep, NSInteger x, NSInteger y, char expected) {
    NSColor *color = [[rep colorAtX:x y:y] colorUsingColorSpace:NSColorSpace.sRGBColorSpace];
    CGFloat r = color.redComponent, g = color.greenComponent, b = color.blueComponent;
    // Color profiles change channel values. Check which channel dominates.
    switch (expected) {
        case 'r': return r > MAX(g,b) + .35;
        case 'g': return g > MAX(r,b) + .35;
        case 'b': return b > MAX(r,g) + .35;
        default: return NO;
    }
}

int main(int argc, const char **argv) {
    @autoreleasepool {
        if (argc != 5 || !CGPreflightScreenCaptureAccess()) {
            fprintf(stderr, "Pixel check requires existing screen capture access\n");
            return 1;
        }
        [NSApplication sharedApplication];
        [NSApp setActivationPolicy:NSApplicationActivationPolicyProhibited];
        int width = atoi(argv[2]), height = atoi(argv[3]);
        char expected = argv[4][0];
        NSWindow *window = [[NSWindow alloc] initWithContentRect:NSMakeRect(80, 90, width, height)
            styleMask:NSWindowStyleMaskBorderless backing:NSBackingStoreBuffered defer:NO];
        window.contentView = [[TestSlot alloc] initWithFrame:window.contentView.bounds];
        window.ignoresMouseEvents = YES;
        window.level = kCGDesktopWindowLevel - 3;
        [window orderBack:nil];
        if (!browser_layer_attach(window.contentView, strtoul(argv[1], NULL, 10))) return 1;
        CGWindowID wid = window.windowNumber;
        [SCShareableContent getShareableContentExcludingDesktopWindows:NO onScreenWindowsOnly:NO
            completionHandler:^(SCShareableContent *content, NSError *error) {
                for (SCWindow *item in content.windows) {
                    if (item.windowID != wid) continue;
                    SCContentFilter *filter = [[SCContentFilter alloc] initWithDesktopIndependentWindow:item];
                    SCStreamConfiguration *config = [SCStreamConfiguration new];
                    config.width = width * 2;
                    config.height = height * 2;
                    config.showsCursor = NO;
                    config.ignoreShadowsSingleWindow = YES;
                    for (int i = 0; i < 10; ++i) {
                        [NSThread sleepForTimeInterval:.15];
                        [SCScreenshotManager captureImageWithFilter:filter configuration:config
                            completionHandler:^(CGImageRef image, NSError *err) {
                                if (!image) return;
                                NSBitmapImageRep *rep = [[NSBitmapImageRep alloc] initWithCGImage:image];
                                if (matches(rep, 6, 6, 'r') &&
                                    matches(rep, width, height, expected) &&
                                    matches(rep, width * 2 - 7, height * 2 - 7, expected)) exit(0);
                            }];
                    }
                    return;
                }
            }];
        [NSRunLoop.mainRunLoop runUntilDate:[NSDate dateWithTimeIntervalSinceNow:4]];
        fprintf(stderr, "No matching Firefox pixels at %dx%d (%c)\n", width, height, expected);
        return 1;
    }
}
