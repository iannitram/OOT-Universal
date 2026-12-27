// SPDX-License-Identifier: MIT
// From iannitram/ACNH-Universal runtime/include/nx/env_flag.h at b7cc8f74405e (commit e998551b).
//
// Boolean environment switches: one rule for every on/off switch a port's C++ runtime reads.
//
// 0, false, off, no or an empty value mean off, any other value means on, ignoring ASCII case and
// surrounding ASCII whitespace (space, \t, \n, \r, \v, \f). An unset switch takes the default its
// caller passes. The Rust side is universal_core::envflag (crates/universal-core/src/envflag.rs),
// which follows the same rule; that file holds the master copy of the value table below, and
// templates/tests/env_flag_test.cpp checks the same values here. Change all three together.
//
//   OFF: "" " " "0" "false" "FALSE" "False" "off" "OFF" "Off" "no" "NO" "No" " 0 " "off\n"
//        "\t0\t" "\v0\v" "\fno\r\n"
//   ON:  "1" "true" "TRUE" "on" "On" "yes" "YES" "2" "00" "01" "10" "-1" "anything" "0x0"
//        "nope" "offline" "learn", a UTF-8 no-break space then 0 ("\xC2\xA0" "0") and 0 then an
//        ideographic space ("0\xE3\x80\x80"): only ASCII whitespace is trimmed
//
// C++17 only (lambdas, a namespace). A port whose runtime is plain C needs a C twin of this file;
// that is not written yet.
//
// Check it builds on its own and passes the table (from the repo root):
//   c++ -std=c++17 -Wall -Wextra -Werror -I templates/include templates/tests/env_flag_test.cpp -o env_flag_test && ./env_flag_test
//   cl /nologo /std:c++17 /W4 /WX /EHsc /I templates\include templates\tests\env_flag_test.cpp && env_flag_test.exe
#pragma once

#include <cstddef>
#include <cstdlib>
#include <cstring>

namespace universal {

// true unless value is one of the off words (0, false, off, no) or empty. nullptr counts as empty.
inline bool env_flag_value(const char* value) {
    if (!value) return false;
    auto space = [](char c) { return c == ' ' || c == '\t' || c == '\n' || c == '\r' || c == '\v' || c == '\f'; };
    const char* b = value;
    const char* e = value + std::strlen(value);
    while (b < e && space(*b)) b++;
    while (e > b && space(e[-1])) e--;
    auto is = [&](const char* word) {
        std::size_t n = std::strlen(word);
        if (static_cast<std::size_t>(e - b) != n) return false;
        for (std::size_t i = 0; i < n; i++) {
            char c = b[i];
            if (c >= 'A' && c <= 'Z') c = static_cast<char>(c - 'A' + 'a');
            if (c != word[i]) return false;
        }
        return true;
    };
    return !(b == e || is("0") || is("false") || is("off") || is("no"));
}

// The switch name: `unset` when it is not in the environment, else its value through env_flag_value.
// An empty value is off; it does not fall back to `unset`.
inline bool env_flag(const char* name, bool unset = false) {
#if defined(__clang__)
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"  // getenv under the MSVC CRT: this only reads
#elif defined(_MSC_VER)
#pragma warning(push)
#pragma warning(disable : 4996)
#endif
    const char* v = std::getenv(name);
#if defined(__clang__)
#pragma clang diagnostic pop
#elif defined(_MSC_VER)
#pragma warning(pop)
#endif
    return v ? env_flag_value(v) : unset;
}

}  // namespace universal
