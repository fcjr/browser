// Windowless Chromium and Rune live in different processes. Only the host
// sends surfaces. A send right keeps an IOSurface in use even while queued.
#import <Foundation/Foundation.h>
#import <IOSurface/IOSurface.h>
#import <Metal/Metal.h>
#include <bsm/libbsm.h>
#include <mach/mach.h>
#include <servers/bootstrap.h>

typedef struct {
    mach_msg_header_t header;
    mach_msg_body_t body;
    mach_msg_port_descriptor_t surface;
    uint64_t tab;
} FrameMessage;

mach_port_t browser_listen(char *name) {
    @autoreleasepool {
        mach_port_t port = MACH_PORT_NULL;
        if (mach_port_allocate(mach_task_self(), MACH_PORT_RIGHT_RECEIVE, &port))
            return MACH_PORT_NULL;
        snprintf(name, BOOTSTRAP_MAX_NAME_LEN, "dev.fcjr.browser.%s", NSUUID.UUID.UUIDString.UTF8String);
        // The development app has no launchd job to predeclare a Mach service.
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
        kern_return_t status = mach_port_insert_right(mach_task_self(), port, port, MACH_MSG_TYPE_MAKE_SEND);
        if (status == KERN_SUCCESS) {
            status = bootstrap_register(bootstrap_port, name, port);
            mach_port_deallocate(mach_task_self(), port);
        }
        if (status != KERN_SUCCESS) {
            mach_port_mod_refs(mach_task_self(), port, MACH_PORT_RIGHT_RECEIVE, -1);
            return MACH_PORT_NULL;
        }
#pragma clang diagnostic pop
        return port;
    }
}

void browser_stop_listening(mach_port_t port) {
    mach_port_mod_refs(mach_task_self(), port, MACH_PORT_RIGHT_RECEIVE, -1);
}

IOSurfaceRef browser_receive(mach_port_t port, uint32_t pid, uint64_t tab) CF_RETURNS_RETAINED {
    struct {
        FrameMessage msg;
        mach_msg_audit_trailer_t trailer;
    } packet = {0};
    FrameMessage *msg = &packet.msg;
    mach_msg_option_t options = MACH_RCV_MSG | MACH_RCV_TIMEOUT |
        MACH_RCV_TRAILER_ELEMENTS(MACH_RCV_TRAILER_AUDIT);
    if (mach_msg(&msg->header, options, 0, sizeof(packet), port, 1000, MACH_PORT_NULL))
        return NULL;

    IOSurfaceRef surface = NULL;
    if (msg->header.msgh_size == sizeof(*msg) &&
        (msg->header.msgh_bits & MACH_MSGH_BITS_COMPLEX) &&
        msg->body.msgh_descriptor_count == 1 &&
        msg->surface.type == MACH_MSG_PORT_DESCRIPTOR &&
        msg->surface.disposition == MACH_MSG_TYPE_PORT_SEND &&
        msg->tab == tab && audit_token_to_pid(packet.trailer.msgh_audit) == (pid_t)pid) {
        surface = IOSurfaceLookupFromMachPort(msg->surface.name);
        if (surface) IOSurfaceIncrementUseCount(surface);
    }
    mach_msg_destroy(&msg->header);
    return surface;
}

void browser_release(IOSurfaceRef surface) {
    IOSurfaceDecrementUseCount(surface);
    CFRelease(surface);
}

// Host side, called only on CEF's UI thread.
static id<MTLCommandQueue> queue;
static mach_port_t destination;
static id<MTLComputePipelineState> copyPipeline;

static id<MTLComputePipelineState> samplePipeline;
static id<MTLBuffer> margins;

