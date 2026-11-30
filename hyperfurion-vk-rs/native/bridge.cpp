// Stable C ABI over whisper.cpp. The Rust crate links this object and does
// not depend on a speech crate.
#include "whisper.h"

#include <cstring>
#include <string>

extern "C" {

void *hf_whisper_load(const void *data, size_t len) {
    if (data == nullptr || len == 0) {
        return nullptr;
    }
    whisper_context_params params = whisper_context_default_params();
    params.use_gpu = false;
    return whisper_init_from_buffer_with_params(const_cast<void *>(data), len, params);
}

void hf_whisper_free(void *ctx) {
    if (ctx != nullptr) {
        whisper_free(static_cast<whisper_context *>(ctx));
    }
}

// Writes a NUL-terminated transcript into `out`. Returns the byte length,
// or -1 when the model fails. `n` is the number of mono f32 samples at 16 kHz.
int hf_whisper_transcribe(void *ctx, const float *samples, int n, char *out, int out_len) {
    if (ctx == nullptr || out == nullptr || out_len < 2) {
        return -1;
    }
    out[0] = '\0';
    if (samples == nullptr || n <= 0) {
        return 0;
    }
    whisper_full_params params = whisper_full_default_params(WHISPER_SAMPLING_GREEDY);
    params.print_progress = false;
    params.print_realtime = false;
    params.print_timestamps = false;
    params.print_special = false;
    params.translate = false;
    params.no_context = true;
    params.single_segment = false;
    params.suppress_blank = true;
    params.language = "en";
    params.n_threads = 2;
    auto *wctx = static_cast<whisper_context *>(ctx);
    if (whisper_full(wctx, params, samples, n) != 0) {
        return -1;
    }
    std::string text;
    const int segments = whisper_full_n_segments(wctx);
    for (int i = 0; i < segments; ++i) {
        const char *piece = whisper_full_get_segment_text(wctx, i);
        if (piece != nullptr) {
            text += piece;
        }
    }
    while (!text.empty() && (text.front() == ' ' || text.front() == '\n')) {
        text.erase(text.begin());
    }
    if (static_cast<int>(text.size()) >= out_len) {
        text.resize(static_cast<size_t>(out_len - 1));
        // Do not cut a UTF-8 sequence in half.
        while (!text.empty() && (static_cast<unsigned char>(text.back()) & 0xC0) == 0x80) {
            text.pop_back();
        }
    }
    std::memcpy(out, text.data(), text.size());
    out[text.size()] = '\0';
    return static_cast<int>(text.size());
}

}
