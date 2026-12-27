// Shows an engine's layer in a window, so that it gets display timing as it
// would in Browser. Reads one context ID per line and quits at end of input.
#import <AppKit/AppKit.h>

extern bool browser_layer_attach(NSView *, uint32_t);

@interface Slot : NSView
@end
@implementation Slot
- (BOOL)isFlipped { return YES; }
@end

int main(int argc, const char **argv) {
    @autoreleasepool {
        [NSApplication sharedApplication];
        [NSApp setActivationPolicy:NSApplicationActivationPolicyProhibited];
        NSRect frame = NSMakeRect(80, 90, atoi(argv[1]), atoi(argv[2]));
        NSWindow *window = [[NSWindow alloc] initWithContentRect:frame
            styleMask:NSWindowStyleMaskBorderless backing:NSBackingStoreBuffered defer:NO];
        window.ignoresMouseEvents = YES;
        // The display slows down for content that it doesn't have to draw. Stay
        // in front of other windows, but too faint to see.
        window.level = NSFloatingWindowLevel;
        window.alphaValue = .01;
        [window orderFrontRegardless];
        [NSThread detachNewThreadWithBlock:^{
            char line[32];
            while (fgets(line, sizeof line, stdin)) {
                uint32_t context = (uint32_t)strtoul(line, NULL, 10);
                dispatch_async(dispatch_get_main_queue(), ^{
                    window.contentView = [[Slot alloc] initWithFrame:NSMakeRect(0, 0, frame.size.width, frame.size.height)];
                    if (!browser_layer_attach(window.contentView, context)) exit(1);
                });
            }
            exit(0);
        }];
        [NSApp run];
    }
}
