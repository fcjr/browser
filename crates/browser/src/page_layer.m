#import <AppKit/AppKit.h>
#import <QuartzCore/QuartzCore.h>

@protocol BrowserRemoteLayer
@property(nonatomic) uint32_t contextId;
@end

bool browser_native_rounded_fill_supported(void) {
    if (@available(macOS 14, *)) return true;
    return false;
}

bool browser_layer_supported(void) {
    return NSThread.isMainThread && [NSClassFromString(@"CALayerHost") instancesRespondToSelector:@selector(setContextId:)];
}
bool browser_layer_attach(NSView *view, uint32_t context) {
    if (!context || !view || !browser_layer_supported()) return false;
    view.wantsLayer = YES;
    if (!view.layer) return false;
    Class host = NSClassFromString(@"CALayerHost");
    CALayer<BrowserRemoteLayer> *previous = nil;
    for (CALayer *child in view.layer.sublayers) {
        if ([child isKindOfClass:host]) {
            previous = (CALayer<BrowserRemoteLayer> *)child;
            if (previous.contextId == context) return true;
            break;
        }
    }
    CALayer<BrowserRemoteLayer> *layer = [host layer];
    if (!layer) return false;
    [CATransaction begin];
    [CATransaction setDisableActions:YES];
    view.layer.masksToBounds = YES;
    view.layer.backgroundColor = NSColor.whiteColor.CGColor;
    layer.anchorPoint = CGPointZero;
    layer.position = CGPointZero;
    layer.contextId = context;
    layer.autoresizingMask = kCALayerMaxXMargin | kCALayerMaxYMargin;
    // Swap the two hosts in one transaction, without detaching the NSView.
    [view.layer addSublayer:layer];
    [previous removeFromSuperlayer];
    [CATransaction commit];
    return true;
}
