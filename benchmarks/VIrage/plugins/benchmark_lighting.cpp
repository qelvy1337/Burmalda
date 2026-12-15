#include "benchmark_scene.hpp"

namespace {

constexpr int rotation_order = 2;
constexpr float max_player_drift = 3.0f;

const char* required_natives[] = {
    "PLAYER_PED_ID", "GET_ENTITY_COORDS", "IS_SCREEN_FADED_IN", "SET_CLOCK_TIME",
    "IS_GAMEPLAY_CAM_RENDERING", "IS_PLAYER_PLAYING", "GET_GAMEPLAY_CAM_ROT", "GET_CLOCK_HOURS",
};

void run_lighting(void*) {
    const auto file = scenario_file();
    if (!file) return;
    const Events events(file.get());
    if (!check_natives(events, required_natives)) return;
    const auto seconds = scenario_duration();
    if (seconds < 8 || seconds > 3600) {
        events.emit("error", "invalid_duration");
        return;
    }
    const double phase_seconds = seconds / 2.0;
    const auto anchor = wait_for_player(events);
    if (!usable(anchor)) return;
    const auto camera = N::CAM::GET_GAMEPLAY_CAM_ROT(rotation_order);
    if (!std::isfinite(camera.z)) {
        events.emit("error", "camera_not_ready");
        return;
    }
    events.emit("anchor", "player", anchor, camera.z);
    N::CLOCK::SET_CLOCK_TIME(12, 0, 0, false);
    const auto warmup = events.emit("phase", "warmup", anchor, camera.z);
    while (events.since(warmup) < 8) shvi::wait(0);

    constexpr int hours[] = {12, 22};
    constexpr const char* phases[] = {"daylight", "night"};
    for (int phase = 0; phase < 2; ++phase) {
        if (phase) {
            N::CLOCK::SET_CLOCK_TIME(hours[phase], 0, 0, false);
            shvi::wait(0);
        }
        const auto started = events.emit("phase", phases[phase], anchor, camera.z, hours[phase]);
        const auto valid_scene = [&]() {
            const auto current = player_position();
            const auto yaw = N::CAM::GET_GAMEPLAY_CAM_ROT(rotation_order).z;
            const int hour = N::CLOCK::GET_CLOCK_HOURS();
            if (!in_game() || !usable(current) || distance(current, anchor) > max_player_drift
                || !std::isfinite(yaw) || std::abs(std::remainder(yaw - camera.z, 360.0f)) > 5) {
                events.emit("error", "viewpoint_changed", usable(current) ? current : N::Vec3{}, 0, hour);
                return false;
            }
            if (hour != hours[phase]) {
                events.emit("error", "clock_readback_mismatch", current, yaw, hour);
                return false;
            }
            return true;
        };
        if (!valid_scene()) return;
        while (events.since(started) < phase_seconds) shvi::wait(0);
        if (!valid_scene()) return;
    }
    events.emit("finish", "lighting", anchor, camera.z, N::CLOCK::GET_CLOCK_HOURS());
}

}  // namespace

extern "C" SHVI_PLUGIN_EXPORT int shvi_plugin_load(const shvi_api* api) {
    if (!shvi_api_compatible(api) || !SHVI_API_HAS(api, native_exists)) return SHVI_E_ABI_MISMATCH;
    shvi::api() = api;
    press_through_title_screen(SHVI_THIS_MODULE);
    return api->script_register(SHVI_THIS_MODULE, run_lighting, nullptr);
}