// The last row can bisect a line of text. Repeating it while the window
// grows turns every stroke into a vertical line. Estimate one solid color
// per edge from 31 staggered samples, once per frame, without CPU readback.
// Keep the sampling pattern in sync with edge_color in browser/host.rs.
static NSString *const copyShader =
    @"#include <metal_stdlib>\n"
     "using namespace metal;\n"
     "kernel void sampleEdges(texture2d<half, access::read> src [[texture(0)]],"
     "                        constant uint2 &size [[buffer(0)]],"
     "                        device half4 *colors [[buffer(1)]],"
     "                        uint edge [[thread_position_in_grid]]) {"
     "  half4 samples[31];"
     "  uint2 extent = edge == 0 ? size : size.yx;"
     "  for (uint i = 0; i < 31; ++i) {"
     "    uint along = (2*i+1)*extent.x / 62;"
     "    uint depth = min(extent.y, 4u + (i*11u % 29u));"
     "    uint2 p = uint2(along, extent.y-depth);"
     "    half4 color = src.read(edge == 0 ? p : p.yx);"
     "    for (uint j = 0; j < i; ++j) {"
     "      half4 prev = samples[j];"
     "      samples[j] = min(prev, color);"
     "      color = max(prev, color);"
     "    }"
     "    samples[i] = color;"
     "  }"
     "  colors[edge] = samples[15];"
     "}\n"
     "kernel void copyPage(texture2d<half, access::read> src [[texture(0)]],"
     "                     texture2d<half, access::write> dst [[texture(1)]],"
     "                     constant uint2 &size [[buffer(0)]],"
     "                     constant half4 *colors [[buffer(1)]],"
     "                     uint2 p [[thread_position_in_grid]]) {"
     "  if (p.x >= dst.get_width() || p.y >= dst.get_height()) return;"
     "  if (p.y >= size.y) dst.write(colors[0], p);"
     "  else if (p.x >= size.x) dst.write(colors[1], p);"
     "  else dst.write(src.read(p), p);"
     "}";

bool browser_connect(void) {
    @autoreleasepool {
        const char *name = getenv("BROWSER_METAL_PORT");
        if (!name) return false;
        queue = [MTLCreateSystemDefaultDevice() newCommandQueue];
        if (!queue || bootstrap_look_up(bootstrap_port, name, &destination)) {
            fprintf(stderr, "Metal transport unavailable, using software frames\n");
            return false;
        }
        NSError *error = nil;
        id<MTLLibrary> library = [queue.device newLibraryWithSource:copyShader options:nil error:&error];
        id<MTLFunction> function = [library newFunctionWithName:@"copyPage"];
        if (function) {
            copyPipeline = [queue.device newComputePipelineStateWithFunction:function error:&error];
        }
        id<MTLFunction> sample = [library newFunctionWithName:@"sampleEdges"];
        if (sample) {
            samplePipeline = [queue.device newComputePipelineStateWithFunction:sample error:&error];
        }
        // Two half4s. Publication is serialized on CEF's UI thread.
        margins = [queue.device newBufferWithLength:16 options:MTLResourceStorageModePrivate];
        if (!copyPipeline || !samplePipeline || !margins) {
            fprintf(stderr, "Metal page copy unavailable: %s\n", error.localizedDescription.UTF8String);
            return false;
        }
        return true;
    }
}

// Cache a few output surfaces across tabs. Eviction only releases our local
// reference. A slow reader or hidden tab still owns its last displayed frame.
static IOSurfaceRef output_surface(size_t width, size_t height) {
    static IOSurfaceRef pool[4];
    static unsigned next;
    for (unsigned i = 0; i < 4; ++i) {
        IOSurfaceRef s = pool[i];
        if (s && IOSurfaceGetWidth(s) == width && IOSurfaceGetHeight(s) == height &&
            !IOSurfaceIsInUse(s)) return s;
    }
    IOSurfaceRef surface = IOSurfaceCreate((__bridge CFDictionaryRef)@{
        (id)kIOSurfaceWidth: @(width), (id)kIOSurfaceHeight: @(height),
        (id)kIOSurfaceBytesPerElement: @4, (id)kIOSurfacePixelFormat: @((uint32_t)'BGRA')
    });
    if (pool[next]) CFRelease(pool[next]);
    pool[next] = surface;
    next = (next + 1) % 4;
    return surface;
}

