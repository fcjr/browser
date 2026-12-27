#import <AppKit/AppKit.h>
#import <ApplicationServices/ApplicationServices.h>
#import <ScreenCaptureKit/ScreenCaptureKit.h>
#import <mach/mach_time.h>
#include <stdatomic.h>
#include <unistd.h>

// Standalone diagnostic. Keep window targeting SPI out of the browser.
// Record only the marker color, a stripe mask and the calibration pulse.

static double ms(uint64_t ticks) {
    static mach_timebase_info_data_t tb;
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        mach_timebase_info(&tb);
    });
    return (double)ticks * tb.numer / tb.denom / 1000000.0;
}

static pid_t pid;
static CGWindowID wid;
extern void CGEventSetWindowLocation(CGEventRef, CGPoint);
static CGPoint point, local;
static SCStream *stream;
static NSRunningApplication *app;
static int count;
static atomic_int pulses;
static atomic_bool marker_ok;
static dispatch_queue_t queue;

static void fail(NSString *message) {
    fprintf(stderr, "%s\n", message.UTF8String);
    exit(1);
}

static CGEventRef event(char kind, bool down) {
    CGEventRef e;
    if (kind == 'K')
        e = CGEventCreateKeyboardEvent(NULL, 0, down);
    else
        e = CGEventCreateMouseEvent(NULL, down ? kCGEventLeftMouseDown : kCGEventLeftMouseUp,
                                    point, kCGMouseButtonLeft);
    if (!e) fail(@"Cannot create test event");
    CGEventSetFlags(e, 0);
    if (kind == 'C') {
        CGEventSetLocation(e, point);
        // The window number and coordinates for a PID-targeted mouse event.
        CGEventSetIntegerValueField(e, (CGEventField)51, wid);
        CGEventSetWindowLocation(e, local);
        CGEventSetIntegerValueField(e, kCGMouseEventWindowUnderMousePointer, wid);
        CGEventSetIntegerValueField(
            e, kCGMouseEventWindowUnderMousePointerThatCanHandleThisEvent, wid);
        CGEventSetIntegerValueField(e, kCGMouseEventClickState, 1);
    }
    return e;
}

static void run(void) {
    @autoreleasepool {
        usleep(3550000);
        if (pulses < 8) fail(@"Missing calibration pulse");
        for (int j = 0; j < 2; j++) {
            char kind = "CK"[j];
            for (int i = -4; i < count; i++) {
                usleep(157000 + arc4random_uniform(55000));
                if (app.terminated || !marker_ok ||
                    NSWorkspace.sharedWorkspace.frontmostApplication.processIdentifier != pid)
                    fail(@"The test window moved, closed or lost focus");
                CGEventRef e = event(kind, true);
                uint64_t start = mach_absolute_time();
                CGEventPostToPid(pid, e);
                uint64_t sent = mach_absolute_time();
                CFRelease(e);
                printf("I,%c,%d,%.5f,%.5f\n", kind, i, ms(start), ms(sent));

                usleep(28000);
                CGEventRef up = event(kind, false);
                if (!app.terminated) CGEventPostToPid(pid, up);
                CFRelease(up);
            }
        }
        usleep(400000);
        [stream stopCaptureWithCompletionHandler:^(NSError *err) {
            if (err) fail(err.description);
            dispatch_async(queue, ^{
                exit(0);
            });
        }];
    }
}

@interface Sampler : NSObject <SCStreamOutput, SCStreamDelegate>
@end
@implementation Sampler
- (void)stream:(SCStream *)s didStopWithError:(NSError *)err {
    fail(err.description);
}
- (void)stream:(SCStream *)s
    didOutputSampleBuffer:(CMSampleBufferRef)sample
                   ofType:(SCStreamOutputType)type {
    if (type != SCStreamOutputTypeScreen || !CMSampleBufferIsValid(sample)) return;
    NSArray *info = (__bridge NSArray *)CMSampleBufferGetSampleAttachmentsArray(sample, false);
    NSDictionary *f = info.firstObject;
    if (!f || [f[SCStreamFrameInfoStatus] intValue] != SCFrameStatusComplete) return;
    uint64_t ts = [f[SCStreamFrameInfoDisplayTime] unsignedLongLongValue];
    CVPixelBufferRef pb = CMSampleBufferGetImageBuffer(sample);
    if (!pb || !ts || CVPixelBufferLockBaseAddress(pb, kCVPixelBufferLock_ReadOnly) != 0)
        return;
    size_t w = CVPixelBufferGetWidth(pb), h = CVPixelBufferGetHeight(pb);
    if (w < 4 || h < 64) fail(@"Capture too small");
    size_t stride = CVPixelBufferGetBytesPerRow(pb);
    unsigned char *base = CVPixelBufferGetBaseAddress(pb);
    unsigned char *marker = base + h / 2 * stride + (w / 4) * 4;
    unsigned char *clock = base + h / 2 * stride + (w / 2) * 4;
    uint64_t band = 0;
    for (int y = 0; y < 64; y++) {
        unsigned char *p = base + (size_t)((y + 0.5) * h / 64) * stride + (w * 3 / 4) * 4;
        band = (band << 1) | (p[0] > p[2]);
    }
    int delta = marker[0] - marker[2], pulse = clock[1];
    CVPixelBufferUnlockBaseAddress(pb, kCVPixelBufferLock_ReadOnly);
    printf("F,%.5f,%d,%016llx,%d,%.5f\n", ms(ts), delta, (unsigned long long)band, pulse,
           ms(mach_absolute_time()));
    int ones = __builtin_popcountll(band);
    marker_ok = abs(delta) >= 120 && ones >= 20 && ones <= 44 && (pulse < 60 || pulse > 225);
    static int last;
    if (marker_ok && abs(last - pulse) > 150) pulses++;
    last = pulse;
}
@end
static Sampler *sampler;

