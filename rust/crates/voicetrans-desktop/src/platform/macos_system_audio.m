// System audio capture on macOS (14.2+) through a Core Audio process tap: what the browser, Teams or a video
// player sends to the speakers, before it is played, without the microphone and without a virtual audio driver.
//
// A global tap (every process) is wrapped in a private aggregate device whose IOProc hands float32 frames to the
// Rust callback. The user grants "System Audio Recording" once (Privacy & Security). Without that permission the
// tap delivers silence, so the permission is checked first through TCC.

#import <Foundation/Foundation.h>
#import <CoreAudio/CoreAudio.h>
#import <CoreAudio/AudioHardwareTapping.h>
#import <CoreAudio/CATapDescription.h>
#include <dlfcn.h>
#include <stdio.h>

typedef void (*vt_audio_cb)(void *ctx, const float *samples, uint32_t frames, uint32_t channels, double sample_rate);

static AudioObjectID g_tap = kAudioObjectUnknown;
static AudioObjectID g_aggregate = kAudioObjectUnknown;
static AudioDeviceIOProcID g_proc = NULL;
static vt_audio_cb g_cb = NULL;
static void *g_ctx = NULL;
static double g_rate = 48000.0;

enum { VT_SCRATCH_FRAMES = 16384 };
static float g_scratch[VT_SCRATCH_FRAMES];

static OSStatus io_proc(AudioObjectID device, const AudioTimeStamp *now, const AudioBufferList *input,
                        const AudioTimeStamp *input_time, AudioBufferList *output,
                        const AudioTimeStamp *output_time, void *client) {
    (void)device; (void)now; (void)input_time; (void)output; (void)output_time; (void)client;
    if (!g_cb || !input || input->mNumberBuffers == 0) return noErr;
    if (input->mNumberBuffers == 1) {
        const AudioBuffer *b = &input->mBuffers[0];
        UInt32 channels = b->mNumberChannels ? b->mNumberChannels : 1;
        UInt32 frames = b->mDataByteSize / (UInt32)(sizeof(float) * channels);
        if (b->mData && frames) g_cb(g_ctx, (const float *)b->mData, frames, channels, g_rate);
        return noErr;
    }
    // Non-interleaved: one buffer per channel. Average them into a mono scratch buffer.
    UInt32 frames = input->mBuffers[0].mDataByteSize / sizeof(float);
    if (frames > VT_SCRATCH_FRAMES) frames = VT_SCRATCH_FRAMES;
    for (UInt32 i = 0; i < frames; i++) g_scratch[i] = 0.0f;
    UInt32 used = 0;
    for (UInt32 c = 0; c < input->mNumberBuffers; c++) {
        const float *d = (const float *)input->mBuffers[c].mData;
        if (!d || input->mBuffers[c].mDataByteSize / sizeof(float) < frames) continue;
        for (UInt32 i = 0; i < frames; i++) g_scratch[i] += d[i];
        used++;
    }
    if (used == 0) return noErr;
    for (UInt32 i = 0; i < frames; i++) g_scratch[i] /= (float)used;
    g_cb(g_ctx, g_scratch, frames, 1, g_rate);
    return noErr;
}

// TCC (private, as used by Apple's own sample and AudioCap): 0 = granted, 1 = denied, other = not asked yet.
typedef int (*tcc_preflight_fn)(CFStringRef service, CFDictionaryRef options);
typedef void (*tcc_request_fn)(CFStringRef service, CFDictionaryRef options, void (^completion)(BOOL granted));

// Returns 1 when granted, 0 when denied (asks the user if they have not answered yet; waits up to 2 minutes),
// -1 when the permission state cannot be read (the caller then just tries).
static int vt_audio_capture_permission(void) {
    void *tcc = dlopen("/System/Library/PrivateFrameworks/TCC.framework/Versions/A/TCC", RTLD_NOW);
    if (!tcc) return -1;
    tcc_preflight_fn preflight = (tcc_preflight_fn)dlsym(tcc, "TCCAccessPreflight");
    tcc_request_fn request = (tcc_request_fn)dlsym(tcc, "TCCAccessRequest");
    if (!preflight || !request) return -1;
    CFStringRef service = CFSTR("kTCCServiceAudioCapture");
    int state = preflight(service, NULL);
    if (state == 0) return 1;
    if (state == 1) return 0;
    dispatch_semaphore_t done = dispatch_semaphore_create(0);
    __block BOOL granted = NO;
    request(service, NULL, ^(BOOL ok) { granted = ok; dispatch_semaphore_signal(done); });
    if (dispatch_semaphore_wait(done, dispatch_time(DISPATCH_TIME_NOW, 120LL * NSEC_PER_SEC)) != 0) return 0;
    return granted ? 1 : 0;
}

