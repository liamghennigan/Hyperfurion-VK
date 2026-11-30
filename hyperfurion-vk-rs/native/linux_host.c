/* Linux microphone (ALSA kernel interface), evdev hotkey, and uinput typing.
   No libasound. The Rust crate maps key codes and decides gestures. */
#define _GNU_SOURCE
#include <dirent.h>
#include <errno.h>
#include <fcntl.h>
#include <linux/input.h>
#include <linux/uinput.h>
#include <poll.h>
#include <sound/asound.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>
#include <sys/ioctl.h>
#include <unistd.h>

static void set_err(char *err, size_t n, const char *msg) {
    if (err == NULL || n == 0) {
        return;
    }
    snprintf(err, n, "%s", msg);
}

static void mask_only(struct snd_mask *mask, unsigned bit) {
    memset(mask->bits, 0, sizeof(mask->bits));
    mask->bits[bit / 32] |= 1u << (bit % 32);
}

static void interval_exact(struct snd_interval *interval, unsigned value) {
    interval->min = value;
    interval->max = value;
    interval->openmin = 0;
    interval->openmax = 0;
    interval->integer = 1;
    interval->empty = 0;
}

static void interval_range(struct snd_interval *interval, unsigned min, unsigned max) {
    interval->min = min;
    interval->max = max;
    interval->openmin = 0;
    interval->openmax = 0;
    interval->integer = 1;
    interval->empty = 0;
}

struct HfMic {
    int fd;
    unsigned rate;
    unsigned period;
};

static int configure_pcm(int fd, unsigned *rate, unsigned *period) {
    struct snd_pcm_hw_params hw;
    memset(&hw, 0, sizeof(hw));
    for (int i = 0; i <= SNDRV_PCM_HW_PARAM_LAST_MASK; i++) {
        memset(hw.masks[i].bits, 0xff, sizeof(hw.masks[i].bits));
    }
    for (size_t i = 0; i < sizeof(hw.intervals) / sizeof(hw.intervals[0]); i++) {
        hw.intervals[i].min = 0;
        hw.intervals[i].max = ~0u;
    }
    hw.rmask = ~0u;
    if (ioctl(fd, SNDRV_PCM_IOCTL_HW_REFINE, &hw) < 0) {
        return -1;
    }
    mask_only(&hw.masks[SNDRV_PCM_HW_PARAM_ACCESS], SNDRV_PCM_ACCESS_RW_INTERLEAVED);
    mask_only(&hw.masks[SNDRV_PCM_HW_PARAM_FORMAT], SNDRV_PCM_FORMAT_S16_LE);
    mask_only(&hw.masks[SNDRV_PCM_HW_PARAM_SUBFORMAT], SNDRV_PCM_SUBFORMAT_STD);
    const int first = SNDRV_PCM_HW_PARAM_FIRST_INTERVAL;
    interval_exact(&hw.intervals[SNDRV_PCM_HW_PARAM_CHANNELS - first], 1);
    interval_exact(&hw.intervals[SNDRV_PCM_HW_PARAM_RATE - first], 16000);
    interval_range(&hw.intervals[SNDRV_PCM_HW_PARAM_PERIOD_SIZE - first], 256, 2048);
    interval_range(&hw.intervals[SNDRV_PCM_HW_PARAM_PERIODS - first], 2, 4);
    hw.rmask = ~0u;
    if (ioctl(fd, SNDRV_PCM_IOCTL_HW_PARAMS, &hw) < 0) {
        return -1;
    }
    *rate = hw.intervals[SNDRV_PCM_HW_PARAM_RATE - first].min;
    *period = hw.intervals[SNDRV_PCM_HW_PARAM_PERIOD_SIZE - first].min;
    if (*period == 0) {
        *period = 800;
    }
    struct snd_pcm_sw_params sw;
    memset(&sw, 0, sizeof(sw));
    sw.tstamp_mode = SNDRV_PCM_TSTAMP_NONE;
    sw.period_step = 1;
    sw.avail_min = *period;
    sw.start_threshold = 1;
    sw.stop_threshold = (*period) * 4;
    sw.boundary = (*period) * 4;
    if (ioctl(fd, SNDRV_PCM_IOCTL_SW_PARAMS, &sw) < 0) {
        return -1;
    }
    if (ioctl(fd, SNDRV_PCM_IOCTL_PREPARE) < 0) {
        return -1;
    }
    return 0;
}

