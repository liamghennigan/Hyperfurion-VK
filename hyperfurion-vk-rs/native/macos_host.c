/* macOS microphone, hotkey tap, and Unicode typing. Linked only on Darwin. */
#include <ApplicationServices/ApplicationServices.h>
#include <AudioToolbox/AudioQueue.h>
#include <CoreFoundation/CoreFoundation.h>
#include <CoreGraphics/CoreGraphics.h>
#include <mach-o/dyld.h>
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

static int request_accessibility(void) {
    const void *key = kAXTrustedCheckOptionPrompt;
    const void *value = kCFBooleanTrue;
    CFDictionaryRef options = CFDictionaryCreate(
        kCFAllocatorDefault, &key, &value, 1, &kCFTypeDictionaryKeyCallBacks, &kCFTypeDictionaryValueCallBacks);
    Boolean trusted = options == NULL ? AXIsProcessTrusted() : AXIsProcessTrustedWithOptions(options);
    if (options != NULL) {
        CFRelease(options);
    }
    return trusted ? 1 : 0;
}

static void note_accessibility(const char *path) {
    fprintf(stderr, "hyperfurion-dictation: event tap was refused. Asked macOS to show the Accessibility prompt for %s\n", path);
    fflush(stderr);
}

static int install_default_tap(CGEventMask mask, CFRunLoopSourceRef *source) {
    CFMachPortRef tap = CGEventTapCreate(kCGSessionEventTap, kCGHeadInsertEventTap, kCGEventTapOptionDefault, mask,
                                         tap_cb_wrap, NULL);
    if (tap == NULL) {
        return 0;
    }
    g_tap = tap;
    g_swallow_enabled = 1;
    *source = CFMachPortCreateRunLoopSource(NULL, g_tap, 0);
    CFRunLoopAddSource(CFRunLoopGetCurrent(), *source, kCFRunLoopCommonModes);
    CGEventTapEnable(g_tap, true);
    fprintf(stderr, "hyperfurion-dictation: hotkey tap is on\n");
    fflush(stderr);
    return 1;
}

void hf_hotkey_run(hf_key_cb cb, hf_tick_cb tick, void *user) {
    g_cb = cb;
    g_user = user;
    char path[4096];
    uint32_t path_size = sizeof(path);
    if (_NSGetExecutablePath(path, &path_size) != 0) {
        snprintf(path, sizeof(path), "hyperfurion-dictation");
    }
    CGEventMask mask = (CGEventMask)(1ULL << kCGEventKeyDown) | (1ULL << kCGEventKeyUp) |
                       (1ULL << kCGEventFlagsChanged);
    request_accessibility();
    CFRunLoopSourceRef source = NULL;
    int announced = 0;
    for (;;) {
        if (g_tap == NULL && !install_default_tap(mask, &source) && !announced) {
            note_accessibility(path);
            announced = 1;
        }
        CFRunLoopRunInMode(kCFRunLoopDefaultMode, 0.5, false);
        if (tick != NULL) {
            tick(user);
        }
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