static void startCapture(SCShareableContent *content, NSError *err) {
    if (err) fail(err.description);
    SCWindow *win = nil;
    for (SCWindow *w in content.windows)
        if (w.owningApplication.processID == pid && w.windowLayer == 0 &&
            w.frame.size.width > 680 && w.frame.size.height > 440)
            win = w;
    if (!win) fail(@"No test window");
    SCDisplay *display = nil;
    for (SCDisplay *d in content.displays)
        if (CGRectContainsPoint(
                d.frame, CGPointMake(CGRectGetMidX(win.frame), CGRectGetMidY(win.frame))))
            display = d;
    if (!display) fail(@"No matching display");
    wid = win.windowID;
    local = CGPointMake(win.frame.size.width / 2, win.frame.size.height / 2);
    point = CGPointMake(floor(CGRectGetMidX(win.frame)), floor(CGRectGetMidY(win.frame)));
    printf("B,%u,%.0f,%.0f\n", display.displayID, win.frame.size.width, win.frame.size.height);
    SCContentFilter *filter = [[SCContentFilter alloc] initWithDisplay:display
                                                      includingWindows:@[ win ]];
    SCStreamConfiguration *cfg = [SCStreamConfiguration new];
    cfg.sourceRect = CGRectMake(point.x - display.frame.origin.x - 80,
                                point.y - display.frame.origin.y - 72, 160, 144);
    cfg.width = 160;
    cfg.height = 144;
    cfg.showsCursor = NO;
    cfg.capturesAudio = NO;
    cfg.pixelFormat = kCVPixelFormatType_32BGRA;
    cfg.minimumFrameInterval = CMTimeMake(1, 240);
    cfg.queueDepth = 5;
    queue = dispatch_queue_create("dev.fcjr.latency",
                                  dispatch_queue_attr_make_with_qos_class(
                                      DISPATCH_QUEUE_SERIAL, QOS_CLASS_USER_INTERACTIVE, 0));
    sampler = [Sampler new];
    stream = [[SCStream alloc] initWithFilter:filter configuration:cfg delegate:sampler];
    NSError *failure = nil;
    if (![stream addStreamOutput:sampler
                            type:SCStreamOutputTypeScreen
              sampleHandlerQueue:queue
                           error:&failure])
        fail(failure.description);
    [stream startCaptureWithCompletionHandler:^(NSError *e) {
        if (e) fail(e.description);
        dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
            run();
        });
    }];
}

int main(int argc, char **argv) {
    @autoreleasepool {
        if (argc != 3 || atoi(argv[1]) <= 1) return 2;
        setlinebuf(stdout);
        pid = atoi(argv[1]);
        count = atoi(argv[2]);
        app = [NSRunningApplication runningApplicationWithProcessIdentifier:pid];
        if (!app) fail(@"No test app");
        if (!strcmp(argv[2], "quit")) {
            if (![app.bundleIdentifier isEqualToString:@"dev.fcjr.browser"]) return 2;
            return [app terminate] ? 0 : 1;
        }
        if (count < 1 || count > 1000 || !CGPreflightScreenCaptureAccess() ||
            !CGPreflightPostEventAccess())
            fail(@"Need valid sample count and existing screen capture and event posting "
                 @"access");
        void (^ready)(SCShareableContent *, NSError *) = ^(SCShareableContent *content, NSError *err) {
            startCapture(content, err);
        };
        [SCShareableContent getShareableContentExcludingDesktopWindows:YES
                                             onScreenWindowsOnly:YES
                                               completionHandler:ready];
        [[NSRunLoop mainRunLoop] run];
    }
    return 0;
}
