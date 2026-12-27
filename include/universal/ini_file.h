// SPDX-License-Identifier: MIT
// From iannitram/ACNH-Universal runtime/src/ini_file.h at b7cc8f74405e32454a227ebd36d80239091b688a.
// Copyright (c) 2026 BelmanteGu (SuperMarioWonderRecomp)
// Copyright (c) 2026 ACNHRecomp contributors
//
// Reading a settings file that is going to be written back: the C++ twin of
// universal_core::config::read_file, for a runtime written in C++. One that is there but can't be
// read isn't an empty one. Writing that back would lose the player's other settings.
#pragma once

#include <cstddef>
#include <cstdio>
#include <filesystem>
#include <string>
#include <system_error>

namespace universal {

enum class IniRead { Ok, Missing, Failed };

// The whole file, with lines of any length (up to 64 MiB: no settings file is that long). `text` is "" unless Ok. From
// one handle to its end, and not by a size asked for before: another program may replace the file meanwhile (by a
// rename), and the size of the old one would cut the new one.
inline IniRead read_ini(const std::filesystem::path& path, std::string& text) {
    namespace fs = std::filesystem;
    constexpr size_t kMost = size_t(64) << 20;
    text.clear();
    std::error_code ec;
    const fs::file_status st = fs::status(path, ec);
    if (st.type() == fs::file_type::not_found) return IniRead::Missing;
    if (ec || !fs::is_regular_file(st)) return IniRead::Failed;  // nor a pipe, which could be waited on for ever
#if defined(_WIN32)
    std::FILE* f = _wfopen(path.c_str(), L"rb");
#else
    std::FILE* f = std::fopen(path.c_str(), "rb");
#endif
    if (!f) return IniRead::Failed;
    char buf[4096];
    size_t n;
    while (text.size() <= kMost && (n = std::fread(buf, 1, sizeof buf, f)) > 0) text.append(buf, n);
    const bool ok = !std::ferror(f) && text.size() <= kMost;
    std::fclose(f);
    if (!ok) text.clear();
    return ok ? IniRead::Ok : IniRead::Failed;
}

}  // namespace universal
