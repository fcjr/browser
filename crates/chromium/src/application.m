#include <pthread/qos.h>
#import "include/cef_application_mac.h"

extern void browser_layer_context(uint64_t tab, uint32_t context);

@interface BrowserHostApplication : NSApplication <CefAppProtocol>
@property(nonatomic, getter=isHandlingSendEvent) BOOL handlingSendEvent;
@end

@implementation BrowserHostApplication
- (void)browserSetLayerContext:(uint32_t)context forTab:(uint64_t)tab {
    browser_layer_context(tab, context);
}

- (void)sendEvent:(NSEvent *)event {
    BOOL previous = self.handlingSendEvent;
    self.handlingSendEvent = YES;
    [super sendEvent:event];
    self.handlingSendEvent = previous;
}
@end

void browser_host_application(void) {
    [BrowserHostApplication sharedApplication];
}

void browser_input_thread(void) {
    pthread_set_qos_class_self_np(QOS_CLASS_USER_INTERACTIVE, 0);
}
