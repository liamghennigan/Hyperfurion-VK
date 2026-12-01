/* macOS microphone, hotkey tap, and Unicode typing. Linked only on Darwin. */
#include <AudioToolbox/AudioQueue.h>
#include <CoreFoundation/CoreFoundation.h>
#include <CoreGraphics/CoreGraphics.h>
#include <IOKit/hid/IOHIDManager.h>
#include <IOKit/hidsystem/IOHIDLib.h>
#include <objc/message.h>
#include <objc/runtime.h>
#include <pthread.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <unistd.h>

static void set_err(char *err, size_t n, const char *msg) {
    if (err != NULL && n > 0) {
        snprintf(err, n, "%s", msg);
    }
}

typedef struct HfMic {
    AudioQueueRef queue;
    float *samples;
    int capacity;
    int count;
    int read_at;
    pthread_mutex_t lock;
    AudioQueueBufferRef buffers[3];
} HfMic;

static void mic_callback(void *user, AudioQueueRef queue, AudioQueueBufferRef buffer,
                         const AudioTimeStamp *start, UInt32 packets,
                         const AudioStreamPacketDescription *desc) {
    (void)start;
    (void)packets;
    (void)desc;
    HfMic *mic = (HfMic *)user;
    if (mic == NULL || buffer == NULL || buffer->mAudioData == NULL) {
        return;
    }
    int frames = (int)(buffer->mAudioDataByteSize / sizeof(float));
    float *incoming = (float *)buffer->mAudioData;
    pthread_mutex_lock(&mic->lock);
    for (int i = 0; i < frames; i++) {
        if (mic->count < mic->capacity) {
            int at = (mic->read_at + mic->count) % mic->capacity;
            mic->samples[at] = incoming[i];
            mic->count++;
        }
    }
    pthread_mutex_unlock(&mic->lock);
    AudioQueueEnqueueBuffer(queue, buffer, 0, NULL);
}

struct HfMic *hf_mic_open(char *err, size_t err_len) {
    HfMic *mic = calloc(1, sizeof(*mic));
    if (mic == NULL) {
        set_err(err, err_len, "out of memory");
        return NULL;
    }
    mic->capacity = 16000;
    mic->samples = calloc((size_t)mic->capacity, sizeof(float));
    pthread_mutex_init(&mic->lock, NULL);
    if (mic->samples == NULL) {
        free(mic);
        set_err(err, err_len, "out of memory");
        return NULL;
    }
    AudioStreamBasicDescription fmt;
    memset(&fmt, 0, sizeof(fmt));
    fmt.mSampleRate = 16000;
    fmt.mFormatID = kAudioFormatLinearPCM;
    fmt.mFormatFlags = kAudioFormatFlagIsFloat | kAudioFormatFlagIsPacked;
    fmt.mFramesPerPacket = 1;
    fmt.mChannelsPerFrame = 1;
    fmt.mBitsPerChannel = 32;
    fmt.mBytesPerFrame = 4;
    fmt.mBytesPerPacket = 4;
    OSStatus status = AudioQueueNewInput(&fmt, mic_callback, mic, NULL, NULL, 0, &mic->queue);
    if (status != 0) {
        free(mic->samples);
        free(mic);
        set_err(err, err_len, "could not open the microphone");
        return NULL;
    }
    for (int i = 0; i < 3; i++) {
        status = AudioQueueAllocateBuffer(mic->queue, 1600 * 4, &mic->buffers[i]);
        if (status != 0) {
            AudioQueueDispose(mic->queue, true);
            free(mic->samples);
            free(mic);
            set_err(err, err_len, "could not allocate microphone buffers");
            return NULL;
        }
        AudioQueueEnqueueBuffer(mic->queue, mic->buffers[i], 0, NULL);
    }
    status = AudioQueueStart(mic->queue, NULL);
    if (status != 0) {
        AudioQueueDispose(mic->queue, true);
        free(mic->samples);
        free(mic);
        set_err(err, err_len, "could not start the microphone");
        return NULL;
    }
    return mic;
}

int hf_mic_read(struct HfMic *mic, float *dst, int max_frames) {
    if (mic == NULL || dst == NULL || max_frames <= 0) {
        return -1;
    }
    pthread_mutex_lock(&mic->lock);
    if (mic->count == 0) {
        pthread_mutex_unlock(&mic->lock);
        usleep(20000);
        return 0;
    }
    int n = mic->count < max_frames ? mic->count : max_frames;
    for (int i = 0; i < n; i++) {
        dst[i] = mic->samples[mic->read_at];
        mic->read_at = (mic->read_at + 1) % mic->capacity;
    }
    mic->count -= n;
    pthread_mutex_unlock(&mic->lock);
    return n;
}

void hf_mic_close(struct HfMic *mic) {
    if (mic == NULL) {
        return;
    }
    if (mic->queue != NULL) {
        AudioQueueStop(mic->queue, true);
        AudioQueueDispose(mic->queue, true);
    }
    pthread_mutex_destroy(&mic->lock);
    free(mic->samples);
    free(mic);
}

