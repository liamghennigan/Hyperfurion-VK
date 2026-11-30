/* Windows microphone (waveIn), low-level hotkey hook, and Unicode typing. */
#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <mmsystem.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

static void set_err(char *err, size_t n, const char *msg) {
    if (err != NULL && n > 0) {
        snprintf(err, n, "%s", msg);
    }
}

typedef struct HfMic {
    HWAVEIN handle;
    WAVEHDR headers[2];
    int16_t storage[2][1600];
    HANDLE event;
} HfMic;

struct HfMic *hf_mic_open(char *err, size_t err_len) {
    HfMic *mic = calloc(1, sizeof(*mic));
    if (mic == NULL) {
        set_err(err, err_len, "out of memory");
        return NULL;
    }
    mic->event = CreateEventW(NULL, FALSE, FALSE, NULL);
    WAVEFORMATEX fmt;
    memset(&fmt, 0, sizeof(fmt));
    fmt.wFormatTag = WAVE_FORMAT_PCM;
    fmt.nChannels = 1;
    fmt.nSamplesPerSec = 16000;
    fmt.wBitsPerSample = 16;
    fmt.nBlockAlign = 2;
    fmt.nAvgBytesPerSec = 32000;
    MMRESULT result = waveInOpen(&mic->handle, WAVE_MAPPER, &fmt, (DWORD_PTR)mic->event, 0, CALLBACK_EVENT);
    if (result != MMSYSERR_NOERROR) {
        CloseHandle(mic->event);
        free(mic);
        set_err(err, err_len, "could not open the microphone");
        return NULL;
    }
    for (int i = 0; i < 2; i++) {
        mic->headers[i].lpData = (LPSTR)mic->storage[i];
        mic->headers[i].dwBufferLength = sizeof(mic->storage[i]);
        waveInPrepareHeader(mic->handle, &mic->headers[i], sizeof(WAVEHDR));
        waveInAddBuffer(mic->handle, &mic->headers[i], sizeof(WAVEHDR));
    }
    if (waveInStart(mic->handle) != MMSYSERR_NOERROR) {
        waveInClose(mic->handle);
        CloseHandle(mic->event);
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
    for (int i = 0; i < 2; i++) {
        if ((mic->headers[i].dwFlags & WHDR_DONE) == 0) {
            continue;
        }
        int frames = (int)(mic->headers[i].dwBytesRecorded / 2);
        if (frames > max_frames) {
            frames = max_frames;
        }
        for (int s = 0; s < frames; s++) {
            dst[s] = (float)mic->storage[i][s] / 32768.0f;
        }
        mic->headers[i].dwFlags = 0;
        mic->headers[i].dwBytesRecorded = 0;
        waveInAddBuffer(mic->handle, &mic->headers[i], sizeof(WAVEHDR));
        return frames;
    }
    WaitForSingleObject(mic->event, 50);
    return 0;
}

void hf_mic_close(struct HfMic *mic) {
    if (mic == NULL) {
        return;
    }
    waveInReset(mic->handle);
    waveInStop(mic->handle);
    for (int i = 0; i < 2; i++) {
        waveInUnprepareHeader(mic->handle, &mic->headers[i], sizeof(WAVEHDR));
    }
    waveInClose(mic->handle);
    CloseHandle(mic->event);
    free(mic);
}

typedef int (*hf_key_cb)(uint16_t code, int down, void *user);
typedef void (*hf_tick_cb)(void *user);
static hf_key_cb g_cb;
static void *g_user;
static HHOOK g_hook;

static LRESULT CALLBACK hook_proc(int code, WPARAM wparam, LPARAM lparam) {
    if (code >= 0 && g_cb != NULL) {
        KBDLLHOOKSTRUCT *kb = (KBDLLHOOKSTRUCT *)lparam;
        int down = (wparam == WM_KEYDOWN || wparam == WM_SYSKEYDOWN);
        int up = (wparam == WM_KEYUP || wparam == WM_SYSKEYUP);
        if ((down || up) && (kb->flags & LLKHF_INJECTED) == 0) {
            /* AltGr's fake left Ctrl is not Control. */
            if (!(kb->vkCode == VK_LCONTROL && (kb->scanCode & 0x200))) {
                if (g_cb((uint16_t)kb->vkCode, down ? 1 : 0, g_user)) {
                    return 1;
                }
            }
        }
    }
    return CallNextHookEx(g_hook, code, wparam, lparam);
}

void hf_hotkey_run(hf_key_cb cb, hf_tick_cb tick, void *user) {
    g_cb = cb;
    g_user = user;
    g_hook = SetWindowsHookExW(WH_KEYBOARD_LL, hook_proc, GetModuleHandleW(NULL), 0);
    if (g_hook == NULL) {
        return;
    }
    SetTimer(NULL, 1, 40, NULL);
    MSG msg;
    while (GetMessageW(&msg, NULL, 0, 0) > 0) {
        if (msg.message == WM_TIMER && tick != NULL) {
            tick(user);
        }
        TranslateMessage(&msg);
        DispatchMessageW(&msg);
    }
    UnhookWindowsHookEx(g_hook);
    g_hook = NULL;
}

static void release_modifiers(void) {
    const WORD mods[] = {VK_LCONTROL, VK_RCONTROL, VK_LMENU, VK_RMENU, VK_LWIN, VK_RWIN, VK_LSHIFT, VK_RSHIFT};
    int held[8];
    int count = 0;
    int menu = 0;
    for (int i = 0; i < 8; i++) {
        if (GetAsyncKeyState(mods[i]) & 0x8000) {
            held[count++] = mods[i];
            if (mods[i] == VK_LMENU || mods[i] == VK_RMENU || mods[i] == VK_LWIN || mods[i] == VK_RWIN) {
                menu = 1;
            }
        }
    }
    if (count == 0) {
        return;
    }
    INPUT inputs[16];
    int n = 0;
    memset(inputs, 0, sizeof(inputs));
    if (menu) {
        inputs[n].type = INPUT_KEYBOARD;
        inputs[n].ki.wVk = 0xE8;
        n++;
        inputs[n].type = INPUT_KEYBOARD;
        inputs[n].ki.wVk = 0xE8;
        inputs[n].ki.dwFlags = KEYEVENTF_KEYUP;
        n++;
    }
    for (int i = 0; i < count && n < 16; i++) {
        inputs[n].type = INPUT_KEYBOARD;
        inputs[n].ki.wVk = (WORD)held[i];
        inputs[n].ki.dwFlags = KEYEVENTF_KEYUP;
        n++;
    }
    SendInput((UINT)n, inputs, sizeof(INPUT));
}

int hf_type_utf16(const uint16_t *units, int count) {
    if (units == NULL || count <= 0) {
        return 0;
    }
    release_modifiers();
    for (int i = 0; i < count; i++) {
        INPUT pair[2];
        memset(pair, 0, sizeof(pair));
        pair[0].type = INPUT_KEYBOARD;
        pair[0].ki.wScan = units[i];
        pair[0].ki.dwFlags = KEYEVENTF_UNICODE;
        pair[1].type = INPUT_KEYBOARD;
        pair[1].ki.wScan = units[i];
        pair[1].ki.dwFlags = KEYEVENTF_UNICODE | KEYEVENTF_KEYUP;
        SendInput(2, pair, sizeof(INPUT));
    }
    return 0;
}

int hf_backspace(int count) {
    release_modifiers();
    for (int i = 0; i < count; i++) {
        INPUT pair[2];
        memset(pair, 0, sizeof(pair));
        pair[0].type = INPUT_KEYBOARD;
        pair[0].ki.wVk = VK_BACK;
        pair[1].type = INPUT_KEYBOARD;
        pair[1].ki.wVk = VK_BACK;
        pair[1].ki.dwFlags = KEYEVENTF_KEYUP;
        SendInput(2, pair, sizeof(INPUT));
    }
    return 0;
}
