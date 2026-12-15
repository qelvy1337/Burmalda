// Route scout: helps author a track by playing.
//
// F9 marks where the player is (marks.jsonl, a beep confirms). M starts recording
// the camera, M again stops: path-<n>.csv holds where the camera was and where it
// looked every 0.1 s (a help box shows while it records), raw material that
// path_tool.py cleans into a track's [path]. N makes the character drive the car they
// sit in on their own at about 160 km/h, to the map's waypoint when one is set, else
// anywhere along the roads; N again gives the wheel back: record that drive with M for
// path_tool.py fly. status.json
// says where the player is now, about twice a second. A helper appends lines
// to commands.txt, read as they arrive:
//   tp X Y Z [HEADING_DEG]     the game's own teleport, on foot
//   hover X Y Z [HEADING_DEG]  teleport, then hold the player there in the air
//                              (frozen, no gravity or collision), facing the heading,
//                              to see what a flight at that height shows
//   look HEADING_DEG           turn the gameplay camera toward a heading
//   free                       let go: gravity, collision, movement back
//   time HOUR                  set the clock
//   weather sunny|overcast|fog
//   drive [KMH]                drive on their own (N), at KMH (default 160)
// Files live in BENCHMARK_SCOUT_DIR, else in a scout folder next to ScriptHook's
// plugins folder (<ScriptHook>\scout): the game's current folder can be read-only.
// What the scout does also goes to shvi.log and, with ScriptHook ABI 1.8 or later,
// to the game's help box at the top left.
#include "benchmark_scene.hpp"

#include <algorithm>
#include <cstring>
#include <numbers>
#include <sstream>
#include <string>

namespace {

const char* required_natives[] = {
    "PLAYER_PED_ID", "GET_ENTITY_COORDS", "GET_ENTITY_HEADING", "GET_ENTITY_HEIGHT_ABOVE_GROUND",
    "START_PLAYER_TELEPORT", "GET_PLAYER_INDEX", "FREEZE_ENTITY_POSITION", "SET_ENTITY_HEADING",
    "SET_ENTITY_COLLISION", "SET_PED_GRAVITY", "SET_ENTITY_HAS_GRAVITY", "SET_ENTITY_VELOCITY",
    "SET_CLOCK_TIME", "GET_CLOCK_HOURS", "SET_WEATHER_TYPE", "GET_FINAL_RENDERED_CAM_COORD",
    "GET_FINAL_RENDERED_CAM_ROT", "IS_PED_IN_ANY_VEHICLE", "SET_CONTROL_VALUE_NEXT_FRAME",
    "IS_SCREEN_FADED_IN",
};
// N: the game's own driver on the roads. Optional: without them N says so.
const char* drive_natives[] = {
    "GET_VEHICLE_PED_IS_USING", "TASK_VEHICLE_DRIVE_WANDER", "SET_DRIVE_TASK_CRUISE_SPEED", "CLEAR_PED_TASKS",
    "IS_WAYPOINT_ACTIVE", "_GET_WAYPOINT_COORDS", "TASK_VEHICLE_DRIVE_TO_COORD",
};
// Avoid cars, swerve around them and ignore red lights (the game's driving-style flags).
constexpr std::uint32_t fast_driving_style = 786468;
constexpr float rad_to_deg = 180.0f / std::numbers::pi_v<float>;
constexpr unsigned input_look_lr = 0xA987235F;

std::string folder() {
    char path[1024]{};
    const auto length = GetEnvironmentVariableA("BENCHMARK_SCOUT_DIR", path, sizeof(path));
    std::string dir = length && length < sizeof(path) ? path : "";
    if (dir.empty()) {
        HMODULE self{};
        char module[MAX_PATH]{};
        if (GetModuleHandleExA(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                               reinterpret_cast<LPCSTR>(&folder), &self)
            && GetModuleFileNameA(self, module, MAX_PATH) < MAX_PATH) {
            dir = module;
            dir.resize(dir.find_last_of("\\/"));      // <ScriptHook>\plugins
            dir.resize(dir.find_last_of("\\/") + 1);  // <ScriptHook>\ (backslash kept)
            dir += "scout";
            CreateDirectoryA(dir.c_str(), nullptr);
        } else {
            dir = ".";
        }
    }
    if (dir.back() != '\\' && dir.back() != '/') dir += '\\';
    return dir;
}

// The game's help box (ABI 1.8 and later); -1 keeps it until cleared. Older hosts: nothing.
std::uint64_t notice(const std::string& text, std::int32_t duration_ms) {
    std::uint64_t id = 0;
    const auto* api = shvi::api();
    if (SHVI_API_HAS(api, hud_help_clear) && api->hud_help_show) api->hud_help_show(text.c_str(), duration_ms, &id);
    return id;
}

void clear_notice(std::uint64_t id) {
    const auto* api = shvi::api();
    if (id && SHVI_API_HAS(api, hud_help_clear) && api->hud_help_clear) api->hud_help_clear(id);
}

float heading_deg(shvi_entity_ref ped) {
    return std::remainder(N::ENTITY::GET_ENTITY_HEADING(ped) * rad_to_deg, 360.0f);
}

void set_heading(shvi_entity_ref ped, float degrees) {
    auto radians = degrees / rad_to_deg;
    if (radians < 0) radians += 2 * std::numbers::pi_v<float>;
    N::ENTITY::SET_ENTITY_HEADING(ped, radians);
}

struct Scout {
    std::string dir = folder();
    shvi_entity_ref ped{};
    bool hovering = false;
    N::Vec3 hover_at{};
    float look_target = 0;
    long long look_until = 0;
    std::size_t command_offset = 0;
    int marks = 0;
    bool f9_down = false;
    bool m_down = false;
    bool n_down = false;
    bool driving = false;
    bool to_waypoint = false;
    N::Vec3 destination{};
    std::FILE* recording = nullptr;
    std::string recording_name;
    std::uint64_t recording_notice = 0;
    long long recording_start = 0;
    long long next_sample = 0;
    long long next_status = 0;
    long long frequency = [] { LARGE_INTEGER f{}; QueryPerformanceFrequency(&f); return f.QuadPart; }();

