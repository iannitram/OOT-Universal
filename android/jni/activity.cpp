// SPDX-License-Identifier: MIT
// iannitram/universal-libs templates/android/jni/activity.cpp. From iannitram/ACNH-Universal runtime/src/platform_android_wrapper.cpp L1701-1791 and L1804-1816 at b7cc8f74405e32454a227ebd36d80239091b688a
// (MIT, Copyright (c) 2026 BelmanteGu; Copyright (c) 2026 ACNHRecomp contributors), with the runtime's calls made port
// hooks (universal_android_jni.h), the frame rate taken from the port at run time, and the comments made game-neutral.
//
// JNI calls android_main's thread makes on the activity: Game Mode, the window's frame rate, back to the launcher, and
// where the APK's native libraries are.
#include "universal_android_jni.h"

#include <android/api-level.h>
#include <dlfcn.h>
#include <jni.h>

#include <cstdarg>
#include <cstdio>
#include <cstring>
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

JNIEnv* attach(android_app* app) {
    JNIEnv* env = nullptr;
    if (!app || !app->activity || app->activity->vm->AttachCurrentThread(&env, nullptr) != JNI_OK) return nullptr;
    return env;
}

}  // namespace

namespace uandroid {

// Android's Game Mode (API 31+): the mode the player or the system picked for this app in the game dashboard reaches
// the port (uandroid_game_mode), and the app says it is in uninterruptible gameplay (GameState, API 33+), so the
// platform treats it as a game being played. Both through JNI: the game screen is android.app.NativeActivity itself.
void game_mode_sync(android_app* app) {
    if (android_get_device_api_level() < 31) return;
    JNIEnv* env = attach(app);
    if (!env) return;
    // android_main is a long-lived attached native thread: local references otherwise survive every resume.
    if (env->PushLocalFrame(16) != JNI_OK) {
        env->ExceptionClear();
        return;
    }
    [&] {
        jobject act = app->activity->clazz;
        jclass actc = env->GetObjectClass(act);
        if (!actc || env->ExceptionCheck()) return;
        jmethodID service = env->GetMethodID(actc, "getSystemService", "(Ljava/lang/String;)Ljava/lang/Object;");
        if (!service || env->ExceptionCheck()) return;
        jstring name = env->NewStringUTF("game");
        if (!name || env->ExceptionCheck()) return;
        jobject gm = env->CallObjectMethod(act, service, name);
        if (env->ExceptionCheck() || !gm) return;
        jclass gmc = env->GetObjectClass(gm);
        if (!gmc || env->ExceptionCheck()) return;
        jmethodID get_mode = env->GetMethodID(gmc, "getGameMode", "()I");
        if (!get_mode || env->ExceptionCheck()) return;
        jint mode = env->CallIntMethod(gm, get_mode);
        if (env->ExceptionCheck()) return;
        uandroid_game_mode(mode);
        if (android_get_device_api_level() < 33) return;
        jclass gsc = env->FindClass("android/app/GameState");
        if (!gsc || env->ExceptionCheck()) return;
        jfieldID field = env->GetStaticFieldID(gsc, "MODE_GAMEPLAY_UNINTERRUPTIBLE", "I");
        if (!field || env->ExceptionCheck()) return;
        jint uninterruptible = env->GetStaticIntField(gsc, field);
        if (env->ExceptionCheck()) return;
        jmethodID ctor = env->GetMethodID(gsc, "<init>", "(ZI)V");
        if (!ctor || env->ExceptionCheck()) return;
        jobject state = env->NewObject(gsc, ctor, JNI_FALSE, uninterruptible);
        if (!state || env->ExceptionCheck()) return;
        jmethodID set_state = env->GetMethodID(gmc, "setGameState", "(Landroid/app/GameState;)V");
        if (!set_state || env->ExceptionCheck()) return;
        env->CallVoidMethod(gm, set_state, state);
    }();
    if (env->ExceptionCheck()) env->ExceptionClear();
    env->PopLocalFrame(nullptr);
}

// The window's frame rate (API 30+): SurfaceFlinger and the maker's frame pacer learn the game's cadence instead of
// guessing it from the presents. The rate is the port's device-class target at run time (uandroid_frame_rate: 30 on
// phones and foldables, 60 on computers and tablets). Looked up with dlsym so the library still loads on Android 10.
void window_frame_rate(ANativeWindow* w) {
    using SetFrameRate = int32_t (*)(ANativeWindow*, float, int8_t);
    static const SetFrameRate fn = [] {
        void* lib = dlopen("libandroid.so", RTLD_NOW);
        return lib ? reinterpret_cast<SetFrameRate>(dlsym(lib, "ANativeWindow_setFrameRate")) : nullptr;
    }();
    if (!w) return;
    if (!fn) {
        logf("android: window frame rate: ANativeWindow_setFrameRate not found");
        return;
    }
    // Set on every GPU by default; "off", "0" or "false" skip it, an escape for a driver that crashes in it.
    const char* mode = uandroid_window_frame_rate_mode();
    if (!mode) mode = "auto";
    if (!std::strcmp(mode, "off") || !std::strcmp(mode, "0") || !std::strcmp(mode, "false")) {
        logf("android: window frame rate: skipped (%s)", mode);
        return;
    }
    const int fps = uandroid_frame_rate();
    if (fps <= 0) return;
    const int r = fn(w, float(fps), 1 /* ANATIVEWINDOW_FRAME_RATE_COMPATIBILITY_FIXED_SOURCE */);
    logf("android: window frame rate %d fps: %s", fps, r == 0 ? "set" : "refused");
}

// Back to the port's launcher activity (io.github.iannitram.oot_universal.Launcher in io.github.iannitram.oot_universal). The template's own contract: with `why`
// not empty the intent carries it as the "error" string extra, the reason the game cannot start, which the launcher
// shows; with none, the launcher starts as from its icon.
bool open_launcher(android_app* app, const char* why) {
    JNIEnv* env = attach(app);
    if (!env) return false;
    if (env->PushLocalFrame(16) != JNI_OK) return env->ExceptionClear(), false;
    jclass intentc = env->FindClass("android/content/Intent");
    jobject intent = env->NewObject(intentc, env->GetMethodID(intentc, "<init>", "()V"));
    env->CallObjectMethod(intent, env->GetMethodID(intentc, "setClassName",
                                                   "(Ljava/lang/String;Ljava/lang/String;)Landroid/content/Intent;"),
                          env->NewStringUTF("io.github.iannitram.oot_universal"), env->NewStringUTF("io.github.iannitram.oot_universal.Launcher"));
    if (why && *why)
        env->CallObjectMethod(intent, env->GetMethodID(intentc, "putExtra",
                                                       "(Ljava/lang/String;Ljava/lang/String;)Landroid/content/Intent;"),
                              env->NewStringUTF("error"), env->NewStringUTF(why));
    jclass actc = env->GetObjectClass(app->activity->clazz);
    env->CallVoidMethod(app->activity->clazz, env->GetMethodID(actc, "startActivity", "(Landroid/content/Intent;)V"), intent);
    const bool ok = !env->ExceptionCheck();
    if (!ok) env->ExceptionClear();
    env->PopLocalFrame(nullptr);
    if (!ok) logf("android: the launcher activity did not start");
    return ok;
}

std::string native_library_dir(android_app* app) {
    JNIEnv* env = attach(app);
    if (!env) return "";
    jobject act = app->activity->clazz;
    jobject info = env->CallObjectMethod(act, env->GetMethodID(env->GetObjectClass(act), "getApplicationInfo",
                                                               "()Landroid/content/pm/ApplicationInfo;"));
    if (env->ExceptionCheck() || !info) return env->ExceptionClear(), "";
    jfieldID f = env->GetFieldID(env->GetObjectClass(info), "nativeLibraryDir", "Ljava/lang/String;");
    auto js = static_cast<jstring>(env->GetObjectField(info, f));
    std::string out;
    if (const char* cs = js ? env->GetStringUTFChars(js, nullptr) : nullptr) out = cs, env->ReleaseStringUTFChars(js, cs);
    return out;
}

}  // namespace uandroid