struct HfMic *hf_mic_open(char *err, size_t err_len) {
    DIR *dir = opendir("/dev/snd");
    if (dir == NULL) {
        set_err(err, err_len, "no ALSA devices in /dev/snd");
        return NULL;
    }
    int fd = -1;
    struct dirent *ent;
    while ((ent = readdir(dir)) != NULL) {
        if (strncmp(ent->d_name, "pcmC", 4) != 0) {
            continue;
        }
        size_t len = strlen(ent->d_name);
        if (len == 0 || ent->d_name[len - 1] != 'c') {
            continue;
        }
        char path[288];
        snprintf(path, sizeof(path), "/dev/snd/%s", ent->d_name);
        fd = open(path, O_RDWR | O_NONBLOCK);
        if (fd >= 0) {
            break;
        }
    }
    closedir(dir);
    if (fd < 0) {
        set_err(err, err_len, "could not open a capture device");
        return NULL;
    }
    unsigned rate = 0;
    unsigned period = 0;
    if (configure_pcm(fd, &rate, &period) < 0) {
        close(fd);
        set_err(err, err_len, "microphone rejected 16 kHz mono capture");
        return NULL;
    }
    int flags = fcntl(fd, F_GETFL, 0);
    if (flags >= 0) {
        fcntl(fd, F_SETFL, flags & ~O_NONBLOCK);
    }
    struct HfMic *mic = calloc(1, sizeof(*mic));
    if (mic == NULL) {
        close(fd);
        set_err(err, err_len, "out of memory");
        return NULL;
    }
    mic->fd = fd;
    mic->rate = rate == 0 ? 16000 : rate;
    mic->period = period;
    return mic;
}

int hf_mic_read(struct HfMic *mic, float *dst, int max_frames) {
    if (mic == NULL || dst == NULL || max_frames <= 0) {
        return -1;
    }
    int frames = max_frames;
    if ((unsigned)frames > mic->period && mic->period > 0) {
        frames = (int)mic->period;
    }
    int16_t *raw = calloc((size_t)frames, sizeof(int16_t));
    if (raw == NULL) {
        return -1;
    }
    struct snd_xferi xfer;
    memset(&xfer, 0, sizeof(xfer));
    xfer.buf = raw;
    xfer.frames = (snd_pcm_uframes_t)frames;
    if (ioctl(mic->fd, SNDRV_PCM_IOCTL_READI_FRAMES, &xfer) < 0) {
        free(raw);
        return -1;
    }
    int got = (int)xfer.result;
    if (got < 0) {
        free(raw);
        return -1;
    }
    if (got > frames) {
        got = frames;
    }
    for (int i = 0; i < got; i++) {
        dst[i] = (float)raw[i] / 32768.0f;
    }
    free(raw);
    if (mic->rate != 16000 && mic->rate > 0 && got > 0) {
        /* Linear resample into the front of dst. Crude, but the request was 16 kHz. */
        int out_n = (int)((int64_t)got * 16000 / mic->rate);
        if (out_n > got) {
            out_n = got;
        }
        if (out_n < 1) {
            out_n = 1;
        }
        for (int i = out_n - 1; i >= 0; i--) {
            int src = (int)((int64_t)i * mic->rate / 16000);
            if (src >= got) {
                src = got - 1;
            }
            dst[i] = dst[src];
        }
        got = out_n;
    }
    return got;
}

void hf_mic_close(struct HfMic *mic) {
    if (mic == NULL) {
        return;
    }
    ioctl(mic->fd, SNDRV_PCM_IOCTL_DROP);
    close(mic->fd);
    free(mic);
}

struct HfHotkey {
    struct pollfd fds[32];
    int count;
};

static int usable_keyboard(const char *node) {
    /* eventN -> /sys/class/input/eventN/device/name */
    const char *base = strrchr(node, '/');
    base = base == NULL ? node : base + 1;
    char path[320];
    snprintf(path, sizeof(path), "/sys/class/input/%s/device/name", base);
    FILE *file = fopen(path, "r");
    if (file == NULL) {
        return 1;
    }
    char name[128];
    if (fgets(name, sizeof(name), file) == NULL) {
        fclose(file);
        return 1;
    }
    fclose(file);
    if (strstr(name, "hyperfurion-dictation") != NULL || strstr(name, "voice-keyboard") != NULL) {
        return 0;
    }
    return 1;
}

static void scan_keys(struct HfHotkey *hk) {
    for (int i = 0; i < hk->count; i++) {
        close(hk->fds[i].fd);
    }
    hk->count = 0;
    DIR *dir = opendir("/dev/input");
    if (dir == NULL) {
        return;
    }
    struct dirent *ent;
    while ((ent = readdir(dir)) != NULL && hk->count < 32) {
        if (strncmp(ent->d_name, "event", 5) != 0) {
            continue;
        }
        char path[288];
        snprintf(path, sizeof(path), "/dev/input/%s", ent->d_name);
        if (!usable_keyboard(path)) {
            continue;
        }
        int fd = open(path, O_RDONLY | O_NONBLOCK);
        if (fd < 0) {
            continue;
        }
        unsigned long bits[(KEY_MAX + 8 * sizeof(unsigned long)) / (8 * sizeof(unsigned long))];
        memset(bits, 0, sizeof(bits));
        if (ioctl(fd, EVIOCGBIT(EV_KEY, sizeof(bits)), bits) < 0) {
            close(fd);
            continue;
        }
        /* KEY_V is 47. Keep devices that can produce it. */
        unsigned long word = bits[47 / (8 * sizeof(unsigned long))];
        if ((word & (1UL << (47 % (8 * sizeof(unsigned long))))) == 0) {
            close(fd);
            continue;
        }
        hk->fds[hk->count].fd = fd;
        hk->fds[hk->count].events = POLLIN;
        hk->fds[hk->count].revents = 0;
        hk->count++;
    }
    closedir(dir);
}