    double seconds_since(long long start) const { return static_cast<double>(ticks() - start) / frequency; }

    void log(const char* line) {
        shvi::api()->log((std::string("route_scout: ") + line).c_str());
        if (auto* file = std::fopen((dir + "scout.log").c_str(), "ab")) {
            std::fprintf(file, "%s\n", line);
            std::fclose(file);
        }
    }

    std::string describe(const char* kind) {
        const auto p = N::ENTITY::GET_ENTITY_COORDS(ped, true);
        const auto agl = N::ENTITY::GET_ENTITY_HEIGHT_ABOVE_GROUND(ped, false);
        const auto camera = N::CAM::GET_FINAL_RENDERED_CAM_ROT(2);
        char text[512];
        std::snprintf(text, sizeof(text),
            "{\"kind\":\"%s\",\"x\":%.3f,\"y\":%.3f,\"z\":%.3f,\"heading_deg\":%.1f,\"agl_m\":%.2f,"
            "\"ground_z\":%.3f,\"camera_yaw_deg\":%.1f,\"hour\":%d,\"in_vehicle\":%s,\"hovering\":%s,"
            "\"qpc_ticks\":%lld}",
            kind, p.x, p.y, p.z, heading_deg(ped), agl, p.z - agl, camera.z * rad_to_deg,
            N::CLOCK::GET_CLOCK_HOURS(),
            N::PED::IS_PED_IN_ANY_VEHICLE(ped, false, false, false) ? "true" : "false",
            hovering ? "true" : "false", ticks());
        return text;
    }

    void mark() {
        ++marks;
        auto line = describe("mark");
        line.insert(1, "\"n\":" + std::to_string(marks) + ",");
        if (auto* file = std::fopen((dir + "marks.jsonl").c_str(), "ab")) {
            std::fprintf(file, "%s\n", line.c_str());
            std::fclose(file);
        }
        MessageBeep(MB_OK);
        log(("marked " + line).c_str());
    }