typedef int (*hf_key_cb)(uint16_t code, int down, void *user);
typedef void (*hf_tick_cb)(void *user);

static hf_key_cb g_cb;
static void *g_user;
static CFMachPortRef g_tap;
static int g_swallow_enabled = 1;
static int g_saw_key = 0;

enum { HFVK_TAG = 0x4846564B };

static CGEventRef tap_cb(CGEventTapProxy proxy, CGEventType type, CGEventRef event, void *user) {
    (void)proxy;
    (void)user;
    if (type == kCGEventTapDisabledByTimeout || type == kCGEventTapDisabledByUserInput) {
        if (g_tap != NULL) {
            CGEventTapEnable(g_tap, true);
        }
        return event;
    }
    int64_t tag = CGEventGetIntegerValueField(event, kCGEventSourceUserData);
    if (tag == HFVK_TAG) {
        return event;
    }
    uint16_t code = (uint16_t)CGEventGetIntegerValueField(event, kCGKeyboardEventKeycode);
    int down = type == kCGEventKeyDown ? 1 : 0;
    int swallow = 0;
    if (!g_saw_key && (type == kCGEventKeyDown || type == kCGEventFlagsChanged)) {
        g_saw_key = 1;
        fprintf(stderr, "hyperfurion-dictation: event tap saw a key\n");
        fflush(stderr);
    }
    if (g_cb != NULL && (type == kCGEventKeyDown || type == kCGEventKeyUp)) {
        int64_t repeat = CGEventGetIntegerValueField(event, kCGKeyboardEventAutorepeat);
        if (repeat == 0) {
            swallow = g_cb(code, down, g_user);
        }
    } else if (g_cb != NULL && type == kCGEventFlagsChanged) {
        g_cb(code, 2, g_user); /* 2 = flags changed; Rust reads the flags itself via a side channel? */
    }
    if (swallow && g_swallow_enabled) {
        return NULL;
    }
    return event;
}

/* Flags travel with the event. Rust asks for the last flags. */
static uint64_t g_flags;
static uint16_t g_flag_code;

static CGEventRef tap_cb_wrap(CGEventTapProxy proxy, CGEventType type, CGEventRef event, void *user) {
    if (type == kCGEventFlagsChanged || type == kCGEventKeyDown || type == kCGEventKeyUp) {
        g_flags = CGEventGetFlags(event);
        g_flag_code = (uint16_t)CGEventGetIntegerValueField(event, kCGKeyboardEventKeycode);
    }
    return tap_cb(proxy, type, event, user);
}

uint64_t hf_mac_last_flags(void) { return g_flags; }
uint16_t hf_mac_last_flag_code(void) { return g_flag_code; }

static hf_tick_cb g_tick;
static IOHIDManagerRef g_hid;
static int g_keyboard_started = 0;

static void activate_app(void) {
    Class app_class = objc_getClass("NSApplication");
    SEL shared = sel_registerName("sharedApplication");
    SEL policy = sel_registerName("setActivationPolicy:");
    SEL finish = sel_registerName("finishLaunching");
    SEL activate = sel_registerName("activateIgnoringOtherApps:");
    id (*msg_id)(id, SEL) = (id (*)(id, SEL))objc_msgSend;
    void (*msg_void)(id, SEL) = (void (*)(id, SEL))objc_msgSend;
    void (*msg_long)(id, SEL, long) = (void (*)(id, SEL, long))objc_msgSend;
    void (*msg_bool)(id, SEL, BOOL) = (void (*)(id, SEL, BOOL))objc_msgSend;
    id app = msg_id((id)app_class, shared);
    msg_long(app, policy, 0);
    msg_void(app, finish);
    msg_bool(app, activate, YES);
}

static uint16_t hid_to_mac(uint32_t usage) {
    switch (usage) {
    case 0xE0: return 59;
    case 0xE4: return 62;
    case 0xE1: return 56;
    case 0xE5: return 60;
    case 0xE2: return 58;
    case 0xE6: return 61;
    case 0xE3: return 55;
    case 0xE7: return 54;
    case 0x2C: return 49;
    case 0x2B: return 48;
    case 0x2A: return 51;
    case 0x29: return 53;
    default: break;
    }
    static const uint16_t letters[26] = {
        0, 11, 8, 2, 14, 3, 5, 4, 34, 38, 40, 37, 46, 45, 31, 35, 12, 15, 1, 17, 32, 9, 13, 7, 16, 6,
    };
    if (usage >= 0x04 && usage <= 0x1D) {
        return letters[usage - 0x04];
    }
    static const uint16_t digits[10] = {
        0x12, 0x13, 0x14, 0x15, 0x17, 0x16, 0x1A, 0x1C, 0x19, 0x1D,
    };
    if (usage >= 0x1E && usage <= 0x27) {
        return digits[usage - 0x1E];
    }
    return 0xFFFF;
}

