#include "benchmark_route.hpp"
#include <bit>
#include <algorithm>
#include <cstdio>

namespace {
constexpr std::uint64_t buzzard = 0x964E35F77D2E6F77ull;
const char* required[] = {"PLAYER_PED_ID", "GET_ENTITY_COORDS", "IS_SCREEN_FADED_IN",
    "IS_GAMEPLAY_CAM_RENDERING", "IS_PLAYER_PLAYING", "GET_ENTITY_MODEL",
    "SET_PED_INTO_VEHICLE", "SET_VEHICLE_ENGINE_ON", "IS_PED_IN_VEHICLE",
    "SET_ENTITY_VELOCITY", "GET_ENTITY_HEIGHT_ABOVE_GROUND", "GET_FINAL_RENDERED_CAM_COORD",
    "SET_CLOCK_TIME", "GET_CLOCK_HOURS"};

using namespace benchmark_route;

shvi_entity_ref find_aircraft(N::Vec3 centre) {
    shvi_entity_ref entries[512]{};
    const int count = shvi::api()->world_get_all(SHVI_ENTITY_VEHICLE, entries, 512);
    for (int i = 0; i < count && i < 512; ++i) {
        const auto v = entries[i];
        if (shvi::invoke<std::uint64_t>(shvi::sdk::EngineHash("GET_ENTITY_MODEL"), v.lo, v.hi) == buzzard
            && distance(N::ENTITY::GET_ENTITY_COORDS(v, true), centre) < 70) return v;
    }
    return {};
}

void run_aircraft(void*) {
    const auto file = scenario_file();
    if (!file) return;
    const Events events(file.get());
    if (!check_natives(events, required)) return;
    const auto* api = shvi::api();
    if (!SHVI_API_HAS(api, script_object_unpin) || !api->script_object_unpin
        || !api->script_object_pin || !api->script_function_call || !api->world_get_all) {
        events.emit("error", "aircraft_task_api_unavailable");
        return;
    }
    N::Vec3 start{}, finish{};
    std::vector<N::Vec3> route(1);
    if (!route_point("BENCHMARK_FLIGHT_START", start) || !read_waypoints(route)
        || !route_point("BENCHMARK_FLIGHT_END", finish)) {
        events.emit("error", "aircraft_invalid_route");
        return;
    }
    route.push_back(finish);
    const auto anchor = wait_for_player(events);
    if (!usable(anchor)) return;
    const auto hour = scenario_setting("BENCHMARK_FLIGHT_HOUR", 22);
    const auto next_hour = scenario_setting("BENCHMARK_FLIGHT_HOUR_AFTER_HALF", hour);
    const auto weather = scenario_setting("BENCHMARK_FLIGHT_WEATHER", 0);
    const auto next_weather = scenario_setting("BENCHMARK_FLIGHT_WEATHER_AFTER_HALF", 0);
    const char* weather_natives[] = {"SET_WEATHER_TYPE", "GET_NEXT_WEATHER_TYPE_HASH_NAME"};
    if ((weather || next_weather) && !check_natives(events, weather_natives)) return;
    N::CLOCK::SET_CLOCK_TIME(hour, 0, 0, false);
    const auto set_weather = [](unsigned long type) {
        N::MISC::SET_WEATHER_TYPE(type, true, true, false, 0.0f, false, true);
    };
    if (weather) set_weather(weather);
    const auto ped = N::PLAYER::PLAYER_PED_ID();
    events.emit("anchor", "player", anchor);
    if (distance(anchor, start) > 180) {
        events.emit("error", "aircraft_start_too_far_from_save", anchor);
        return;
    }
    events.emit("setup", "spawn", start);
    const auto warmup = events.emit("phase", "warmup", start);
    while (events.since(warmup) < 8) shvi::wait(0);

    // Reuse the pinned ScriptHook trainer's vehicle task parameter layout.
    const auto pack = [](float f) { return std::uint64_t(std::bit_cast<std::uint32_t>(f)); };
    std::uint64_t args[13]{};
    args[0] = buzzard;
    args[3] = 0xffffffffull << 32;
    args[4] = pack(start.x) | (pack(start.y) << 32);
    args[5] = pack(start.z);
    args[7] = 1ull << 16;
    args[8] = 1ull << 40;
    args[10] = pack(-1.0f) << 32;
    std::uint64_t task = 0, pin = 0;
    const auto rc = api->script_function_call(0x48391B87u, 0xFFFFFF01u, args, 13, &task, 1);
    char trace[100];
    std::snprintf(trace, sizeof(trace), "aircraft: spawn return=%d task=%d", rc, task != 0);
    api->log(trace);
    if (rc != SHVI_OK || !task || api->script_object_pin(task, &pin) != SHVI_OK) {
        events.emit("error", "aircraft_spawn_task_unavailable", start);
        return;
    }
    shvi_entity_ref aircraft{};
    const auto spawning = ticks();
    while (events.since(spawning) < 25) {
        aircraft = find_aircraft(start);
        if (aircraft.lo || aircraft.hi) break;
        shvi::wait(300);
    }
    api->script_object_unpin(pin);
    if (!(aircraft.lo || aircraft.hi)) {
        events.emit("error", "aircraft_not_found", start);
        return;
    }
    N::PED::SET_PED_INTO_VEHICLE(ped, aircraft, -1);
    const auto boarding = ticks();
    while (!N::PED::IS_PED_IN_VEHICLE(ped, aircraft, false, false, false)) {
        if (events.since(boarding) > 5) {
            events.emit("error", "aircraft_boarding_failed", player_position());
            return;
        }
        shvi::wait(100);
    }
    N::VEHICLE::SET_VEHICLE_ENGINE_ON(aircraft, true, true, false);
    const auto departure = N::ENTITY::GET_ENTITY_COORDS(aircraft, true);
    const auto takeoff = ticks();
    double altitude_ready = -1, next_takeoff_sample = 0;
    auto actual = departure;
    while (true) {
        const auto elapsed = events.since(takeoff);
        actual = N::ENTITY::GET_ENTITY_COORDS(aircraft, true);
        const auto agl = N::ENTITY::GET_ENTITY_HEIGHT_ABOVE_GROUND(aircraft, false);
        if (elapsed >= next_takeoff_sample) {
            std::snprintf(trace, sizeof(trace), "aircraft takeoff: t=%.1f z=%.2f start_z=%.2f agl=%.2f",
                          elapsed, actual.z, departure.z, agl);
            api->log(trace);
            next_takeoff_sample = elapsed + 1;
        }
        if (elapsed >= 20) {
            events.emit("error", "aircraft_takeoff_unverified", actual);
            return;
        }
        if (agl >= 6 && agl <= 25 && actual.z - departure.z >= 7) {
            if (altitude_ready < 0) altitude_ready = elapsed;
            if (elapsed - altitude_ready >= 1.5) break;
        } else {
            altitude_ready = -1;
        }
        const float climb = std::max(departure.z + 9.0f - actual.z, 10.0f - agl);
        N::ENTITY::SET_ENTITY_VELOCITY(aircraft, {0, 0, std::clamp(climb + 1.0f, -3.0f, 6.0f), 0});
        shvi::wait(180);
    }
    const auto flight = events.emit("phase", "flight", actual);
    const auto seconds = scenario_duration();
    constexpr const char* names[] = {"quarter", "half", "three_quarters"};
    const auto initial = actual;
    route[0] = initial;
    const auto step_seconds = scenario_setting("BENCHMARK_FLIGHT_STEP_MS", 180) / 1000.0;
    double next_move = 0, next_sample = 0;
    for (int quarter = 1; quarter <= 4; ++quarter) {
        while (events.since(flight) < quarter * seconds / 4.0) {
            const auto elapsed = events.since(flight);
            if (elapsed >= next_move) {
                const auto target = route_position(route, (elapsed + 1.0) / seconds, true);
                const auto current = N::ENTITY::GET_ENTITY_COORDS(aircraft, true);
                const auto ground_height = N::ENTITY::GET_ENTITY_HEIGHT_ABOVE_GROUND(aircraft, false);
                const auto vertical = std::clamp(target.z - current.z, 8.0f - ground_height,
                                                 24.0f - ground_height);
                N::ENTITY::SET_ENTITY_VELOCITY(aircraft, {
                    std::clamp(target.x - current.x, -12.0f, 12.0f),
                    std::clamp(target.y - current.y, -12.0f, 12.0f),
                    std::clamp(vertical + 1.0f, -5.0f, 6.0f), 0});
                next_move = elapsed + step_seconds;
            }
            if (elapsed >= next_sample) {
                actual = N::ENTITY::GET_ENTITY_COORDS(aircraft, true);
                const auto agl = N::ENTITY::GET_ENTITY_HEIGHT_ABOVE_GROUND(aircraft, false);
                const auto camera = N::CAM::GET_FINAL_RENDERED_CAM_COORD();
                const auto camera_distance = distance(camera, actual);
                const auto expected = route_position(route, elapsed / seconds, true);
                char sample[200];
                std::snprintf(sample, sizeof(sample),
                    "aircraft flight: t=%.2f x=%.2f y=%.2f z=%.2f agl=%.2f camera_m=%.2f",
                    elapsed, actual.x, actual.y, actual.z, agl, camera_distance);
                api->log(sample);
                if (!usable(actual) || !std::isfinite(agl) || agl < 3 || agl > 30
                    || !N::PED::IS_PED_IN_VEHICLE(ped, aircraft, false, false, false)) {
                    events.emit("error", "aircraft_low_flight_unverified", actual);
                    return;
                }
                if (!N::CAM::IS_SCREEN_FADED_IN() || !usable(camera) || camera_distance > 40) {
                    events.emit("error", "aircraft_camera_not_following", camera);
                    return;
                }
                if (distance(expected, actual) > 25) {
                    events.emit("error", "aircraft_off_route", actual);
                    return;
                }
                next_sample = elapsed + 1.0;
            }
            shvi::wait(0);
        }
        actual = N::ENTITY::GET_ENTITY_COORDS(aircraft, true);
        const auto agl = N::ENTITY::GET_ENTITY_HEIGHT_ABOVE_GROUND(aircraft, false);
        std::snprintf(trace, sizeof(trace), "aircraft: quarter=%d height_agl=%.2f", quarter, agl);
        api->log(trace);
        if (!N::PED::IS_PED_IN_VEHICLE(ped, aircraft, false, false, false) || !usable(actual)
            || distance(initial, actual) < 5 || agl < 3 || agl > 30) {
            events.emit("error", "aircraft_low_flight_unverified", actual);
            return;
        }
        if (quarter == 2) {
            if (next_hour != hour) N::CLOCK::SET_CLOCK_TIME(next_hour, 0, 0, false);
            if (next_weather) set_weather(next_weather);
        }
        if (quarter < 4) events.emit("checkpoint", names[quarter - 1], actual, 0, N::CLOCK::GET_CLOCK_HOURS());
        else if (distance(actual, finish) < 35) events.emit("finish", "flyover", actual, 0, N::CLOCK::GET_CLOCK_HOURS());
        else events.emit("error", "aircraft_destination_not_reached", actual);
    }
}
}
extern "C" SHVI_PLUGIN_EXPORT int shvi_plugin_load(const shvi_api* api) {
    if (!shvi_api_compatible(api) || !SHVI_API_HAS(api, native_exists)) return SHVI_E_ABI_MISMATCH;
    shvi::api() = api;
    press_through_title_screen(SHVI_THIS_MODULE);
    return api->script_register(SHVI_THIS_MODULE, run_aircraft, nullptr);
}