static void set_error(char *err, int len, const char *msg, OSStatus status) {
    if (!err || len <= 0) return;
    if (status) snprintf(err, (size_t)len, "%s (OSStatus %d)", msg, (int)status);
    else snprintf(err, (size_t)len, "%s", msg);
}

void vt_system_audio_stop(void) {
    if (g_aggregate != kAudioObjectUnknown && g_proc) {
        AudioDeviceStop(g_aggregate, g_proc);
        AudioDeviceDestroyIOProcID(g_aggregate, g_proc);
    }
    g_proc = NULL;
    if (g_aggregate != kAudioObjectUnknown) AudioHardwareDestroyAggregateDevice(g_aggregate);
    g_aggregate = kAudioObjectUnknown;
    if (g_tap != kAudioObjectUnknown) {
        if (@available(macOS 14.2, *)) AudioHardwareDestroyProcessTap(g_tap);
    }
    g_tap = kAudioObjectUnknown;
    g_cb = NULL;
    g_ctx = NULL;
}

// 0 on success. Codes: 1 = macOS too old, 2 = permission denied, 3 = Core Audio error (message in `err`).
int vt_system_audio_start(vt_audio_cb cb, void *ctx, char *err, int err_len) {
    @autoreleasepool {
        if (@available(macOS 14.2, *)) {
        } else {
            set_error(err, err_len, "macOS 14.2 or later is needed to capture system audio", 0);
            return 1;
        }
        vt_system_audio_stop();
        if (vt_audio_capture_permission() == 0) {
            set_error(err, err_len, "System Audio Recording permission denied", 0);
            return 2;
        }

        CATapDescription *tap = [[CATapDescription alloc] initStereoGlobalTapButExcludeProcesses:@[]];
        tap.name = @"VoiceTrans VI";
        tap.privateTap = YES;
        tap.muteBehavior = CATapUnmuted;
        OSStatus st = AudioHardwareCreateProcessTap(tap, &g_tap);
        if (st != noErr) {
            g_tap = kAudioObjectUnknown;
            set_error(err, err_len, "AudioHardwareCreateProcessTap failed", st);
            return 3;
        }

        AudioObjectPropertyAddress fmt_addr = {kAudioTapPropertyFormat, kAudioObjectPropertyScopeGlobal,
                                               kAudioObjectPropertyElementMain};
        AudioStreamBasicDescription fmt = {0};
        UInt32 size = sizeof(fmt);
        if (AudioObjectGetPropertyData(g_tap, &fmt_addr, 0, NULL, &size, &fmt) == noErr && fmt.mSampleRate > 0) {
            g_rate = fmt.mSampleRate;
        }

        NSString *tap_uid = tap.UUID.UUIDString;
        NSDictionary *desc = @{
            @kAudioAggregateDeviceNameKey: @"VoiceTrans VI system audio",
            @kAudioAggregateDeviceUIDKey: [[NSUUID UUID] UUIDString],
            @kAudioAggregateDeviceIsPrivateKey: @YES,
            @kAudioAggregateDeviceIsStackedKey: @NO,
            @kAudioAggregateDeviceTapAutoStartKey: @YES,
            @kAudioAggregateDeviceTapListKey: @[ @{
                @kAudioSubTapUIDKey: tap_uid,
                @kAudioSubTapDriftCompensationKey: @YES,
            } ],
        };
        st = AudioHardwareCreateAggregateDevice((__bridge CFDictionaryRef)desc, &g_aggregate);
        if (st != noErr) {
            g_aggregate = kAudioObjectUnknown;
            vt_system_audio_stop();
            set_error(err, err_len, "AudioHardwareCreateAggregateDevice failed", st);
            return 3;
        }

        g_cb = cb;
        g_ctx = ctx;
        st = AudioDeviceCreateIOProcID(g_aggregate, io_proc, NULL, &g_proc);
        if (st != noErr) {
            g_proc = NULL;
            vt_system_audio_stop();
            set_error(err, err_len, "AudioDeviceCreateIOProcID failed", st);
            return 3;
        }
        st = AudioDeviceStart(g_aggregate, g_proc);
        if (st != noErr) {
            vt_system_audio_stop();
            set_error(err, err_len, "AudioDeviceStart failed", st);
            return 3;
        }
        return 0;
    }
}
