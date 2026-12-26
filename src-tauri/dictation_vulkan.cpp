#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <fcntl.h>
#include <io.h>
#include <cstdio>
#include <vector>
#include "whisper.h"
#include "ggml-backend.h"

int wmain(int argc, wchar_t **argv) {
    if (argc != 3) return 1;
    SetErrorMode(SEM_FAILCRITICALERRORS | SEM_NOGPFAULTERRORBOX);
    SetDefaultDllDirectories(LOAD_LIBRARY_SEARCH_APPLICATION_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32);
    auto whisper = LoadLibraryW(L"whisper.dll");
    auto registry = GetModuleHandleW(L"ggml-whisper.dll");
    auto base = GetModuleHandleW(L"ggml-base-whisper.dll");
    if (!whisper || !registry || !base) return 2;

#define LOAD(module, name) \
    auto name = reinterpret_cast<decltype(&::name)>(GetProcAddress(module, #name)); \
    if (!name) return 3
    LOAD(registry, ggml_backend_dev_count);
    LOAD(registry, ggml_backend_dev_get);
    LOAD(base, ggml_backend_dev_type);
    LOAD(base, ggml_backend_dev_description);
    LOAD(whisper, whisper_context_default_params);
    LOAD(whisper, whisper_init_from_file_with_params);
    LOAD(whisper, whisper_full_default_params);
    LOAD(whisper, whisper_full);
    LOAD(whisper, whisper_full_n_segments);
    LOAD(whisper, whisper_full_get_segment_text);
    LOAD(whisper, whisper_free);
#undef LOAD

    int gpu = -1;
    int index = 0;
    for (size_t i = 0; i < ggml_backend_dev_count(); ++i) {
        auto device = ggml_backend_dev_get(i);
        auto type = ggml_backend_dev_type(device);
        if (type != GGML_BACKEND_DEVICE_TYPE_GPU && type != GGML_BACKEND_DEVICE_TYPE_IGPU) continue;
        if (gpu < 0 || type == GGML_BACKEND_DEVICE_TYPE_GPU) {
            gpu = index;
            fprintf(stderr, "Vulkan device: %s\n", ggml_backend_dev_description(device));
            if (type == GGML_BACKEND_DEVICE_TYPE_GPU) break;
        }
        ++index;
    }
    if (gpu < 0) return 4;

    char prompt[1024];
    if (!WideCharToMultiByte(CP_UTF8, 0, argv[2], -1, prompt, sizeof(prompt), nullptr, nullptr)) return 5;
    _setmode(_fileno(stdin), _O_BINARY);
    std::vector<float> samples;
    short block[4096];
    while (size_t count = fread(block, sizeof(short), 4096, stdin)) {
        if (samples.size() + count > 16000 * 120) return 6;
        for (size_t i = 0; i < count; ++i) samples.push_back(block[i] / 32768.0f);
    }
    if (samples.empty() || ferror(stdin)) return 6;

    auto config = whisper_context_default_params();
    config.use_gpu = true;
    config.gpu_device = gpu;
    auto ctx = whisper_init_from_file_with_params("../ggml-large-v3-turbo-q5_0.bin", config);
    if (!ctx) return 7;
    auto params = whisper_full_default_params(WHISPER_SAMPLING_GREEDY);
    params.language = wcscmp(argv[1], L"ko") == 0 ? "ko" : "en";
    params.initial_prompt = prompt;
    params.greedy.best_of = 1;
    params.print_progress = params.print_realtime = params.print_timestamps = false;
    params.no_timestamps = true;
    int result = whisper_full(ctx, params, samples.data(), static_cast<int>(samples.size()));
    if (result == 0) {
        for (int i = 0; i < whisper_full_n_segments(ctx); ++i)
            puts(whisper_full_get_segment_text(ctx, i));
    }
    whisper_free(ctx);
    return result;
}
