#pragma once

#include <shvi/natives_full.hpp>
#include <windows.h>
#include <share.h>

#include <cmath>
#include <cstdio>
#include <cstdlib>
#include <memory>
#include <string>
#include <thread>

namespace N = shvi::nativedb;
inline long long ticks() {
    LARGE_INTEGER value{};
    QueryPerformanceCounter(&value);
    return value.QuadPart;
}

inline bool usable(N::Vec3 position) {
    return std::isfinite(position.x) && std::isfinite(position.y) && std::isfinite(position.z)
        && (position.x != 0 || position.y != 0 || position.z != 0);
}

inline float distance(N::Vec3 a, N::Vec3 b) {
    return std::hypot(std::hypot(a.x - b.x, a.y - b.y), a.z - b.z);
}

// The port's launch input presses A once. A title screen that comes up later waits for a
// button until the startup timeout. From the moment the plugin loads, press A (Enter, which
// the keyboard's stand-in pad maps to A) every 10 s through the port's scripted-keys file,
// which the game reads with or without focus, until ScriptHook logs the first linked script.
inline bool title_screen_passed(const std::wstring& log) {
    std::FILE* file = _wfsopen(log.c_str(), L"rb", _SH_DENYNO);
    if (!file) return false;
    std::string text;
    char buffer[65536];
    for (std::size_t read; (read = std::fread(buffer, 1, sizeof(buffer), file)) > 0;) text.append(buffer, read);
    std::fclose(file);
    return text.find("script linked ") != std::string::npos;
}

inline void press_through_title_screen(const void* anchor) {
    HMODULE plugin{};
    if (!GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                            static_cast<LPCWSTR>(anchor), &plugin)) return;
    wchar_t keys[MAX_PATH]{};
    DWORD length = 0;
    for (const auto* name : {L"VICTORY_KEYS_FILE", L"KELVAROQ_KEYS_FILE"}) {
        length = GetEnvironmentVariableW(name, keys, MAX_PATH);
        if (length && length < MAX_PATH) break;
    }
    wchar_t module[MAX_PATH]{};
    const auto module_length = GetModuleFileNameW(plugin, module, MAX_PATH);
    if (!length || length >= MAX_PATH || !module_length || module_length >= MAX_PATH) return;
    // The plugin is in <ScriptHook>\plugins; ScriptHook logs to <ScriptHook>\shvi.log.
    std::wstring log(module);
    log.resize(log.find_last_of(L"\\/"));
    log.resize(log.find_last_of(L"\\/") + 1);
    log += L"shvi.log";
    std::thread([keys = std::wstring(keys), log] {
        Sleep(20000);
        for (int press = 0; press < 60 && !title_screen_passed(log); ++press) {
            if (std::FILE* file = _wfsopen(keys.c_str(), L"ab", _SH_DENYNO)) {
                std::fputs("Enter 0.200 0.000\n", file);
                std::fclose(file);
            }
            Sleep(10000);
        }
    }).detach();
}

struct Population {
    int pedestrians = -1;
    int vehicles = -1;
};

class Events {
public:
    explicit Events(std::FILE* file) : file_(file) {
        LARGE_INTEGER frequency{};
        QueryPerformanceFrequency(&frequency);
        frequency_ = frequency.QuadPart;
    }

    long long emit(const char* event, const char* name, N::Vec3 position = {}, float yaw = 0,
                   int hour = -1, const Population* population = nullptr, std::uint32_t weather = 0) const {
        const auto now = ticks();
        std::fprintf(file_, "{\"event\":\"%s\",\"name\":\"%s\",\"qpc_ticks\":%lld,\"qpc_hz\":%lld,"
                     "\"position\":[%.4f,%.4f,%.4f],\"yaw_deg\":%.3f,\"hour\":%d",
                     event, name, now, frequency_, position.x, position.y, position.z, yaw, hour);
        if (population) {
            std::fprintf(file_, ",\"population\":{\"pedestrians\":%d,\"vehicles\":%d,\"radius_m\":40}",
                         population->pedestrians, population->vehicles);
        }
        if (weather) std::fprintf(file_, ",\"weather_hash\":%u", weather);
        std::fputs("}\n", file_);
        std::fflush(file_);
        return now;
    }

    double since(long long start) const { return static_cast<double>(ticks() - start) / frequency_; }

private:
    std::FILE* file_;
    long long frequency_ = 0;
};

