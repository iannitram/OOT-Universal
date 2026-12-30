// SPDX-License-Identifier: MIT
// iannitram/universal-libs templates/android/jni/picker.cpp. From iannitram/ACNH-Universal runtime/src/platform_android_wrapper.cpp L1110-1176 and L1244-1290 at b7cc8f74405e32454a227ebd36d80239091b688a
// (MIT, Copyright (c) 2026 BelmanteGu; Copyright (c) 2026 ACNHRecomp contributors), cut down to the folder pick and
// "open folder", with the runtime's calls made port hooks.
//
// The native side of templates/android/java/Picker.java. NativeActivity gets no activity results, so each request's
// answer comes back through a file of its own in the app's own folder, pick/<this process>-<request>.txt. One folder
// request can be pending: a newer one replaces it. What an answer nobody waits for any more leaves (a replaced
// request's, or one from a process Android ended while its picker was up) is deleted before the next request.
#include "universal_android_jni.h"

#include <dirent.h>
#include <jni.h>
#include <sys/stat.h>
#include <time.h>
#include <unistd.h>

#include <cstdarg>
#include <cstdio>
#include <cstring>
#include <mutex>
#include <string>

namespace {

void logf(const char* fmt, ...) {
    char line[512];
    va_list ap;
    va_start(ap, fmt);
    std::vsnprintf(line, sizeof line, fmt, ap);
    va_end(ap);
    uandroid_log(line);
}

uint64_t monotonic_ns() {
    timespec ts{};
    clock_gettime(CLOCK_MONOTONIC, &ts);
    return uint64_t(ts.tv_sec) * 1'000'000'000u + uint64_t(ts.tv_nsec);
}

struct PickRequest {
    uint32_t id = 0;  // 0: none
    bool failed = false;  // its picker did not start: an empty answer, so the caller does not wait forever
    uint64_t next_look = 0;
    std::string base;  // its files: this and .txt (the answer), .fail (the answer could not be written)
};
std::mutex g_pick_lock;
PickRequest g_pick;

std::string pick_dir(android_app* app) {
    return std::string(app && app->activity && app->activity->internalDataPath ? app->activity->internalDataPath : "") +
           "/pick";
}

// With g_pick_lock held: every file in pick/ but the pending request's.
void sweep_picks(const std::string& dir) {
    mkdir(dir.c_str(), 0700);
    DIR* d = opendir(dir.c_str());
    if (!d) return;
    while (dirent* e = readdir(d)) {
        if (!std::strcmp(e->d_name, ".") || !std::strcmp(e->d_name, "..") || e->d_type == DT_DIR) continue;
        const std::string path = dir + "/" + e->d_name;
        const bool pending = g_pick.id && path.rfind(g_pick.base + ".", 0) == 0;
        if (!pending) std::remove(path.c_str());
    }
    closedir(d);
}

// Starts Picker with the string extra `key` = `value`.
bool start_picker(android_app* app, const char* key, const std::string& value) {
    JNIEnv* env = nullptr;
    if (!app || !app->activity || !app->activity->vm || !app->activity->clazz) return false;
    if (app->activity->vm->AttachCurrentThread(&env, nullptr) != JNI_OK || !env) return false;
    if (env->PushLocalFrame(16) != JNI_OK) return env->ExceptionClear(), false;
    bool ok = false;
    [&] {
        auto check = [&](const void* p) {
            if (env->ExceptionCheck()) return env->ExceptionClear(), false;
            return p != nullptr;
        };
        jobject act = app->activity->clazz;
        jclass actc = env->GetObjectClass(act);
        if (!check(actc)) return;
        jclass ic = env->FindClass("android/content/Intent");
        if (!check(ic)) return;
        jmethodID ctor = env->GetMethodID(ic, "<init>", "()V");
        if (!check(ctor)) return;
        jobject intent = env->NewObject(ic, ctor);
        if (!check(intent)) return;
        jmethodID get_pkg = env->GetMethodID(actc, "getPackageName", "()Ljava/lang/String;");
        if (!check(get_pkg)) return;
        jobject pkg = env->CallObjectMethod(act, get_pkg);
        if (!check(pkg)) return;
        jmethodID set_cls = env->GetMethodID(
            ic, "setClassName", "(Ljava/lang/String;Ljava/lang/String;)Landroid/content/Intent;");
        if (!check(set_cls)) return;
        jstring picker_cls = env->NewStringUTF("io.github.iannitram.oot_universal.Picker");
        if (!check(picker_cls)) return;
        env->CallObjectMethod(intent, set_cls, pkg, picker_cls);
        if (env->ExceptionCheck()) return;
        jmethodID put = env->GetMethodID(ic, "putExtra", "(Ljava/lang/String;Ljava/lang/String;)Landroid/content/Intent;");
        if (!check(put)) return;
        jstring k_str = env->NewStringUTF(key);
        if (!check(k_str)) return;
        jstring v_str = env->NewStringUTF(value.c_str());
        if (!check(v_str)) return;
        env->CallObjectMethod(intent, put, k_str, v_str);
        if (env->ExceptionCheck()) return;
        jmethodID start_act = env->GetMethodID(actc, "startActivity", "(Landroid/content/Intent;)V");
        if (!check(start_act)) return;
        env->CallVoidMethod(act, start_act, intent);
        ok = !env->ExceptionCheck();
    }();
    if (env->ExceptionCheck()) env->ExceptionClear();
    env->PopLocalFrame(nullptr);
    if (!ok) logf("android: the folder picker did not start");
    return ok;
}

}  // namespace

namespace uandroid {

uint32_t pick_folder(android_app* app) {
    static const std::string process = std::to_string(getpid()) + "-" + std::to_string(monotonic_ns());
    static uint32_t last = 0;
    std::lock_guard<std::mutex> lk(g_pick_lock);
    const std::string dir = pick_dir(app);
    g_pick = {};
    g_pick.id = ++last;
    g_pick.base = dir + "/" + process + "-" + std::to_string(g_pick.id);
    sweep_picks(dir);
    g_pick.failed = !start_picker(app, "out", g_pick.base + ".txt");
    return g_pick.id;
}

void open_folder(android_app* app, const std::string& path) { start_picker(app, "open", path); }

bool pick_result(uint32_t id, std::string& path) {
    path.clear();
    std::lock_guard<std::mutex> lk(g_pick_lock);
    if (!id || g_pick.id != id) return true;  // another request replaced it
    if (!g_pick.failed) {
        // Callers ask every frame: the file is looked for 10 times a second.
        const uint64_t now = monotonic_ns();
        if (now < g_pick.next_look) return false;
        g_pick.next_look = now + 90'000'000;
        if (FILE* f = std::fopen((g_pick.base + ".txt").c_str(), "r")) {
            char buf[4096];
            size_t n = std::fread(buf, 1, sizeof buf, f);
            std::fclose(f);
            std::remove((g_pick.base + ".txt").c_str());
            path.assign(buf, n);
        } else if (access((g_pick.base + ".fail").c_str(), F_OK) == 0) {  // Picker could not write it (Picker.write)
            std::remove((g_pick.base + ".fail").c_str());
            logf("android: the folder picker could not write its answer");
            // A folder's answer is a path, so a failed one is an empty one, as a cancelled one is.
        } else {
            return false;
        }
        while (!path.empty() && (path.back() == '\n' || path.back() == '\r')) path.pop_back();
    }
    g_pick = {};
    return true;
}

}  // namespace uandroid