static void hid_value(void *context, IOReturn result, void *sender, IOHIDValueRef value) {
    (void)context;
    (void)result;
    (void)sender;
    IOHIDElementRef element = IOHIDValueGetElement(value);
    if (element == NULL || IOHIDElementGetUsagePage(element) != 0x07 || g_cb == NULL) {
        return;
    }
    uint16_t code = hid_to_mac(IOHIDElementGetUsage(element));
    if (code == 0xFFFF) {
        return;
    }
    int down = IOHIDValueGetIntegerValue(value) != 0;
    fprintf(stderr, "hyperfurion-dictation: key arrived\n");
    fflush(stderr);
    g_cb(code, down ? 1 : 0, g_user);
}

static int install_keyboard(void) {
    if (g_hid != NULL) {
        return 1;
    }
    g_hid = IOHIDManagerCreate(kCFAllocatorDefault, kIOHIDOptionsTypeNone);
    if (g_hid == NULL) {
        return 0;
    }
    int page = 0x01;
    int usage = 0x06;
    CFNumberRef page_num = CFNumberCreate(kCFAllocatorDefault, kCFNumberIntType, &page);
    CFNumberRef usage_num = CFNumberCreate(kCFAllocatorDefault, kCFNumberIntType, &usage);
    const void *keys[] = { CFSTR(kIOHIDDeviceUsagePageKey), CFSTR(kIOHIDDeviceUsageKey) };
    const void *vals[] = { page_num, usage_num };
    CFDictionaryRef match = CFDictionaryCreate(kCFAllocatorDefault, keys, vals, 2,
                                               &kCFTypeDictionaryKeyCallBacks, &kCFTypeDictionaryValueCallBacks);
    IOHIDManagerSetDeviceMatching(g_hid, match);
    CFRelease(match);
    CFRelease(page_num);
    CFRelease(usage_num);
    IOHIDManagerRegisterInputValueCallback(g_hid, hid_value, NULL);
    IOHIDManagerScheduleWithRunLoop(g_hid, CFRunLoopGetMain(), kCFRunLoopCommonModes);
    fprintf(stderr, "hyperfurion-dictation: asked macOS for Input Monitoring\n");
    fflush(stderr);
    bool allowed = IOHIDRequestAccess(kIOHIDRequestTypeListenEvent);
    fprintf(stderr, "hyperfurion-dictation: input monitoring request returned %d\n", allowed ? 1 : 0);
    fflush(stderr);
    IOReturn opened = IOHIDManagerOpen(g_hid, kIOHIDOptionsTypeNone);
    if (opened != kIOReturnSuccess) {
        fprintf(stderr, "hyperfurion-dictation: keyboard listen was refused (%08x)\n", (unsigned)opened);
        fflush(stderr);
        return 0;
    }
    fprintf(stderr, "hyperfurion-dictation: keyboard listen is on\n");
    fflush(stderr);
    return 1;
}

void hf_hotkey_run(hf_key_cb cb, hf_tick_cb tick, void *user) {
    g_cb = cb;
    g_tick = tick;
    g_user = user;
}

static void request_input_monitoring(void) {
    install_keyboard();
}

void hf_mac_pump(void) {
    if (!g_keyboard_started) {
        g_keyboard_started = 1;
        activate_app();
        CFRunLoopRef loop = CFRunLoopGetMain();
        CFRunLoopPerformBlock(loop, kCFRunLoopCommonModes, ^{
            request_input_monitoring();
        });
        CFRunLoopWakeUp(loop);
    }
    CFRunLoopRunInMode(kCFRunLoopDefaultMode, 0.02, false);
    if (g_tick != NULL) {
        g_tick(g_user);
    }
}

static void post_unicode(const UniChar *units, int count, int down) {
    CGEventRef event = CGEventCreateKeyboardEvent(NULL, 0, down ? true : false);
    if (event == NULL) {
        return;
    }
    CGEventKeyboardSetUnicodeString(event, (UniCharCount)count, units);
    CGEventSetFlags(event, 0);
    CGEventSetIntegerValueField(event, kCGEventSourceUserData, HFVK_TAG);
    CGEventPost(kCGHIDEventTap, event);
    CFRelease(event);
}

int hf_type_utf16(const uint16_t *units, int count) {
    if (units == NULL || count <= 0) {
        return 0;
    }
    post_unicode(units, count, 1);
    post_unicode(units, count, 0);
    return 0;
}

int hf_backspace(int count) {
    for (int i = 0; i < count; i++) {
        CGEventRef down = CGEventCreateKeyboardEvent(NULL, 51, true);
        CGEventRef up = CGEventCreateKeyboardEvent(NULL, 51, false);
        if (down == NULL || up == NULL) {
            if (down) CFRelease(down);
            if (up) CFRelease(up);
            return -1;
        }
        CGEventSetFlags(down, 0);
        CGEventSetFlags(up, 0);
        CGEventSetIntegerValueField(down, kCGEventSourceUserData, HFVK_TAG);
        CGEventSetIntegerValueField(up, kCGEventSourceUserData, HFVK_TAG);
        CGEventPost(kCGHIDEventTap, down);
        CGEventPost(kCGHIDEventTap, up);
        CFRelease(down);
        CFRelease(up);
    }
    return 0;
}