static id<MTLTexture> texture(IOSurfaceRef surface, MTLPixelFormat format, MTLTextureUsage usage) {
    MTLTextureDescriptor *desc = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:format
        width:IOSurfaceGetWidth(surface) height:IOSurfaceGetHeight(surface) mipmapped:NO];
    desc.storageMode = MTLStorageModeShared;
    desc.usage = usage;
    return [queue.device newTextureWithDescriptor:desc iosurface:surface plane:0];
}

bool browser_publish(uint64_t tab, IOSurfaceRef source, uint32_t width, uint32_t height, uint32_t pad) {
    @autoreleasepool {
        if (!source || IOSurfaceGetWidth(source) < width || IOSurfaceGetHeight(source) < height)
            return false;
        MTLPixelFormat format;
        switch (IOSurfaceGetPixelFormat(source)) {
            case 'BGRA': format = MTLPixelFormatBGRA8Unorm; break;
            case 'RGBA': format = MTLPixelFormatRGBA8Unorm; break;
            default: return false;
        }
        IOSurfaceRef output = output_surface(width + pad, height + pad);
        if (!output) return false;
        id<MTLTexture> src = texture(source, format, MTLTextureUsageShaderRead);
        id<MTLTexture> dst = texture(output, MTLPixelFormatBGRA8Unorm, MTLTextureUsageShaderWrite);
        id<MTLCommandBuffer> cmd = [queue commandBuffer];
        if (!src || !dst || !cmd) return false;
        id<MTLComputeCommandEncoder> encoder = [cmd computeCommandEncoder];
        if (!encoder) return false;
        const uint32_t size[] = {width, height};
        [encoder setComputePipelineState:samplePipeline];
        [encoder setTexture:src atIndex:0];
        [encoder setBytes:size length:sizeof(size) atIndex:0];
        [encoder setBuffer:margins offset:0 atIndex:1];
        [encoder dispatchThreadgroups:MTLSizeMake(1, 1, 1)
                threadsPerThreadgroup:MTLSizeMake(2, 1, 1)];
        [encoder memoryBarrierWithScope:MTLBarrierScopeBuffers];
        [encoder setComputePipelineState:copyPipeline];
        [encoder setTexture:dst atIndex:1];
        [encoder dispatchThreadgroups:MTLSizeMake((dst.width + 15)/16, (dst.height + 15)/16, 1)
                threadsPerThreadgroup:MTLSizeMake(16, 16, 1)];
        [encoder endEncoding];
        // CEF returns the source to its capture pool immediately after paint.
        [cmd commit];
        [cmd waitUntilCompleted];
        if (cmd.status != MTLCommandBufferStatusCompleted) return false;

        FrameMessage msg = {0};
        msg.header.msgh_bits = MACH_MSGH_BITS_COMPLEX | MACH_MSGH_BITS(MACH_MSG_TYPE_COPY_SEND, 0);
        msg.header.msgh_remote_port = destination;
        msg.body.msgh_descriptor_count = 1;
        msg.surface.type = MACH_MSG_PORT_DESCRIPTOR;
        msg.surface.disposition = MACH_MSG_TYPE_COPY_SEND;
        msg.surface.name = IOSurfaceCreateMachPort(output);
        msg.tab = tab;
        if (!msg.surface.name) return false;
        mach_msg_return_t result = mach_msg(&msg.header, MACH_SEND_MSG | MACH_SEND_TIMEOUT,
            sizeof(msg), 0, MACH_PORT_NULL, 250, MACH_PORT_NULL);
        mach_port_deallocate(mach_task_self(), msg.surface.name);
        return result == MACH_MSG_SUCCESS;
    }
}