    // M: start or stop recording the rendered camera into the next free path-<n>.csv.
    void toggle_recording() {
        if (recording) {
            std::fclose(recording);
            recording = nullptr;
            MessageBeep(MB_OK);
            clear_notice(recording_notice);
            recording_notice = 0;
            notice("Camera saved: " + recording_name, 5000);
            log(("recording stopped: " + dir + recording_name).c_str());
            return;
        }
        std::string name;
        for (int number = 1; number < 1000; ++number) {
            recording_name = "path-" + std::to_string(number) + ".csv";
            name = dir + recording_name;
            if (GetFileAttributesA(name.c_str()) == INVALID_FILE_ATTRIBUTES) break;
        }
        recording = std::fopen(name.c_str(), "wb");
        if (!recording) {
            notice("Cannot record: " + name + " cannot be written", 8000);
            log(("recording: cannot write " + name).c_str());
            return;
        }
        std::fputs("seconds,x,y,z,pitch_deg,yaw_deg\n", recording);
        recording_start = ticks();
        next_sample = recording_start;
        MessageBeep(MB_ICONASTERISK);
        recording_notice = notice("Recording the camera (" + recording_name + "): M to stop", -1);
        log(("recording to " + name).c_str());
    }

    // N: the character drives the car they sit in along the roads, or stops doing so.
    void toggle_drive(float kmh = 160) {
        for (const auto* native : drive_natives) {
            if (!shvi::api()->native_exists(shvi::sdk::EngineHash(native))) {
                notice(std::string("Cannot drive: this ScriptHook lacks ") + native, 8000);
                return;
            }
        }
        if (driving) {
            N::TASK::CLEAR_PED_TASKS(ped, false, false);
            driving = false;
            notice("Driving: the wheel is yours again", 4000);
            log("drive stopped");
            return;
        }
        const auto vehicle = N::PED::GET_VEHICLE_PED_IS_USING(ped, false);
        if (!N::PED::IS_PED_IN_ANY_VEHICLE(ped, false, false, false) || !(vehicle.lo || vehicle.hi)) {
            notice("Get in a car first, then press N", 5000);
            return;
        }
        release();
        const auto speed = std::clamp(kmh, 20.0f, 300.0f) / 3.6f;
        to_waypoint = N::HUD::IS_WAYPOINT_ACTIVE();
        std::string where = "along the roads";
        if (to_waypoint) {
            destination = N::MAP::_GET_WAYPOINT_COORDS();
            const auto p = N::ENTITY::GET_ENTITY_COORDS(ped, true);
            const auto km = std::hypot(destination.x - p.x, destination.y - p.y) / 1000.0f;
            char text[64];
            std::snprintf(text, sizeof text, "to the waypoint (%.1f km)", km);
            where = text;
            N::TASK::TASK_VEHICLE_DRIVE_TO_COORD(ped, vehicle, destination, speed, 1, 0, fast_driving_style, 20.0f, -1.0f);
        } else {
            N::TASK::TASK_VEHICLE_DRIVE_WANDER(ped, vehicle, speed, fast_driving_style, false);
        }
        N::TASK::SET_DRIVE_TASK_CRUISE_SPEED(ped, speed);
        driving = true;
        notice("Driving " + where + " at " + std::to_string(static_cast<int>(kmh)) + " km/h: M records, N stops", 6000);
        log(("drive " + where + " at " + std::to_string(static_cast<int>(kmh)) + " km/h").c_str());
    }

    void sample_camera() {
        if (!recording || ticks() < next_sample) return;
        next_sample = ticks() + frequency / 10;
        const auto p = N::CAM::GET_FINAL_RENDERED_CAM_COORD();
        const auto r = N::CAM::GET_FINAL_RENDERED_CAM_ROT(2);
        if (!usable(p) || !std::isfinite(r.x) || !std::isfinite(r.z)) return;
        std::fprintf(recording, "%.3f,%.4f,%.4f,%.4f,%.3f,%.3f\n", seconds_since(recording_start), p.x, p.y,
                     p.z, r.x * rad_to_deg, r.z * rad_to_deg);
        std::fflush(recording);
    }

