// Loaded only by the staged desktop Gecko parent, on the AppKit main thread.
#import <AppKit/AppKit.h>
#import <QuartzCore/QuartzCore.h>
#import <objc/runtime.h>

// As with Chromium, the receiving side is a CALayerHost in page_layer.m.
extern uint32_t CGSMainConnectionID(void);
@protocol RuneContext <NSObject>
+ (id<RuneContext>)contextWithCGSConnection:(uint32_t)connection options:(NSDictionary *)options;
@property(nonatomic, strong) CALayer *layer;
@property(nonatomic, readonly) uint32_t contextId;
@end

// WebRender needs a realized window. Make every ordering operation in this
// helper (including new panels) non-interactive before AppKit presents it.
@interface NSWindow (Rune)
- (void)runeOrder:(NSWindowOrderingMode)mode relativeTo:(NSInteger)other;
@end
@implementation NSWindow (Rune)
- (void)runeOrder:(NSWindowOrderingMode)mode relativeTo:(NSInteger)other {
    self.alphaValue = 0;
    self.ignoresMouseEvents = YES;
    self.collectionBehavior = (self.collectionBehavior & ~NSWindowCollectionBehaviorParticipatesInCycle)
        | NSWindowCollectionBehaviorIgnoresCycle;
    [self runeOrder:mode relativeTo:other];
}
@end

// Gecko promotes itself to a regular app when it shows its first browser
// window, then activates to focus it. That would add a Dock icon and replace
// Browser's menu bar. Rune already sends input straight to each tab.
@interface NSApplication (Rune)
@end
@implementation NSApplication (Rune)
- (BOOL)runePolicy:(NSApplicationActivationPolicy)policy {
    return YES;
}
- (void)runeActivate:(BOOL)force {
}
- (void)runeActivate {
}
@end

static void replace(Class cls, SEL original, SEL ours) {
    method_exchangeImplementations(
        class_getInstanceMethod(cls, original), class_getInstanceMethod(cls, ours));
}

// The nsCursor value that Gecko last chose. The system ignores it because
// this process is never active, so Rune has to show it.
int rune_cursor(void) {
    static id manager;
    static Ivar type;
    if (!manager) {
        Class cls = NSClassFromString(@"MOZDynamicCursor");
        type = class_getInstanceVariable(cls, "mCurrentCursorType");
        manager = [cls valueForKey:@"sharedInstance"];
    }
    if (!manager || !type) return 0;
    return *(int *)((char *)(__bridge void *)manager + ivar_getOffset(type));
}

bool rune_setup(void) {
    if (!NSThread.isMainThread ||
        ![NSClassFromString(@"CAContext") respondsToSelector:@selector(contextWithCGSConnection:options:)] ||
        ![NSApp setActivationPolicy:NSApplicationActivationPolicyProhibited]) return false;
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        replace(NSWindow.class, @selector(orderWindow:relativeTo:), @selector(runeOrder:relativeTo:));
        Class app = NSApplication.class;
        replace(app, @selector(setActivationPolicy:), @selector(runePolicy:));
        replace(app, @selector(activateIgnoringOtherApps:), @selector(runeActivate:));
        replace(app, @selector(activate), @selector(runeActivate));
    });
    return true;
}

// nsIBaseWindow supplies a hexadecimal native handle. Never dereference an
// address provided by JS. Only match live windows in this process.
static NSWindow *carrier(const char *handle) {
    uintptr_t key = strtoull(handle, NULL, 0);
    for (NSWindow *window in NSApp.windows) {
        if ((uintptr_t)(__bridge void *)window == key) return window;
    }
    return nil;
}

double rune_screen(const char *handle, double scale) {
    NSWindow *window = carrier(handle);
    // Match the backing scale without changing any other tab's CSS scale.
    if (window && window.backingScaleFactor != scale) {
        for (NSScreen *screen in NSScreen.screens) {
            if (screen.backingScaleFactor == scale) {
                NSRect frame = screen.visibleFrame;
                [window setFrameTopLeftPoint:NSMakePoint(NSMinX(frame), NSMaxY(frame))];
                break;
            }
        }
    }
    return window.backingScaleFactor;
}

static CALayer *webRenderRoot(NSWindow *window) {
    // Firefox 159: contentView -> ChildView -> PixelHostingView. Move only
    // the compositor subtree. AppKit continues to own every NSView layer.
    Class hosting = NSClassFromString(@"PixelHostingView");
    for (NSView *child in window.contentView.subviews) {
        for (NSView *view in child.subviews) {
            if (![view isKindOfClass:hosting]) continue;
            CALayer *tree = view.layer.sublayers.firstObject;
            if (tree.class == CALayer.class) return tree;
        }
    }
    return nil;
}

static char contextKey;
uint32_t rune_layer(const char *handle, double x, double y) {
    NSWindow *window = carrier(handle);
    if (!window) return 0;
    id<RuneContext> context = objc_getAssociatedObject(window, &contextKey);
    CALayer *tree = webRenderRoot(window);
    if (!context && !tree) return 0;
    if (!context) {
        Class<RuneContext> cls = NSClassFromString(@"CAContext");
        context = [cls contextWithCGSConnection:CGSMainConnectionID() options:@{}];
        if (!context.contextId) return 0;
        // Release the context with this tab's window. WebRender keeps updating
        // the same IOSurface-backed tree as it swaps tiles and resizes.
        objc_setAssociatedObject(window, &contextKey, context, OBJC_ASSOCIATION_RETAIN_NONATOMIC);
    }
    [CATransaction begin];
    [CATransaction setDisableActions:YES];
    if (!context.layer) {
        CALayer *root = CALayer.layer;
        root.anchorPoint = CGPointZero;
        root.geometryFlipped = YES;
        root.opaque = YES;
        context.layer = root;
    }
    if (tree) {
        [tree removeFromSuperlayer];
        context.layer.sublayers = @[tree];
    }
    context.layer.position = CGPointMake(-x, -y);
    [CATransaction commit];
    return context.contextId;
}
