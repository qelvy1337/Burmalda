#pragma once

#include "benchmark_scene.hpp"
#include <algorithm>
#include <cctype>
#include <cstdio>
#include <numbers>
#include <string>
#include <vector>

namespace benchmark_route {

inline bool parse_point(char*& cursor, N::Vec3& position) {
    for (auto* component : {&position.x, &position.y, &position.z}) {
        char* end = nullptr;
        *component = std::strtof(cursor, &end);
        if (end == cursor) return false;
        cursor = end;
    }
    while (std::isspace(static_cast<unsigned char>(*cursor))) ++cursor;
    return usable(position);
}

inline bool route_point(const char* setting, N::Vec3& position) {
    char text[128]{};
    const auto length = GetEnvironmentVariableA(setting, text, sizeof(text));
    char* cursor = text;
    return length && length < sizeof(text) && parse_point(cursor, position) && !*cursor;
}

inline bool read_waypoints(std::vector<N::Vec3>& points) {
    char text[2048]{};
    const auto length = GetEnvironmentVariableA("BENCHMARK_FLIGHT_VIA", text, sizeof(text));
    if (!length) return true;
    if (length >= sizeof(text)) return false;
    char* cursor = text;
    do {
        N::Vec3 point{};
        if (points.size() == 15 || !parse_point(cursor, point)) return false;
        points.push_back(point);
        if (!*cursor) return true;
    } while (*cursor++ == ';');
    return false;
}

inline N::Vec3 interpolate(N::Vec3 start, N::Vec3 finish, double fraction) {
    const auto t = static_cast<float>(fraction);
    return {std::lerp(start.x, finish.x, t), std::lerp(start.y, finish.y, t),
            std::lerp(start.z, finish.z, t), 0};
}

inline N::Vec3 route_position(const std::vector<N::Vec3>& points, double fraction, bool smooth) {
    const auto legs = points.size() - 1;
    const auto time = std::clamp(fraction, 0.0, 1.0) * legs;
    const auto leg = std::min(static_cast<std::size_t>(time), legs - 1);
    const auto local = static_cast<float>(time - leg);
    const auto from = points[leg], to = points[leg + 1];
    if (!smooth || legs == 1) return interpolate(from, to, local);

    const auto previous = points[leg ? leg - 1 : leg];
    const auto next = points[std::min(leg + 2, legs)];
    const auto square = local * local, cube = square * local;
    const auto component = [&](float a, float b, float c, float d) {
        return (2 * cube - 3 * square + 1) * b + (cube - 2 * square + local) * (c - a) / 2
             + (3 * square - 2 * cube) * c + (cube - square) * (d - b) / 2;
    };
    return {component(previous.x, from.x, to.x, next.x),
            component(previous.y, from.y, to.y, next.y),
            component(previous.z, from.z, to.z, next.z), 0};
}

// A track's camera path: where the camera is and where it looks, sample by sample. The
// runner writes it from the track's [path] table, already cleaned by path_tool.py; the
// flight replays it as it is, on its own clock, so every run shows the same journey.
// Angles are kept in radians, yaw unwrapped (no jump at +-180 degrees).
struct PathSample {
    double seconds = 0;
    N::Vec3 position{};
    float pitch = 0, yaw = 0;
};

class RecordedPath {
public:
    // Columns: seconds,x,y,z,pitch_deg,yaw_deg. Null when loaded, else why not: the file
    // cannot be opened, or it has fewer than two samples, more than 36000, unusable
    // positions or times that do not increase.
    const char* load(const char* file) {
        std::FILE* input = nullptr;
        if (_wfopen_s(&input, widen(file).c_str(), L"rb") || !input) return "flight_path_unreadable";
        char line[256];
        bool header = true;
        constexpr float deg_to_rad = std::numbers::pi_v<float> / 180.0f;
        while (std::fgets(line, sizeof(line), input)) {
            if (header) { header = false; continue; }
            PathSample sample;
            float pitch_deg = 0, yaw_deg = 0;
            if (std::sscanf(line, "%lf,%f,%f,%f,%f,%f", &sample.seconds, &sample.position.x, &sample.position.y,
                            &sample.position.z, &pitch_deg, &yaw_deg) != 6
                || !usable(sample.position) || !std::isfinite(pitch_deg) || !std::isfinite(yaw_deg)
                || (!samples_.empty() && sample.seconds <= samples_.back().seconds) || samples_.size() == 36000) {
                std::fclose(input);
                samples_.clear();
                return "flight_path_invalid";
            }
            sample.pitch = pitch_deg * deg_to_rad;
            sample.yaw = yaw_deg * deg_to_rad;
            if (!samples_.empty())
                sample.yaw = samples_.back().yaw + std::remainder(sample.yaw - samples_.back().yaw,
                                                                  2 * std::numbers::pi_v<float>);
            samples_.push_back(sample);
        }
        std::fclose(input);
        if (samples_.size() < 2) {
            samples_.clear();
            return "flight_path_invalid";
        }
        return nullptr;
    }
    double duration() const { return samples_.back().seconds - samples_.front().seconds; }
    N::Vec3 start() const { return samples_.front().position; }

    // The camera at `seconds` since the start of the path: position on a Catmull-Rom curve
    // through the samples, rotation between them.
    PathSample at(double seconds) const {
        const auto time = std::clamp(samples_.front().seconds + seconds, samples_.front().seconds,
                                     samples_.back().seconds);
        auto next = std::upper_bound(samples_.begin(), samples_.end(), time,
            [](double value, const PathSample& sample) { return value < sample.seconds; });
        if (next == samples_.end()) next = samples_.end() - 1;
        if (next == samples_.begin()) next = samples_.begin() + 1;
        const auto leg = static_cast<std::size_t>(next - samples_.begin()) - 1;
        const auto& from = samples_[leg];
        const auto& to = samples_[leg + 1];
        const auto local = static_cast<float>((time - from.seconds) / (to.seconds - from.seconds));
        const std::vector<N::Vec3> around{samples_[leg ? leg - 1 : leg].position, from.position, to.position,
                                          samples_[std::min(leg + 2, samples_.size() - 1)].position};
        PathSample result;
        result.seconds = time;
        result.position = catmull_rom(around, local);
        result.pitch = std::lerp(from.pitch, to.pitch, local);
        result.yaw = std::remainder(std::lerp(from.yaw, to.yaw, local), 2 * std::numbers::pi_v<float>);
        return result;
    }

private:
    // The runner passes the path in the system code page.
    static std::wstring widen(const char* text) {
        const int length = MultiByteToWideChar(CP_ACP, 0, text, -1, nullptr, 0);
        std::wstring wide(length > 0 ? length : 1, L'\0');
        if (length > 0) MultiByteToWideChar(CP_ACP, 0, text, -1, wide.data(), length);
        return wide.c_str();
    }

    static N::Vec3 catmull_rom(const std::vector<N::Vec3>& p, float t) {
        const auto square = t * t, cube = square * t;
        const auto component = [&](float a, float b, float c, float d) {
            return (2 * cube - 3 * square + 1) * b + (cube - 2 * square + t) * (c - a) / 2
                 + (3 * square - 2 * cube) * c + (cube - square) * (d - b) / 2;
        };
        return {component(p[0].x, p[1].x, p[2].x, p[3].x), component(p[0].y, p[1].y, p[2].y, p[3].y),
                component(p[0].z, p[1].z, p[2].z, p[3].z), 0};
    }

    std::vector<PathSample> samples_;
};

}