    void status() {
        const auto text = describe("status");
        const auto temporary = dir + "status.tmp";
        if (auto* file = std::fopen(temporary.c_str(), "wb")) {
            std::fprintf(file, "%s\n", text.c_str());
            std::fclose(file);
            MoveFileExA(temporary.c_str(), (dir + "status.json").c_str(), MOVEFILE_REPLACE_EXISTING);
        }
    }

    void release() {
        if (!hovering) return;
        hovering = false;
        N::ENTITY::SET_ENTITY_COLLISION(ped, true, true, true);
        N::PED::SET_PED_GRAVITY(ped, true);
        N::ENTITY::SET_ENTITY_HAS_GRAVITY(ped, true);
        N::ENTITY::FREEZE_ENTITY_POSITION(ped, false);
    }

    bool teleport(N::Vec3 target, float heading) {
        release();
        set_heading(ped, heading);
        N::PLAYER::START_PLAYER_TELEPORT(N::PLAYER::GET_PLAYER_INDEX(), target, heading / rad_to_deg,
                                         false, false, false, false, false, false);
        const auto started = ticks();
        while (seconds_since(started) < 25) {
            shvi::wait(0);
            const auto p = N::ENTITY::GET_ENTITY_COORDS(ped, true);
            // Height counts too: going down from a hover to the ground at the same spot
            // is a teleport whose horizontal distance is already zero.
            if (N::CAM::IS_SCREEN_FADED_IN() && usable(p) && distance(p, target) < 3.0f) return true;
        }
        return false;
    }

    void hover(N::Vec3 target, float heading) {
        if (!teleport(target, heading)) {
            log("hover: teleport not confirmed");
        }
        hovering = true;
        hover_at = target;
        N::ENTITY::FREEZE_ENTITY_POSITION(ped, true);
        N::ENTITY::SET_ENTITY_VELOCITY(ped, {0, 0, 0, 0});
        N::PED::SET_PED_GRAVITY(ped, false);
        N::ENTITY::SET_ENTITY_HAS_GRAVITY(ped, false);
        N::ENTITY::SET_ENTITY_COLLISION(ped, false, false, true);
        set_heading(ped, heading);
        look(heading);
    }

    void look(float heading) {
        look_target = heading;
        look_until = ticks() + 30 * frequency;
    }

    void steer_camera() {
        if (!look_until || ticks() > look_until) return;
        const auto yaw = N::CAM::GET_FINAL_RENDERED_CAM_ROT(2).z * rad_to_deg;
        const auto error = std::remainder(look_target - yaw, 360.0f);
        if (!std::isfinite(error) || std::abs(error) < 3) {
            look_until = 0;
            return;
        }
        N::PAD::SET_CONTROL_VALUE_NEXT_FRAME(0, input_look_lr, std::clamp(-error / 45.0f, -1.0f, 1.0f));
    }

    void run(const std::string& line) {
        std::istringstream words(line);
        std::string verb;
        words >> verb;
        float x = 0, y = 0, z = 0, h = heading_deg(ped);
        if (verb == "tp" || verb == "hover") {
            if (!(words >> x >> y >> z)) { log(("bad command: " + line).c_str()); return; }
            words >> h;
            if (verb == "tp") teleport({x, y, z}, h); else hover({x, y, z}, h);
        } else if (verb == "look") {
            if (words >> h) look(h);
        } else if (verb == "drive") {
            float kmh = 160;
            words >> kmh;
            if (driving) toggle_drive();
            toggle_drive(kmh);
        } else if (verb == "free") {
            release();
        } else if (verb == "time") {
            int hour = 12;
            if (words >> hour) N::CLOCK::SET_CLOCK_TIME(std::clamp(hour, 0, 23), 0, 0, false);
        } else if (verb == "weather") {
            std::string name;
            words >> name;
            const std::uint32_t hash = name == "sunny" ? 0x614A1F91u : name == "overcast" ? 0xBB898D2Du
                                     : name == "fog" ? 0xD61BDE01u : 0u;
            if (hash) N::MISC::SET_WEATHER_TYPE(hash, true, true, false, 0.0f, false, true);
        } else if (!verb.empty()) {
            log(("unknown command: " + line).c_str());
            return;
        }
        log(("done: " + line).c_str());
        status();
    }