struct HfHotkey *hf_hotkey_open(void) {
    struct HfHotkey *hk = calloc(1, sizeof(*hk));
    if (hk == NULL) {
        return NULL;
    }
    scan_keys(hk);
    return hk;
}

int hf_hotkey_poll(struct HfHotkey *hk, uint16_t *codes, uint8_t *downs, int max_events, int timeout_ms) {
    if (hk == NULL || codes == NULL || downs == NULL || max_events <= 0) {
        return -1;
    }
    if (hk->count == 0) {
        scan_keys(hk);
        if (hk->count == 0) {
            poll(NULL, 0, timeout_ms > 0 ? timeout_ms : 200);
            return 0;
        }
    }
    int ready = poll(hk->fds, (nfds_t)hk->count, timeout_ms);
    if (ready < 0) {
        return -1;
    }
    int written = 0;
    for (int i = 0; i < hk->count && written < max_events; i++) {
        if ((hk->fds[i].revents & (POLLERR | POLLHUP | POLLNVAL)) != 0) {
            close(hk->fds[i].fd);
            hk->fds[i] = hk->fds[hk->count - 1];
            hk->count--;
            i--;
            continue;
        }
        if ((hk->fds[i].revents & POLLIN) == 0) {
            continue;
        }
        struct input_event events[16];
        ssize_t n = read(hk->fds[i].fd, events, sizeof(events));
        if (n < (ssize_t)sizeof(struct input_event)) {
            continue;
        }
        int count = (int)(n / (ssize_t)sizeof(struct input_event));
        for (int e = 0; e < count && written < max_events; e++) {
            if (events[e].type != EV_KEY || events[e].value == 2) {
                continue;
            }
            codes[written] = events[e].code;
            downs[written] = events[e].value == 1 ? 1 : 0;
            written++;
        }
    }
    return written;
}

void hf_hotkey_close(struct HfHotkey *hk) {
    if (hk == NULL) {
        return;
    }
    for (int i = 0; i < hk->count; i++) {
        close(hk->fds[i].fd);
    }
    free(hk);
}

static int emit_key(int fd, uint16_t code, int value) {
    struct input_event ev;
    memset(&ev, 0, sizeof(ev));
    ev.type = EV_KEY;
    ev.code = code;
    ev.value = value;
    if (write(fd, &ev, sizeof(ev)) != (ssize_t)sizeof(ev)) {
        return -1;
    }
    memset(&ev, 0, sizeof(ev));
    ev.type = EV_SYN;
    ev.code = SYN_REPORT;
    if (write(fd, &ev, sizeof(ev)) != (ssize_t)sizeof(ev)) {
        return -1;
    }
    return 0;
}

int hf_uinput_open(char *err, size_t err_len) {
    int fd = open("/dev/uinput", O_WRONLY | O_NONBLOCK);
    if (fd < 0) {
        set_err(err, err_len, "cannot open /dev/uinput (the user needs access to the virtual keyboard)");
        return -1;
    }
    if (ioctl(fd, UI_SET_EVBIT, EV_KEY) < 0 || ioctl(fd, UI_SET_EVBIT, EV_SYN) < 0) {
        close(fd);
        set_err(err, err_len, "uinput rejected the virtual keyboard");
        return -1;
    }
    for (int code = 1; code < 120; code++) {
        ioctl(fd, UI_SET_KEYBIT, code);
    }
    struct uinput_setup setup;
    memset(&setup, 0, sizeof(setup));
    setup.id.bustype = BUS_USB;
    setup.id.vendor = 0x4846;
    setup.id.product = 0x564b;
    snprintf(setup.name, sizeof(setup.name), "hyperfurion-dictation");
    if (ioctl(fd, UI_DEV_SETUP, &setup) < 0 || ioctl(fd, UI_DEV_CREATE) < 0) {
        close(fd);
        set_err(err, err_len, "could not create the virtual keyboard");
        return -1;
    }
    return fd;
}

int hf_uinput_stroke(int fd, uint16_t code, int shift) {
    if (fd < 0) {
        return -1;
    }
    if (shift && emit_key(fd, KEY_LEFTSHIFT, 1) < 0) {
        return -1;
    }
    if (emit_key(fd, code, 1) < 0 || emit_key(fd, code, 0) < 0) {
        return -1;
    }
    if (shift && emit_key(fd, KEY_LEFTSHIFT, 0) < 0) {
        return -1;
    }
    return 0;
}

int hf_uinput_backspace(int fd, int count) {
    if (fd < 0) {
        return -1;
    }
    for (int i = 0; i < count; i++) {
        if (emit_key(fd, KEY_BACKSPACE, 1) < 0 || emit_key(fd, KEY_BACKSPACE, 0) < 0) {
            return -1;
        }
    }
    return 0;
}

void hf_uinput_close(int fd) {
    if (fd >= 0) {
        ioctl(fd, UI_DEV_DESTROY);
        close(fd);
    }
}