inline N::Vec3 player_position() {
    const auto ped = N::PLAYER::PLAYER_PED_ID();
    return (ped.lo || ped.hi) ? N::ENTITY::GET_ENTITY_COORDS(ped, true) : N::Vec3{};
}

inline bool in_game() {
    return N::CAM::IS_SCREEN_FADED_IN() && N::CAM::IS_GAMEPLAY_CAM_RENDERING()
        && N::PLAYER::IS_PLAYER_PLAYING(0);
}

using ScenarioFile = std::unique_ptr<std::FILE, decltype(&std::fclose)>;

inline ScenarioFile scenario_file() {
    ScenarioFile file(_fsopen("scenario.jsonl", "wb", _SH_DENYNO), &std::fclose);
    if (!file) shvi::api()->log("benchmark: cannot open scenario.jsonl");
    return file;
}

template <std::size_t Count>
bool check_natives(const Events& events, const char* const (&names)[Count]) {
    for (const auto* native : names) {
        if (!shvi::api()->native_exists(shvi::sdk::EngineHash(native))) {
            events.emit("error", native);
            return false;
        }
    }
    return true;
}

inline unsigned long scenario_setting(const char* name, unsigned long fallback) {
    char text[16]{};
    const auto length = GetEnvironmentVariableA(name, text, sizeof(text));
    char* end = nullptr;
    const auto value = length > 0 && length < sizeof(text) ? std::strtoul(text, &end, 10) : 0;
    return end && !*end ? value : fallback;
}

inline unsigned long scenario_duration() {
    return scenario_setting("BENCHMARK_SCENARIO_SECONDS", 0);
}

// A save can load into a camera other than the gameplay camera, which holds until the
// player gives input: tap the look stick left then right, so the view ends where it was.
inline void wake_gameplay_camera() {
    constexpr unsigned input_look_lr = 0xA987235F;
    if (!shvi::api()->native_exists(shvi::sdk::EngineHash("SET_CONTROL_VALUE_NEXT_FRAME"))) return;
    for (const float input : {-0.6f, 0.6f}) {
        const auto started = ticks();
        LARGE_INTEGER frequency{};
        QueryPerformanceFrequency(&frequency);
        while (ticks() - started < frequency.QuadPart * 3 / 20) {
            N::PAD::SET_CONTROL_VALUE_NEXT_FRAME(0, input_look_lr, input);
            shvi::wait(0);
        }
    }
}

inline N::Vec3 wait_for_player(const Events& events) {
    N::Vec3 anchor{};
    long long stable_since = 0;
    const auto waiting = ticks();
    const auto timeout = scenario_setting("BENCHMARK_SCENARIO_STARTUP_TIMEOUT", 120);
    auto nudged = waiting;
    long long reported = 0;
    double best_stable = 0;
    while (events.since(waiting) < timeout) {
        if (!reported || events.since(reported) >= 2) {
            reported = ticks();
            const auto ped = N::PLAYER::PLAYER_PED_ID();
            const auto at = player_position();
            char line[240];
            std::snprintf(line, sizeof(line),
                          "ready-check t=%.0f faded_in=%d gameplay_cam=%d playing=%d ped=%d pos=%.1f,%.1f,%.1f best_stable=%.2f",
                          events.since(waiting), N::CAM::IS_SCREEN_FADED_IN() ? 1 : 0,
                          N::CAM::IS_GAMEPLAY_CAM_RENDERING() ? 1 : 0, N::PLAYER::IS_PLAYER_PLAYING(0) ? 1 : 0,
                          (ped.lo || ped.hi) ? 1 : 0, at.x, at.y, at.z, best_stable);
            shvi::api()->log(line);
        }
        if (events.since(nudged) >= 3 && N::CAM::IS_SCREEN_FADED_IN() && N::PLAYER::IS_PLAYER_PLAYING(0)
            && !N::CAM::IS_GAMEPLAY_CAM_RENDERING()) {
            shvi::api()->log("ready-check: gameplay camera off, tapping the look stick");
            wake_gameplay_camera();
            nudged = ticks();
        }
        const auto candidate = in_game() ? player_position() : N::Vec3{};
        if (usable(candidate)) {
            if (!stable_since) stable_since = ticks();
            if (events.since(stable_since) > best_stable) best_stable = events.since(stable_since);
            if (events.since(stable_since) >= 3) {
                anchor = candidate;
                break;
            }
        } else {
            stable_since = 0;
        }
        shvi::wait(100);
    }
    if (!usable(anchor)) {
        events.emit("error", "player_or_scene_unavailable");
        return {};
    }
    return anchor;
}
