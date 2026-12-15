#include "benchmark_route.hpp"

#include <algorithm>
#include <atomic>
#include <numbers>
#include <optional>
#include <string>
#include <vector>

namespace {

constexpr float position_tolerance = 2.0f;
constexpr float actor_route_tolerance = 6.0f;
constexpr float camera_tolerance = 40.0f;
const char* required_natives[] = {
    "PLAYER_PED_ID", "GET_ENTITY_COORDS", "IS_SCREEN_FADED_IN", "SET_CLOCK_TIME",
    "IS_GAMEPLAY_CAM_RENDERING", "IS_PLAYER_PLAYING", "GET_FINAL_RENDERED_CAM_COORD",
    "FREEZE_ENTITY_POSITION", "SET_ENTITY_COORDS", "GET_CLOCK_HOURS",
};
const char* weather_natives[] = {"SET_WEATHER_TYPE", "GET_NEXT_WEATHER_TYPE_HASH_NAME"};
const char* smooth_natives[] = {"SET_ENTITY_COORDS_NO_OFFSET"};
const char* actor_natives[] = {"GET_ENTITY_HEIGHT_ABOVE_GROUND", "IS_PED_IN_ANY_VEHICLE",
    "SET_ENTITY_COLLISION", "GET_ENTITY_COLLISION_DISABLED",
    "START_PLAYER_TELEPORT", "GET_PLAYER_INDEX", "GET_ENTITY_HEADING",
    "SET_ENTITY_COORDS_NO_OFFSET", "SET_ENTITY_ROTATION", "SET_ENTITY_VELOCITY", "SET_PED_GRAVITY",
    "SET_ENTITY_HAS_GRAVITY", "SET_ENTITY_HEADING", "SET_CONTROL_VALUE_NEXT_FRAME",
    "GET_FINAL_RENDERED_CAM_ROT"};
const char* script_camera_natives[] = {"CREATE_CAMERA_WITH_PARAMS", "ATTACH_CAM_TO_ENTITY",
    "SET_CAM_ROT", "SET_CAM_ACTIVE", "RENDER_SCRIPT_CAMS", "DESTROY_CAM"};
// Camera motion places the camera itself, hides the character it leaves behind and
// moves the world's focus (streaming and population) with the camera.
const char* camera_motion_natives[] = {"SET_CAM_COORD", "SET_ENTITY_VISIBLE", "SET_FOCUS_POS_AND_VEL",
    "CLEAR_FOCUS", "GET_FINAL_RENDERED_CAM_ROT"};

using namespace benchmark_route;

// The idea of driving the rendered camera from the benchmark, instead of steering the
// game's own camera, comes from GTAVI-Bench (https://github.com/Kiloutre/GTAVI-Bench).
// GTAVI-Bench switches off the game's camera update and writes the camera into the
// game's memory from its own thread. VIrage does it through ScriptHook instead, with a
// scripted camera: held to the actor in actor motion, or flown along the route by itself
// in camera motion, where nothing else moves. No GTAVI-Bench code is used.
constexpr std::uint32_t joaat(const char* text) {
    std::uint32_t hash = 0;
    for (; *text; ++text) {
        const char c = *text >= 'A' && *text <= 'Z' ? *text + 32 : *text;
        hash += static_cast<unsigned char>(c);
        hash += hash << 10;
        hash ^= hash >> 6;
    }
    hash += hash << 3;
    hash ^= hash >> 11;
    hash += hash << 15;
    return hash;
}

class ScriptCamera {
public:
    // Behind and a little above the actor, about where the game's own camera sat (2.65 m).
    static constexpr N::Vec3 offset{0.0f, -2.5f, 0.6f, 0.0f};
    static constexpr float pitch = -0.12f;  // radians, slightly down, like the game's camera
    static constexpr float field_of_view = 50.0f;