    void read_commands() {
        auto* file = std::fopen((dir + "commands.txt").c_str(), "rb");
        if (!file) return;
        std::fseek(file, 0, SEEK_END);
        const auto size = static_cast<std::size_t>(std::ftell(file));
        if (size < command_offset) command_offset = 0;
        std::string text(size - command_offset, '\0');
        std::fseek(file, static_cast<long>(command_offset), SEEK_SET);
        const auto got = std::fread(text.data(), 1, text.size(), file);
        std::fclose(file);
        text.resize(got);
        const auto end = text.rfind('\n');
        if (end == std::string::npos) return;
        command_offset += end + 1;
        std::istringstream lines(text.substr(0, end));
        for (std::string line; std::getline(lines, line);) {
            if (!line.empty() && line.back() == '\r') line.pop_back();
            run(line);
        }
    }

    void tick() {
        const bool down = (GetAsyncKeyState(VK_F9) & 0x8000) != 0;
        if (down && !f9_down) mark();
        f9_down = down;
        const bool m = (GetAsyncKeyState('M') & 0x8000) != 0;
        if (m && !m_down) toggle_recording();
        m_down = m;
        const bool n = (GetAsyncKeyState('N') & 0x8000) != 0;
        if (n && !n_down) toggle_drive();
        n_down = n;
        if (driving && to_waypoint) {
            const auto p = N::ENTITY::GET_ENTITY_COORDS(ped, true);
            if (std::hypot(destination.x - p.x, destination.y - p.y) < 40.0f) {
                to_waypoint = false;
                notice("Arrived at the waypoint: M stops recording, N gives the wheel back", 8000);
                log("drive arrived at the waypoint");
            }
        }
        sample_camera();
        if (hovering) {
            N::ENTITY::FREEZE_ENTITY_POSITION(ped, true);
            N::ENTITY::SET_ENTITY_VELOCITY(ped, {0, 0, 0, 0});
        }
        steer_camera();
        if (ticks() >= next_status) {
            read_commands();
            status();
            next_status = ticks() + frequency / 2;
        }
    }
};

void run_scout(void*) {
    Scout scout;
    for (const auto* native : required_natives) {
        if (!shvi::api()->native_exists(shvi::sdk::EngineHash(native))) {
            scout.log((std::string("missing native ") + native).c_str());
            return;
        }
    }
    while (!in_game()) shvi::wait(250);
    scout.ped = N::PLAYER::PLAYER_PED_ID();
    // Commands written before the game was ready are ignored.
    if (auto* file = std::fopen((scout.dir + "commands.txt").c_str(), "rb")) {
        std::fseek(file, 0, SEEK_END);
        scout.command_offset = static_cast<std::size_t>(std::ftell(file));
        std::fclose(file);
    }
    scout.log(("ready: F9 marks the player's position, M records the camera; files in " + scout.dir).c_str());
    notice("Route scout: F9 marks a point, M records the camera, N drives on its own", 6000);
    for (;;) {
        const auto current = N::PLAYER::PLAYER_PED_ID();
        if (current.lo || current.hi) scout.ped = current;
        scout.tick();
        shvi::wait(0);
    }
}

}  // namespace

extern "C" SHVI_PLUGIN_EXPORT int shvi_plugin_load(const shvi_api* api) {
    // The scout uses nothing newer than ABI 1.7, so it also loads next to a player's own,
    // older ScriptHook (a smaller api table): same major version, and the calls it makes.
    if (!api || api->abi_major != SHVI_ABI_MAJOR || !SHVI_API_HAS(api, native_exists)
        || !SHVI_API_HAS(api, script_register)) return SHVI_E_ABI_MISMATCH;
    shvi::api() = api;
    return api->script_register(SHVI_THIS_MODULE, run_scout, nullptr);
}
