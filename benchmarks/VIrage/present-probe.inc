// Record application present attempts at the entry to the existing DXGI hook.
bool BenchmarkPresent(IDXGISwapChain* chain) {
    struct Output {
        bool enabled = false;
        HANDLE file = INVALID_HANDLE_VALUE;
        LARGE_INTEGER frequency{};
        Output() {
            wchar_t path[32768];
            const DWORD length = GetEnvironmentVariableW(
                L"BENCHMARK_FRAME_FILE", path, static_cast<DWORD>(sizeof(path) / sizeof(*path)));
            enabled = length > 0;
            if (!enabled || length >= sizeof(path) / sizeof(*path)) return;
            if (!QueryPerformanceFrequency(&frequency)) return;
            file = CreateFileW(path, FILE_APPEND_DATA, FILE_SHARE_READ, nullptr, CREATE_NEW,
                               FILE_ATTRIBUTE_NORMAL, nullptr);
            if (file == INVALID_HANDLE_VALUE) return;
            constexpr char header[] = "qpc_ticks,qpc_hz,swap_chain\n";
            DWORD written = 0;
            WriteFile(file, header, sizeof(header) - 1, &written, nullptr);
        }
        ~Output() {
            if (file != INVALID_HANDLE_VALUE) CloseHandle(file);
        }
    };
    static Output output;
    if (output.file != INVALID_HANDLE_VALUE) {
        LARGE_INTEGER now{};
        if (QueryPerformanceCounter(&now)) {
            char line[96];
            const int length = std::snprintf(line, sizeof(line), "%lld,%lld,%p\n",
                now.QuadPart, output.frequency.QuadPart, static_cast<void*>(chain));
            if (length > 0 && length < sizeof(line)) {
                DWORD written = 0;
                WriteFile(output.file, line, static_cast<DWORD>(length), &written, nullptr);
            }
        }
    }
    return output.enabled;
}