    // Held behind `ped` when given, else free at `position`, to be moved with place().
    ScriptCamera(const shvi_entity_ref* ped, N::Vec3 position, float heading) {
        const auto* api = shvi::api();
        // A camera belongs to the game script the tick follows. After a script that may
        // not own one, CREATE_CAMERA_WITH_PARAMS faults; older hosts without the owner
        // tick (ABI < 1.10) cannot say which ticks are safe, so the flight steers the
        // game's camera there instead.
        if (!SHVI_API_HAS(api, script_owner_tick) || !api->script_owner_tick) {
            reason_ = "script_camera_no_owner_tick_in_host";
            return;
        }
        for (const auto* native : script_camera_natives) {
            if (!api->native_exists(shvi::sdk::EngineHash(native))) {
                reason_ = "script_camera_native_missing";
                return;
            }
        }
        if (!owner_tick()) {
            reason_ = "script_camera_no_owner_tick";
            return;
        }
        cam_ = N::CAM::CREATE_CAMERA_WITH_PARAMS(joaat("DEFAULT_SCRIPTED_CAMERA"), position,
                                                 {pitch, 0, heading, 0}, field_of_view, true, 2);
        if (cam_ <= 0) {
            cam_ = 0;
            reason_ = "script_camera_not_created";
            return;
        }
        if (ped) N::CAM::ATTACH_CAM_TO_ENTITY(cam_, *ped, offset, true);
        else N::CAM::SET_CAM_COORD(cam_, position, false);
        turn(heading);
        N::CAM::SET_CAM_ACTIVE(cam_, true);
        N::CAM::RENDER_SCRIPT_CAMS(true, false, 0, true, false, 0);
    }
    ScriptCamera(const ScriptCamera&) = delete;
    ScriptCamera& operator=(const ScriptCamera&) = delete;
    ~ScriptCamera() {
        if (!cam_) return;
        N::CAM::RENDER_SCRIPT_CAMS(false, false, 0, true, false, 0);
        if (owner_tick()) N::CAM::DESTROY_CAM(cam_, false);
    }
    explicit operator bool() const { return cam_ != 0; }
    // Why there is no camera: the setup event the flight records.
    const char* reason() const { return reason_; }
    void turn(float heading, float look_pitch = pitch) const {
        N::CAM::SET_CAM_ROT(cam_, {look_pitch, 0, heading, 0}, 2, true);
    }
    void place(N::Vec3 position, float heading, float look_pitch = pitch) const {
        N::CAM::SET_CAM_COORD(cam_, position, false);
        turn(heading, look_pitch);
    }

private:
    // Waits for a tick that follows a script able to own the camera (1 to 2 s, the
    // host says). False after 10 s without one.
    static bool owner_tick() {
        const auto start = GetTickCount64();
        while (shvi::script_owner_tick() != SHVI_OK) {
            if (GetTickCount64() - start > 10'000) return false;
            shvi::wait(0);
        }
        return true;
    }

    std::int32_t cam_ = 0;
    const char* reason_ = "";
};

// Actor flight moves the character after the engine's physics jobs. Called from
// a physics job, SET_ENTITY_COORDS_NO_OFFSET can wait on a semaphore that only
// that same job releases, and the game freezes. The script thread asks for a
// move; ScriptHook's post-physics callback performs it, at the route position
// for that moment.
enum class MoveState { Idle, Requested, Executing, Done };
std::atomic<MoveState> move_state{MoveState::Idle};
shvi_entity_ref deferred_ped{};
N::Vec3 deferred_point{};
N::Vec3 (*deferred_route_position)(const void*){};
const void* deferred_route_context{};
long long deferred_begin{}, deferred_end{};
DWORD deferred_thread{};

void apply_after_physics() {
    auto expected = MoveState::Requested;
    if (!move_state.compare_exchange_strong(expected, MoveState::Executing)) return;
    deferred_point = deferred_route_position(deferred_route_context);
    deferred_thread = GetCurrentThreadId();
    deferred_begin = ticks();
    N::ENTITY::SET_ENTITY_COORDS_NO_OFFSET(deferred_ped, deferred_point, true, true, true, -1.0f);
    deferred_end = ticks();
    move_state.store(MoveState::Done, std::memory_order_release);
}

void move_player(shvi_entity_ref ped, N::Vec3 position, bool smooth) {
    if (smooth) {
        N::ENTITY::SET_ENTITY_COORDS_NO_OFFSET(ped, position, false, false, false, -1.0f);
    } else {
        N::ENTITY::SET_ENTITY_COORDS(ped, position, false, false, false, false, -1.0f);
    }
}

bool can_move_player(shvi_entity_ref ped) {
    const auto current = N::PLAYER::PLAYER_PED_ID();
    if (current.lo != ped.lo || current.hi != ped.hi || !N::CAM::IS_SCREEN_FADED_IN()) return false;
    if (N::CAM::IS_GAMEPLAY_CAM_RENDERING()) return true;
    const auto camera = N::CAM::GET_FINAL_RENDERED_CAM_COORD();
    const auto player = N::ENTITY::GET_ENTITY_COORDS(ped, true);
    return usable(camera) && usable(player) && distance(camera, player) <= camera_tolerance;
}

bool check_position(const Events& events, shvi_entity_ref ped, N::Vec3 expected, N::Vec3& actual) {
    const auto current = N::PLAYER::PLAYER_PED_ID();
    actual = N::ENTITY::GET_ENTITY_COORDS(ped, true);
    if (current.lo != ped.lo || current.hi != ped.hi || !usable(actual)
        || distance(actual, expected) > position_tolerance) {
        events.emit("error", "flight_position_mismatch", usable(actual) ? actual : N::Vec3{});
        return false;
    }
    const auto checking = ticks();
    const char* camera_error = nullptr;
    N::Vec3 camera{};
    while (true) {
        camera = N::CAM::GET_FINAL_RENDERED_CAM_COORD();
        if (!N::CAM::IS_SCREEN_FADED_IN()) {
            camera_error = "camera_screen_faded";
        } else if (!usable(camera) || distance(camera, actual) > camera_tolerance) {
            camera_error = "camera_not_following_player";
        } else {
            return true;
        }
        if (events.since(checking) >= 0.45) break;
        shvi::wait(0);
    }
    events.emit("error", camera_error, usable(camera) ? camera : N::Vec3{});
    return false;
}

Population nearby_population(N::Vec3 center, shvi_entity_ref player) {
    if (!SHVI_API_HAS(shvi::api(), world_get_all)) return {};
    const auto count_nearby = [&](std::uint32_t kind) {
        shvi_entity_ref entities[512]{};
        const int count = shvi::api()->world_get_all(kind, entities, 512);
        if (count < 0 || count >= 512) return -1;
        int nearby = 0;
        for (int index = 0; index < count; ++index) {
            const auto entity = entities[index];
            if (entity.lo == player.lo && entity.hi == player.hi) continue;
            const auto position = N::ENTITY::GET_ENTITY_COORDS(entity, false);
            if (usable(position) && distance(position, center) <= 40) ++nearby;
        }
        return nearby;
    };
    return {count_nearby(SHVI_ENTITY_PED), count_nearby(SHVI_ENTITY_VEHICLE)};
}

class FrozenPlayer {
public:
    explicit FrozenPlayer(shvi_entity_ref ped) : ped_(ped) {
        N::ENTITY::FREEZE_ENTITY_POSITION(ped_, true);
    }
    bool disable_collision() {
        if (N::ENTITY::GET_ENTITY_COLLISION_DISABLED(ped_)) return true;
        N::ENTITY::SET_ENTITY_COLLISION(ped_, false, false, true);
        restore_collision_ = N::ENTITY::GET_ENTITY_COLLISION_DISABLED(ped_);
        return restore_collision_;
    }
    void enable_actor_motion() {
        actor_motion_ = true;
        N::ENTITY::FREEZE_ENTITY_POSITION(ped_, false);
        N::PED::SET_PED_GRAVITY(ped_, false);
        N::ENTITY::SET_ENTITY_HAS_GRAVITY(ped_, false);
    }
    ~FrozenPlayer() {
        if (restore_collision_) N::ENTITY::SET_ENTITY_COLLISION(ped_, true, true, true);
        if (actor_motion_) {
            N::PED::SET_PED_GRAVITY(ped_, true);
            N::ENTITY::SET_ENTITY_HAS_GRAVITY(ped_, true);
        }
        N::ENTITY::FREEZE_ENTITY_POSITION(ped_, false);
    }
    FrozenPlayer(const FrozenPlayer&) = delete;
    FrozenPlayer& operator=(const FrozenPlayer&) = delete;
private:
    shvi_entity_ref ped_;
    bool restore_collision_ = false;
    bool actor_motion_ = false;
};

// Camera motion leaves the character at the start: hidden from the flying camera, and the
// world's focus (streaming, population) moved to the camera. Both are undone after the pass.
class HiddenPlayer {
public:
    explicit HiddenPlayer(shvi_entity_ref ped) : ped_(ped) { N::ENTITY::SET_ENTITY_VISIBLE(ped_, false); }
    ~HiddenPlayer() {
        N::STREAMING::CLEAR_FOCUS();
        N::ENTITY::SET_ENTITY_VISIBLE(ped_, true);
    }
    HiddenPlayer(const HiddenPlayer&) = delete;
    HiddenPlayer& operator=(const HiddenPlayer&) = delete;
private:
    shvi_entity_ref ped_;
};

void set_weather(std::uint32_t weather) {
    N::MISC::SET_WEATHER_TYPE(weather, true, true, false, 0.0f, false, true);
}


// A session runs several passes in one game. The runner gives pass i its
// settings as BENCHMARK_P<i>_<NAME>; before the pass they become BENCHMARK_<NAME>,
// the names the rest of this file reads. A setting pass i lacks is removed, so
// nothing carries over from the pass before.
unsigned current_pass = 1;

constexpr const char* pass_settings[] = {
    "SCENARIO_SECONDS", "FLIGHT_START", "FLIGHT_END", "FLIGHT_VIA", "FLIGHT_TRACE",
    "FLIGHT_STATIONARY", "FLIGHT_FROM_SPAWN", "FLIGHT_INPUT", "FLIGHT_INPUT_REPOSITION",
    "FLIGHT_SMOOTH", "FLIGHT_ACTOR", "FLIGHT_CAMERA", "FLIGHT_HOUR", "FLIGHT_HOUR_AFTER_HALF", "FLIGHT_WEATHER",
    "FLIGHT_WEATHER_AFTER_HALF", "FLIGHT_STEP_MS", "FLIGHT_PEDESTRIAN_DENSITY",
    "FLIGHT_VEHICLE_DENSITY", "FLIGHT_PATH", "FLIGHT_HOUR_CHANGES",
};

bool use_pass_settings(unsigned index) {
    const auto prefix = "BENCHMARK_P" + std::to_string(index) + "_";
    for (const auto* name : pass_settings) {
        char value[4096]{};
        const auto length = GetEnvironmentVariableA((prefix + name).c_str(), value, sizeof(value));
        if (length >= sizeof(value)) return false;
        const auto target = std::string("BENCHMARK_") + name;
        SetEnvironmentVariableA(target.c_str(), length ? value : nullptr);
    }
    current_pass = index;
    return true;
}

// The hour at set times into the flight (BENCHMARK_FLIGHT_HOUR_CHANGES, "MS:HOUR;MS:HOUR",
// up to 8, times increasing and inside the flight), instead of once at the half-way
// checkpoint: 12:00, then 22:00 at 30 s, 12:00 again at 60 s... False when malformed.
bool read_hour_changes(std::vector<std::pair<unsigned long, int>>& changes, unsigned long flight_ms) {
    char text[256]{};
    const auto length = GetEnvironmentVariableA("BENCHMARK_FLIGHT_HOUR_CHANGES", text, sizeof(text));
    if (length >= sizeof(text)) return false;
    for (char* cursor = text; *cursor;) {
        char* end = nullptr;
        const auto ms = std::strtoul(cursor, &end, 10);
        if (end == cursor || *end != ':') return false;
        cursor = end + 1;
        const auto hour = std::strtoul(cursor, &end, 10);
        if (end == cursor || hour > 23 || ms == 0 || ms >= flight_ms || changes.size() == 8
            || (!changes.empty() && ms <= changes.back().first)) return false;
        changes.emplace_back(ms, static_cast<int>(hour));
        cursor = end;
        if (*cursor == ';') ++cursor;
        else if (*cursor) return false;
    }
    return true;
}

// Per-pass telemetry files: p<pass>-<name>.
std::string pass_file(const char* name) {
    return "p" + std::to_string(current_pass) + "-" + name;
}

bool run_pass(const Events& events, shvi_entity_ref ped, N::Vec3 anchor, bool first) {
    const auto seconds = scenario_duration();
    const auto hour = scenario_setting("BENCHMARK_FLIGHT_HOUR", 24);
    const auto hour_after_half = scenario_setting("BENCHMARK_FLIGHT_HOUR_AFTER_HALF", hour);
    auto weather = scenario_setting("BENCHMARK_FLIGHT_WEATHER", 0);
    const auto weather_after_half = scenario_setting("BENCHMARK_FLIGHT_WEATHER_AFTER_HALF", 0);
    const auto step_ms = scenario_setting("BENCHMARK_FLIGHT_STEP_MS", 0);
    const bool smooth = scenario_setting("BENCHMARK_FLIGHT_SMOOTH", 0) == 1;
    const bool actor = scenario_setting("BENCHMARK_FLIGHT_ACTOR", 0) == 1;
    // Camera motion: only a scripted camera flies the route; the character stays frozen
    // and hidden at the start, and the world's focus follows the camera.
    const bool camera_motion = !actor && scenario_setting("BENCHMARK_FLIGHT_CAMERA", 0) == 1;
    const bool trace_enabled = scenario_setting("BENCHMARK_FLIGHT_TRACE", 0) == 1;
    const bool stationary = scenario_setting("BENCHMARK_FLIGHT_STATIONARY", 0) == 1;
    const bool input_route = scenario_setting("BENCHMARK_FLIGHT_INPUT", 0) == 1;
    const bool input_reposition = input_route && scenario_setting("BENCHMARK_FLIGHT_INPUT_REPOSITION", 0) == 1;
    const bool observe_only = stationary || input_route;
    N::Vec3 start{}, finish{};
    const auto minimum_step_ms = actor ? 50u : 100u;
    // Camera motion places the camera on every frame and ignores step_ms.
    const bool valid_step = camera_motion || (smooth && step_ms == 0)
        || (step_ms >= minimum_step_ms && step_ms <= 1000);
    std::vector<std::pair<unsigned long, int>> hour_changes;
    if (seconds < 8 || seconds > 3600 || hour > 23 || hour_after_half > 23 || !valid_step
        || !read_hour_changes(hour_changes, seconds * 1000ul)
        || (!hour_changes.empty() && hour_after_half != hour)
        || !route_point("BENCHMARK_FLIGHT_START", start)
        || !route_point("BENCHMARK_FLIGHT_END", finish)) {
        events.emit("error", "invalid_flight_route");
        return false;
    }
    std::vector<N::Vec3> points{start};
    if (!read_waypoints(points)) {
        events.emit("error", "invalid_flight_waypoint");
        return false;
    }
    points.push_back(finish);
    // A camera path from the track (camera motion only) replaces the route between start and end:
    // the camera goes and looks where the path says.
    char path_file[4096]{};
    const auto path_length = GetEnvironmentVariableA("BENCHMARK_FLIGHT_PATH", path_file, sizeof(path_file));
    const bool recorded = path_length > 0;
    RecordedPath path;
    if (recorded) {
        const char* problem = !camera_motion ? "flight_path_needs_camera"
            : path_length >= sizeof(path_file) ? "flight_path_unreadable" : path.load(path_file);
        if (!problem && distance(path.start(), start) > position_tolerance) problem = "flight_path_start_mismatch";
        if (problem) {
            events.emit("error", problem, start);
            return false;
        }
    }
    // The pass lasts the whole path; seconds is its duration rounded.
    const double path_scale = recorded ? path.duration() / seconds : 1.0;
    for (std::size_t index = 1; !recorded && index < points.size(); ++index) {
        if (distance(points[index - 1], points[index]) <= position_tolerance) {
            events.emit("error", "invalid_flight_route");
            return false;
        }
    }
    if ((weather || weather_after_half) && !check_natives(events, weather_natives)) return false;
    if (smooth && !actor && !check_natives(events, smooth_natives)) return false;
    if (actor && !check_natives(events, actor_natives)) return false;
    // Modified by Stellarr Studio: camera motion moves the character with the title's teleport too.
    const char* camera_teleport_natives[] = {"START_PLAYER_TELEPORT", "GET_PLAYER_INDEX", "GET_ENTITY_HEADING"};
    if (camera_motion && !check_natives(events, camera_teleport_natives)) return false;
    if (camera_motion && (!check_natives(events, script_camera_natives)
                          || !check_natives(events, camera_motion_natives))) return false;
    constexpr unsigned long unset_density = 1001;
    const auto pedestrians = scenario_setting("BENCHMARK_FLIGHT_PEDESTRIAN_DENSITY", unset_density);
    const auto vehicles = scenario_setting("BENCHMARK_FLIGHT_VEHICLE_DENSITY", unset_density);
    const char* pedestrian_native[] = {"SET_PED_DENSITY_MULTIPLIER_THIS_FRAME"};
    const char* vehicle_native[] = {"SET_VEHICLE_DENSITY_MULTIPLIER_THIS_FRAME"};
    if (pedestrians != unset_density && !check_natives(events, pedestrian_native)) return false;
    if (vehicles != unset_density && !check_natives(events, vehicle_native)) return false;
    const auto next_tick = [&] {
        if (pedestrians < unset_density)
            N::PED::SET_PED_DENSITY_MULTIPLIER_THIS_FRAME(pedestrians / 1000.0f);
        if (vehicles < unset_density)
            N::VEHICLE::SET_VEHICLE_DENSITY_MULTIPLIER_THIS_FRAME(vehicles / 1000.0f);
        shvi::wait(0);
    };
    std::vector<std::pair<float, double>> distance_samples;
    // Actor and camera motion go along the route at a steady speed (by length, not by
    // segment), so a short segment is not crossed faster than a long one.
    const bool by_length = actor || camera_motion;
    const auto flight_position = [&](double fraction) {
        if (recorded) return path.at(std::clamp(fraction, 0.0, 1.0) * path.duration()).position;
        if (by_length) {
            const auto target = static_cast<float>(std::clamp(fraction, 0.0, 1.0)) * distance_samples.back().first;
            const auto next = std::lower_bound(distance_samples.begin(), distance_samples.end(), target,
                [](const auto& sample, float value) { return sample.first < value; });
            if (next == distance_samples.begin()) return points.front();
            if (next == distance_samples.end()) return points.back();
            const auto previous = next - 1;
            fraction = std::lerp(previous->second, next->second,
                (target - previous->first) / (next->first - previous->first));
        }
        return route_position(points, fraction, smooth);
    };
    const auto weather_readback = [&]() { return weather ? N::MISC::GET_NEXT_WEATHER_TYPE_HASH_NAME() : 0; };
    N::CLOCK::SET_CLOCK_TIME(static_cast<int>(hour), 0, 0, false);
    next_tick();
    if (first) {
        const auto reference_population = nearby_population(anchor, ped);
        events.emit("anchor", "player", anchor, 0, N::CLOCK::GET_CLOCK_HOURS(), &reference_population);
    }
    events.emit("pass", std::to_string(current_pass).c_str(), anchor);
    if (weather) set_weather(weather);
    std::optional<FrozenPlayer> frozen;
    // Modified by Stellarr Studio: camera motion freezes the character once it is at the
    // start (below), as actor motion does, not before it is moved.
    if (!observe_only && !actor && !camera_motion) frozen.emplace(ped);
    const bool from_spawn = (observe_only && !input_reposition)
        || scenario_setting("BENCHMARK_FLIGHT_FROM_SPAWN", 0) == 1
        || (smooth && distance(anchor, start) <= position_tolerance);
    if (from_spawn) start = anchor;
    if (from_spawn) {
        events.emit("setup", "spawn", anchor);
    } else {
        events.emit("setup", "teleport", start);
        // Modified by Stellarr Studio: camera motion moves the character as actor motion
        // does, with the title's own teleport and the same wait. SET_ENTITY_COORDS(_NO_OFFSET) from the plugin
        // tick could wait for ever on one of the character's update jobs (queued behind the script update
        // the tick runs in), and the title's watchdog stopped the game. Already at the start: not moved.
        const bool camera_at_start = camera_motion && distance(player_position(), start) <= position_tolerance;
        if (camera_at_start) {
            // nothing to move
        } else if (actor || camera_motion) {
            N::PLAYER::START_PLAYER_TELEPORT(N::PLAYER::GET_PLAYER_INDEX(), start,
                N::ENTITY::GET_ENTITY_HEADING(ped), false, false, false, false, false, false);
            const auto teleport = ticks();
            double ready_since = -1;
            while (events.since(teleport) < 20) {
                next_tick();
                // Modified by Stellarr Studio: a camera start is the camera's place, often in
                // the air: camera motion freezes the character on the tick it gets there, before it falls.
                if (camera_motion && !observe_only && !frozen
                    && distance(player_position(), start) <= position_tolerance) frozen.emplace(ped);
                const auto elapsed = events.since(teleport);
                if (distance(player_position(), start) > position_tolerance || !can_move_player(ped)) {
                    ready_since = -1;
                } else {
                    if (ready_since < 0) ready_since = elapsed;
                    if (elapsed - ready_since >= 1) break;
                }
            }
        } else {
            move_player(ped, start, smooth);
        }
    }
    // Modified by Stellarr Studio: camera motion freezes the character now that it is there
    // (if the wait above did not). Should the title's teleport have left it away from the start, it is put
    // there as before, frozen.
    if (camera_motion && !observe_only && !frozen) frozen.emplace(ped);
    if (camera_motion && !from_spawn && distance(player_position(), start) > position_tolerance)
        move_player(ped, start, smooth);
    if (actor) {
        frozen.emplace(ped);
        if (!from_spawn && (distance(player_position(), start) > position_tolerance
            || !can_move_player(ped))) {
            events.emit("error", "actor_start_teleport_unverified", player_position());
            return false;
        }
    }
    const auto warmup = events.emit("phase", "warmup", from_spawn ? anchor : start);
    while (events.since(warmup) < (by_length ? 14 : 8)) next_tick();

    N::Vec3 actual{};
    const auto departure = player_position();
    if (input_reposition && std::hypot(departure.x - start.x, departure.y - start.y) > position_tolerance) {
        events.emit("error", "input_route_departure_mismatch", departure);
        return false;
    }
    if (!check_position(events, ped, input_reposition ? departure : start, actual)) return false;
    if (actor) frozen->enable_actor_motion();
    if (from_spawn || by_length) points.front() = actual;
    if (by_length) {
        distance_samples.emplace_back(0.0f, 0.0);
        const auto count = (points.size() - 1) * 16;
        auto previous = points.front();
        float length = 0;
        for (std::size_t sample = 1; sample <= count; ++sample) {
            const double fraction = static_cast<double>(sample) / count;
            const auto current = route_position(points, fraction, smooth);
            length += distance(previous, current);
            distance_samples.emplace_back(length, fraction);
            previous = current;
        }
    }
    const auto heading_at = [&](double elapsed) {
        if (recorded) return path.at(elapsed * path_scale).yaw;
        const auto ahead = flight_position(std::min(1.0, (elapsed + 0.6) / seconds));
        const auto behind = flight_position(std::max(0.0, (elapsed - 0.6) / seconds));
        return std::atan2(behind.x - ahead.x, ahead.y - behind.y);
    };
    constexpr float rad_to_deg = 180.0f / std::numbers::pi_v<float>;
    constexpr unsigned input_look_lr = 0xA987235F;
    constexpr float camera_start_error = 8.0f;
    bool camera_input_accepted = false;
    bool camera_correcting = false;
    // Turn the gameplay camera toward the route with the look stick, only when it
    // is more than 8 degrees off, until it is within 4: no constant left-right hunting.
    const auto steer_camera = [&](float heading, float strongest = 0.75f) {
        const auto yaw = N::CAM::GET_FINAL_RENDERED_CAM_ROT(2).z * rad_to_deg;
        if (!std::isfinite(yaw)) return 180.0f;
        const auto error = std::remainder(heading * rad_to_deg - yaw, 360.0f);
        // Small continuous corrections: a correction in bursts shows as a jerk.
        camera_correcting = std::abs(error) > 1.0f;
        const auto limit = strongest > 0.75f ? strongest : 0.3f;
        const auto input = camera_correcting ? std::clamp(-error / 60.0f, -limit, limit) : 0.0f;
        camera_input_accepted = N::PAD::SET_CONTROL_VALUE_NEXT_FRAME(0, input_look_lr, input);
        return std::abs(error);
    };
    const auto face_route = [&](float heading) {
        N::ENTITY::SET_ENTITY_HEADING(ped, heading < 0 ? heading + 2 * std::numbers::pi_v<float> : heading);
    };
    std::optional<ScriptCamera> script_camera;
    if (actor) {
        N::ENTITY::SET_ENTITY_ROTATION(ped, {0, 0, 0, 0}, 0, false);
        const auto initial_heading = heading_at(0);
        face_route(initial_heading);
        script_camera.emplace(&ped, player_position(), initial_heading);
        if (!*script_camera) {
            events.emit("setup", script_camera->reason(), actual);
            script_camera.reset();
        }
    }
    // Camera motion: the camera flies where the actor's eyes would be, or where the
    // recorded camera was.
    const auto eye = [&](N::Vec3 point) {
        return recorded ? point : N::Vec3{point.x, point.y, point.z + 0.6f, 0};
    };
    const auto look_pitch = [&](double elapsed) {
        return recorded ? path.at(elapsed * path_scale).pitch : ScriptCamera::pitch;
    };
    std::optional<HiddenPlayer> hidden;
    if (camera_motion) {
        script_camera.emplace(nullptr, eye(flight_position(0)), heading_at(0));
        if (*script_camera) script_camera->turn(heading_at(0), look_pitch(0));
        if (!*script_camera) {
            events.emit("error", script_camera->reason(), actual);
            return false;
        }
        hidden.emplace(ped);
        N::STREAMING::SET_FOCUS_POS_AND_VEL(flight_position(0), {0, 0, 0, 0});
    }
    if (actor && !script_camera) {
        const auto initial_heading = heading_at(0);
        const auto aligning = ticks();
        // Before the flight the camera may start far off the route. At the game's
        // frame rate the look input turns it slowly, so give it a full stick and time.
        auto error = steer_camera(initial_heading, 1.0f);
        while (error > camera_start_error && events.since(aligning) < 60.0) {
            next_tick();
            error = steer_camera(initial_heading, 1.0f);
        }
        if (error > camera_start_error) {
            events.emit("error", "flight_camera_initial_alignment_failed", actual);
            return false;
        }
    }
    const auto population = nearby_population(actual, ped);
    const auto observed_hour = N::CLOCK::GET_CLOCK_HOURS();
    if (observed_hour != static_cast<int>(hour)) {
        events.emit("error", "flight_clock_readback_mismatch", actual, 0, observed_hour);
        return false;
    }
    if (actor) {
        using SetPostPhysics = void (*)(void (*)());
        const auto core = GetModuleHandleW(L"shvi_core.dll");
        const auto callback = reinterpret_cast<SetPostPhysics>(
            core ? GetProcAddress(core, "shvi_benchmark_set_post_physics") : nullptr);
        if (!callback) {
            events.emit("error", "post_physics_callback_unavailable", actual);
            return false;
        }
        callback(apply_after_physics);
    }
    const auto flight = events.emit("phase", "flight", actual, 0, observed_hour, &population, weather_readback());
    // The actor moves once per frame. Placing it where the route is at the moment the move
    // runs makes the distance per frame follow the jitter of that moment (4 to 6.4 m/s for
    // 5 m/s), which shows as judder. Advance a route clock by the average frame time
    // instead, and pull it gently toward the real time so the pass keeps its length.
    double route_clock = 0, frame_average = 0;
    long long last_move = 0;
    const auto position_at_execution = [&] {
        const auto now = ticks();
        const auto real = events.since(flight);
        if (!last_move) {
            route_clock = real;
        } else {
            const auto interval = std::clamp(events.since(last_move), 0.0, 0.2);
            frame_average = frame_average ? frame_average + 0.05 * (interval - frame_average) : interval;
            // Never backwards: a clock ahead of the real time only slows down.
            route_clock += std::max(0.0, frame_average + 0.05 * (real - route_clock));
        }
        last_move = now;
        return flight_position(route_clock / seconds);
    };
    constexpr const char* names[] = {"quarter", "half", "three_quarters"};
    // The actor moves on every frame; step_ms only paces the other modes.
    const double movement_interval = actor ? 0.0 : step_ms / 1000.0;
    double next_move = actor ? 0 : movement_interval;
    N::Vec3 last_sample = actual;
    float travelled = 0;
    double next_sample = 1;
    ScenarioFile path_log(input_route ? _fsopen(pass_file("flight-path.csv").c_str(), "wb", _SH_DENYNO) : nullptr, &std::fclose);
    if (path_log) std::fputs("seconds,x,y,z\n", path_log.get());
    ScenarioFile actor_log(actor ? _fsopen(pass_file("flight-actor.csv").c_str(), "wb", _SH_DENYNO) : nullptr, &std::fclose);
    if (actor && !actor_log) {
        events.emit("error", "actor_telemetry_unavailable");
        return false;
    }
    if (actor_log) std::fputs("seconds,x,y,z,agl_m,camera_m,route_error_m,route_yaw_deg,camera_yaw,"
                              "camera_yaw_error,actor_heading_rad,camera_input_accepted\n", actor_log.get());
    const auto sample_actor = [&](double elapsed) {
        actual = player_position();
        if (!usable(actual) || N::PED::IS_PED_IN_ANY_VEHICLE(ped, false, false, false)) {
            events.emit("error", "actor_in_vehicle_or_unavailable", actual);
            return false;
        }
        const auto agl = N::ENTITY::GET_ENTITY_HEIGHT_ABOVE_GROUND(ped, false);
        const auto camera = N::CAM::GET_FINAL_RENDERED_CAM_COORD();
        const auto camera_distance = distance(camera, actual);
        // The route clock can trail the real time after a slowdown (up to 13 m measured), so
        // check the actor against the point it was last placed at.
        const auto route_error = distance(last_move ? deferred_point : flight_position(elapsed / seconds), actual);
        const auto heading = heading_at(elapsed) * rad_to_deg;
        const auto camera_heading = N::CAM::GET_FINAL_RENDERED_CAM_ROT(2).z * rad_to_deg;
        const auto camera_error = std::abs(std::remainder(camera_heading - heading, 360.0f));
        std::fprintf(actor_log.get(), "%.3f,%.4f,%.4f,%.4f,%.2f,%.2f,%.2f,%.2f,%.2f,%.2f,%.4f,%d\n",
                     elapsed, actual.x, actual.y, actual.z, agl, camera_distance, route_error,
                     heading, camera_heading, camera_error, N::ENTITY::GET_ENTITY_HEADING(ped), camera_input_accepted);
        std::fflush(actor_log.get());
        if (!std::isfinite(agl) || agl < 3 || agl > 30) {
            events.emit("error", "actor_altitude_outside_bounds", actual);
            return false;
        }
        if (!N::CAM::IS_SCREEN_FADED_IN() || !usable(camera) || camera_distance > camera_tolerance
            || route_error > actor_route_tolerance) {
            events.emit("error", "actor_camera_or_route_unverified", actual);
            return false;
        }
        return true;
    };
    if (actor && !sample_actor(0)) return false;
    ScenarioFile camera_log(camera_motion ? _fsopen(pass_file("flight-camera.csv").c_str(), "wb", _SH_DENYNO) : nullptr, &std::fclose);
    if (camera_motion && !camera_log) {
        events.emit("error", "camera_telemetry_unavailable");
        return false;
    }
    if (camera_log) std::fputs("seconds,x,y,z,route_error_m,route_yaw_deg,camera_yaw,camera_yaw_error\n", camera_log.get());
    N::Vec3 camera_point = eye(flight_position(0));
    N::Vec3 previous_camera_point = camera_point;
    double off_route_since = -1;
    // Where the camera is placed, by the real time since the flight began: every frame
    // shows the route at the moment it is drawn, whatever the frame times.
    const auto place_camera = [&](double elapsed) {
        const auto point = flight_position(elapsed / seconds);
        const auto ahead = flight_position(std::min(1.0, (elapsed + 0.5) / seconds));
        previous_camera_point = camera_point;
        camera_point = eye(point);
        script_camera->place(camera_point, heading_at(elapsed), look_pitch(elapsed));
        N::STREAMING::SET_FOCUS_POS_AND_VEL(point, {(ahead.x - point.x) * 2, (ahead.y - point.y) * 2,
                                                    (ahead.z - point.z) * 2, 0});
    };
    // Once a second: the rendered camera against where it was placed and against the
    // route's direction. The rendered frame can still show the place before this one: after
    // a freeze of several seconds that is far behind, so either place counts. Off the route,
    // it is checked again every 0.1 s, and only a camera off the route for a whole second
    // fails the pass (the frames after a freeze catch up). The view may lag by as much as
    // the route covers in a quarter of a second, and at least 6 m: 12.5 m at 180 km/h,
    // where the frame on screen is often one script tick behind.
    const auto sample_camera = [&](double elapsed, double& next) {
        actual = N::CAM::GET_FINAL_RENDERED_CAM_COORD();
        const auto route_error = std::min(distance(camera_point, actual), distance(previous_camera_point, actual));
        const auto tolerance = std::max(actor_route_tolerance,
            distance(flight_position(std::max(0.0, elapsed - 0.25) / seconds), flight_position(elapsed / seconds)));
        const auto heading = heading_at(elapsed) * rad_to_deg;
        const auto camera_heading = N::CAM::GET_FINAL_RENDERED_CAM_ROT(2).z * rad_to_deg;
        const auto camera_error = std::abs(std::remainder(camera_heading - heading, 360.0f));
        std::fprintf(camera_log.get(), "%.3f,%.4f,%.4f,%.4f,%.2f,%.2f,%.2f,%.2f\n", elapsed, actual.x, actual.y,
                     actual.z, route_error, heading, camera_heading, camera_error);
        std::fflush(camera_log.get());
        if (N::CAM::IS_SCREEN_FADED_IN() && usable(actual) && route_error <= tolerance) {
            off_route_since = -1;
            next = elapsed + 1;
            return true;
        }
        if (off_route_since < 0) off_route_since = elapsed;
        if (elapsed - off_route_since < 1.0) {
            next = elapsed + 0.1;
            return true;
        }
        events.emit("error", "camera_not_on_route", usable(actual) ? actual : N::Vec3{});
        return false;
    };
    ScenarioFile trace(trace_enabled ? _fsopen(pass_file("flight-native.csv").c_str(), "wb", _SH_DENYNO) : nullptr, &std::fclose);
    if (trace) std::fputs("qpc_ticks,event,x,y,z,thread_id\n", trace.get());
    const auto trace_at = [&](const char* event, N::Vec3 point, long long stamp, DWORD thread) {
        if (!trace) return;
        std::fprintf(trace.get(), "%lld,%s,%.4f,%.4f,%.4f,%lu\n", stamp, event, point.x, point.y, point.z, thread);
        std::fflush(trace.get());
    };
    const auto trace_move = [&](const char* event, N::Vec3 point) {
        trace_at(event, point, ticks(), GetCurrentThreadId());
    };
    const auto step_player = [&](N::Vec3 point, double elapsed) {
        trace_move("before_move", point);
        if (actor) {
            const auto state_off = N::ENTITY::GET_ENTITY_COLLISION_DISABLED(ped);
            N::ENTITY::FREEZE_ENTITY_POSITION(ped, true);
            N::ENTITY::SET_ENTITY_VELOCITY(ped, {0, 0, 0, 0});
            const auto heading = heading_at(elapsed);
            face_route(heading);
            if (!state_off) N::ENTITY::SET_ENTITY_COLLISION(ped, false, false, true);
            if (script_camera) script_camera->turn(heading);
            else steer_camera(heading);
            deferred_ped = ped;
            deferred_route_position = [](const void* context) {
                return (*static_cast<const decltype(position_at_execution)*>(context))();
            };
            deferred_route_context = &position_at_execution;
            move_state.store(MoveState::Requested, std::memory_order_release);
            const auto sent = ticks();
            do {
                next_tick();
                if (events.since(sent) > 2.0) {
                    auto pending = MoveState::Requested;
                    if (move_state.compare_exchange_strong(pending, MoveState::Idle)) break;
                }
            } while (move_state.load(std::memory_order_acquire) != MoveState::Done);
            if (!state_off) N::ENTITY::SET_ENTITY_COLLISION(ped, true, true, true);
            N::ENTITY::FREEZE_ENTITY_POSITION(ped, false);
            if (move_state.load() != MoveState::Done) {
                events.emit("error", "post_physics_move_not_scheduled", player_position());
                return false;
            }
            trace_at("coords_begin", deferred_point, deferred_begin, deferred_thread);
            trace_at("coords_return", deferred_point, deferred_end, deferred_thread);
            move_state.store(MoveState::Idle, std::memory_order_release);
        } else {
            move_player(ped, point, smooth);
        }
        trace_move("move_returned", point);
        return true;
    };
    // The hour the clock must show: set at the half-way checkpoint (hour_after_half), or at
    // each of the hour changes.
    int expected_hour = static_cast<int>(hour);
    bool hour_set = false;
    std::size_t next_hour_change = 0;
    const auto set_hour = [&](int value) {
        N::CLOCK::SET_CLOCK_TIME(value, 0, 0, false);
        expected_hour = value;
        hour_set = true;
    };
    const bool half_change = hour_after_half != hour || weather_after_half;
    for (int section = 1; section <= 4; ++section) {
        const double checkpoint = section * seconds / 4.0;
        auto elapsed = events.since(flight);
        while (elapsed < checkpoint) {
            while (next_hour_change < hour_changes.size() && elapsed * 1000 >= hour_changes[next_hour_change].first)
                set_hour(hour_changes[next_hour_change++].second);
            if (camera_motion) {
                place_camera(elapsed);
                if (elapsed >= next_sample) {
                    if (!sample_camera(elapsed, next_sample)) return false;
                }
                next_tick();
                elapsed = events.since(flight);
                continue;
            }
            if (input_route && elapsed >= next_sample) {
                const auto position = player_position();
                if (usable(position)) {
                    travelled += distance(position, last_sample);
                    last_sample = position;
                    if (path_log) {
                        std::fprintf(path_log.get(), "%.3f,%.4f,%.4f,%.4f\n", elapsed, position.x, position.y, position.z);
                        std::fflush(path_log.get());
                    }
                }
                next_sample = elapsed + 1;
            }
            if (actor && elapsed >= next_sample) {
                if (!sample_actor(elapsed)) return false;
                next_sample = elapsed + 1;
            }
            if (!observe_only && elapsed >= next_move) {
                next_move = elapsed + movement_interval;
                const auto point = flight_position(elapsed / seconds);
                if (can_move_player(ped)) {
                    if (!step_player(point, elapsed)) return false;
                    if (actor) {
                        elapsed = events.since(flight);
                        continue;
                    }
                } else {
                    trace_move("move_skipped", point);
                }
            }
            next_tick();
            elapsed = events.since(flight);
        }
        // The actor is placed from the post-physics callback, where the route is at the time
        // it runs: at a low frame rate that is past the checkpoint, so check where it was put.
        const auto point = observe_only ? player_position()
            : actor ? deferred_point
            : camera_motion ? camera_point : flight_position(checkpoint / seconds);
        if (!observe_only && !actor && !camera_motion) {
            if (!can_move_player(ped)) {
                events.emit("error", "player_or_camera_unavailable_at_checkpoint", player_position());
                return false;
            }
            if (!step_player(point, 0)) return false;
        }
        next_move = events.since(flight) + movement_interval;
        // The camera keeps flying through the checkpoint: a frame without a new place
        // would show as a stop.
        if (camera_motion) place_camera(events.since(flight));
        next_tick();
        if (stationary) actual = point;
        else if (camera_motion) {
            // The same check as every second of the flight, the camera still flying: here
            // it would stop for as long as it waits, and at 180 km/h the frame on screen is
            // already a few metres behind the place just set.
            if (!sample_camera(events.since(flight), next_sample)) return false;
        } else if (!check_position(events, ped, point, actual)) return false;
        if (actor && !sample_actor(checkpoint)) return false;
        if (input_route && travelled < 2.0f) {
            events.emit("error", "input_route_player_did_not_move", actual);
            return false;
        }
        travelled = 0;
        if (section == 2 && half_change) {
            if (hour_after_half != hour) set_hour(static_cast<int>(hour_after_half));
            if (weather_after_half) {
                weather = weather_after_half;
                set_weather(weather);
            }
            if (camera_motion) place_camera(events.since(flight));
            next_tick();
        }
        const auto current_hour = N::CLOCK::GET_CLOCK_HOURS();
        if (hour_set && current_hour != expected_hour) {
            events.emit("error", "flight_clock_readback_mismatch", actual, 0, current_hour);
            return false;
        }
        const auto checkpoint_population = nearby_population(actual, ped);
        if (section < 4) {
            events.emit("checkpoint", names[section - 1], actual, 0, current_hour,
                        &checkpoint_population, weather_readback());
        } else {
            events.emit("finish", "flyover", actual, 0, current_hour, &checkpoint_population, weather_readback());
        }
    }
    return true;
}

void run_flyover(void*) {
    const auto file = scenario_file();
    if (!file) return;
    const Events events(file.get());
    if (!check_natives(events, required_natives)) return;
    const auto passes = scenario_setting("BENCHMARK_PASS_COUNT", 0);
    if (passes < 1 || passes > 64) {
        events.emit("error", "invalid_pass_count");
        return;
    }
    if (!use_pass_settings(1)) {
        events.emit("error", "pass_setting_too_long");
        return;
    }
    const auto anchor = wait_for_player(events);
    if (!usable(anchor)) return;
    const auto ped = N::PLAYER::PLAYER_PED_ID();
    if (!(ped.lo || ped.hi)) {
        events.emit("error", "player_unavailable");
        return;
    }
    for (unsigned index = 1; index <= passes; ++index) {
        if (index > 1 && !use_pass_settings(index)) {
            events.emit("error", "pass_setting_too_long");
            return;
        }
        if (!run_pass(events, ped, index == 1 ? anchor : player_position(), index == 1)) return;
    }
    events.emit("finish", "session", player_position());
}

}  // namespace

extern "C" SHVI_PLUGIN_EXPORT int shvi_plugin_load(const shvi_api* api) {
    if (!shvi_api_compatible(api) || !SHVI_API_HAS(api, native_exists)) return SHVI_E_ABI_MISMATCH;
    shvi::api() = api;
    press_through_title_screen(SHVI_THIS_MODULE);
    return api->script_register(SHVI_THIS_MODULE, run_flyover, nullptr);
}
