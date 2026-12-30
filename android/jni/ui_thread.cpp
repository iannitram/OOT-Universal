// SPDX-License-Identifier: MIT
// iannitram/universal-libs templates/android/jni/ui_thread.cpp. From iannitram/ACNH-Universal runtime/src/platform_android_wrapper.cpp L1469-1658 and L1793-1802 at b7cc8f74405e32454a227ebd36d80239091b688a
// (MIT, Copyright (c) 2026 BelmanteGu; Copyright (c) 2026 ACNHRecomp contributors), with the runtime's calls made port
// hooks (universal_android_jni.h) and the comments made game-neutral.
//
// What only Android's UI thread may do for a NativeActivity port: immersive mode, the orientation rule and the
// on-screen keyboard. android_main runs on another thread, so this file's ANativeActivity_onCreate (on the UI thread)
// registers a pipe with the UI thread's looper; a byte written to it runs the request there.
//
// This file defines ANativeActivity_onCreate itself and then calls the NDK glue's, so the glue must be built with its
// entry point renamed (templates/android/jni/README.md):
//   set_source_files_properties(${GLUE}/android_native_app_glue.c PROPERTIES
//       COMPILE_DEFINITIONS "ANativeActivity_onCreate=glue_ANativeActivity_onCreate")
#include "universal_android_jni.h"

#include <android/configuration.h>
#include <android/keycodes.h>
#include <android/looper.h>
#include <fcntl.h>
#include <jni.h>
#include <unistd.h>

#include <cstdarg>
#include <cstdio>
#include <string>

extern "C" void glue_ANativeActivity_onCreate(ANativeActivity* activity, void* saved, size_t size);

namespace {

void logf(const char* fmt, ...) {
    char line[512];
    va_list ap;
    va_start(ap, fmt);
    std::vsnprintf(line, sizeof line, fmt, ap);
    va_end(ap);
    uandroid_log(line);
}

ANativeActivity* g_activity = nullptr;  // the newest activity; the UI thread's
int g_ui_pipe[2] = {-1, -1};
int g_orientation_asked = -1;  // the orientation asked of g_activity; a new activity starts from its manifest's
enum : char { kUiBars = 1, kUiKeyboardShow = 2, kUiKeyboardHide = 3 };  // the bytes of the UI thread's pipe

// ---- immersive mode: the status and navigation bars hidden (a swipe from an edge shows them for a moment) ---------
void hide_system_bars(JNIEnv* env, jobject activity) {
    jclass act = env->GetObjectClass(activity);
    jobject window = env->CallObjectMethod(activity, env->GetMethodID(act, "getWindow", "()Landroid/view/Window;"));
    if (env->ExceptionCheck() || !window) {
        env->ExceptionClear();
        return;
    }
    jclass winc = env->GetObjectClass(window);
    jmethodID get_ctl = env->GetMethodID(winc, "getInsetsController", "()Landroid/view/WindowInsetsController;");
    if (env->ExceptionCheck()) env->ExceptionClear();
    jobject ctl = get_ctl ? env->CallObjectMethod(window, get_ctl) : nullptr;
    if (env->ExceptionCheck()) env->ExceptionClear(), ctl = nullptr;
    if (ctl) {  // Android 11+
        jclass cc = env->GetObjectClass(ctl);
        jclass types = env->FindClass("android/view/WindowInsets$Type");
        jint bars = env->CallStaticIntMethod(types, env->GetStaticMethodID(types, "systemBars", "()I"));
        env->CallVoidMethod(ctl, env->GetMethodID(cc, "setSystemBarsBehavior", "(I)V"), 2);  // show transient by swipe
        env->CallVoidMethod(ctl, env->GetMethodID(cc, "hide", "(I)V"), bars);
    } else {  // Android 10: immersive sticky | hide navigation | fullscreen | layout stable/hide navigation/fullscreen
        jobject decor = env->CallObjectMethod(window, env->GetMethodID(winc, "getDecorView", "()Landroid/view/View;"));
        if (decor)
            env->CallVoidMethod(decor, env->GetMethodID(env->GetObjectClass(decor), "setSystemUiVisibility", "(I)V"), 0x1706);
    }
    if (env->ExceptionCheck()) env->ExceptionClear();
}

// ---- the on-screen keyboard for the port's text fields (templates/android/java/TextInput.java) -------------------
// NativeActivity's own view is no text editor and never has the focus, so some keyboards never come up for it, and
// nothing typed reaches the field. A TextInput view, added to the activity on the UI thread the first time a field is
// edited, takes the focus and the keyboard while one is; what is typed comes back through its native methods
// (registered here: the library is NativeActivity's, not loaded by TextInput's class loader), on the UI thread.
jobject g_text_view = nullptr;  // UI thread only: a global reference, dropped with its activity
jmethodID g_text_show = nullptr, g_text_hide = nullptr;

void JNICALL text_typed(JNIEnv* env, jclass, jbyteArray utf8) {
    const jsize n = utf8 ? env->GetArrayLength(utf8) : 0;
    if (n <= 0) return;
    std::string s(size_t(n), '\0');
    env->GetByteArrayRegion(utf8, 0, n, reinterpret_cast<jbyte*>(&s[0]));
    uandroid_text_typed(s.c_str());
}

void JNICALL text_key(JNIEnv*, jclass, jint code) {
    switch (code) {
        case AKEYCODE_DEL:
        case AKEYCODE_FORWARD_DEL:
        case AKEYCODE_ENTER: uandroid_text_key(code); break;
        default: break;
    }
}

// The activity's TextInput, made on first use; null when it cannot be (logged once).
jobject text_view(JNIEnv* env, jobject activity) {
    static bool failed = false;
    if (g_text_view || failed) return g_text_view;
    if (env->PushLocalFrame(16) != JNI_OK) return env->ExceptionClear(), nullptr;
    // Each step stops at a Java exception (a JNI call with one pending is not allowed).
    auto ok = [&](const void* p) {
        if (env->ExceptionCheck()) return env->ExceptionClear(), false;
        return p != nullptr;
    };
    jobject view = nullptr;
    jclass actc = env->GetObjectClass(activity);
    // The app's own classes come from the activity's class loader: FindClass on this thread sees the system's only.
    jmethodID get_loader = env->GetMethodID(actc, "getClassLoader", "()Ljava/lang/ClassLoader;");
    jobject loader = ok(get_loader) ? env->CallObjectMethod(activity, get_loader) : nullptr;
    jclass loaderc = ok(loader) ? env->FindClass("java/lang/ClassLoader") : nullptr;
    jmethodID load = ok(loaderc) ? env->GetMethodID(loaderc, "loadClass", "(Ljava/lang/String;)Ljava/lang/Class;") : nullptr;
    jstring name = ok(load) ? env->NewStringUTF("io.github.iannitram.oot_universal.TextInput") : nullptr;
    auto cls = static_cast<jclass>(ok(name) ? env->CallObjectMethod(loader, load, name) : nullptr);
    if (ok(cls)) {
        static const JNINativeMethod methods[] = {
            {"nativeText", "([B)V", reinterpret_cast<void*>(text_typed)},
            {"nativeKey", "(I)V", reinterpret_cast<void*>(text_key)},
        };
        const bool registered = env->RegisterNatives(cls, methods, 2) == JNI_OK;
        jmethodID ctor = ok(registered ? cls : nullptr) ? env->GetMethodID(cls, "<init>", "(Landroid/content/Context;)V") : nullptr;
        g_text_show = ok(ctor) ? env->GetMethodID(cls, "show", "()V") : nullptr;
        g_text_hide = ok(g_text_show) ? env->GetMethodID(cls, "hide", "()V") : nullptr;
        jobject v = ok(g_text_hide) ? env->NewObject(cls, ctor, activity) : nullptr;
        // 1 x 1 pixel in the corner, over NativeActivity's view (it draws nothing).
        jclass lpc = ok(v) ? env->FindClass("android/view/ViewGroup$LayoutParams") : nullptr;
        jmethodID lpi = ok(lpc) ? env->GetMethodID(lpc, "<init>", "(II)V") : nullptr;
        jobject lp = ok(lpi) ? env->NewObject(lpc, lpi, jint(1), jint(1)) : nullptr;
        jmethodID add = ok(lp) ? env->GetMethodID(actc, "addContentView",
                                                  "(Landroid/view/View;Landroid/view/ViewGroup$LayoutParams;)V")
                               : nullptr;
        if (ok(add)) {
            env->CallVoidMethod(activity, add, v, lp);
            if (ok(v)) view = env->NewGlobalRef(v);
        }
    }
    env->PopLocalFrame(nullptr);
    if (!view) {
        failed = true;
        logf("android: no TextInput view; text fields get no on-screen keyboard");
        return nullptr;
    }
    g_text_view = view;
    return view;
}

void soft_keyboard(JNIEnv* env, jobject activity, bool show) {
    jobject v = show ? text_view(env, activity) : g_text_view;
    if (!v) return;
    env->CallVoidMethod(v, show ? g_text_show : g_text_hide);
    if (env->ExceptionCheck()) env->ExceptionClear();
    logf("android: on-screen keyboard %s", show ? "asked for" : "put away");
}

// ---- orientation: large screens turn freely, small ones stay landscape -------------------------------------------
// A large screen (the smallest side 600 dp or more: a foldable's inner screen, a tablet) may hold the game upright, so
// the picture follows the device's shape (6:5 foldable, 3:2 small tablet, 16:9, 16:10) instead of being letterboxed
// into landscape; the renderer must take any window shape (universal-core's aspect rules). A smaller screen (a phone,
// a foldable's cover screen) stays in landscape, where a portrait picture would be a sliver: the manifest's
// sensorLandscape is for those. Asked again with each new window, as folding goes back under 600 dp. The rule is
// universal-android's orientation_for (13 FULL_USER, 6 SENSOR_LANDSCAPE, LARGE_SCREEN_MIN_DP 600): keep the two equal.
void apply_orientation(ANativeActivity* activity) {
    JNIEnv* env = activity->env;
    // The activity's own configuration (Java's, current at once; the glue's copy is refreshed only on its event).
    int32_t sw = -1;
    jclass ac = env->GetObjectClass(activity->clazz);
    jmethodID get_res = env->GetMethodID(ac, "getResources", "()Landroid/content/res/Resources;");
    jobject res = get_res ? env->CallObjectMethod(activity->clazz, get_res) : nullptr;
    if (res) {
        jclass rc = env->GetObjectClass(res);
        jmethodID get_cfg = env->GetMethodID(rc, "getConfiguration", "()Landroid/content/res/Configuration;");
        jobject cfg = get_cfg ? env->CallObjectMethod(res, get_cfg) : nullptr;
        if (cfg) {
            jclass cc = env->GetObjectClass(cfg);
            jfieldID f = env->GetFieldID(cc, "smallestScreenWidthDp", "I");
            if (f) sw = env->GetIntField(cfg, f);
            env->DeleteLocalRef(cc);
            env->DeleteLocalRef(cfg);
        }
        env->DeleteLocalRef(rc);
        env->DeleteLocalRef(res);
    }
    if (env->ExceptionCheck()) env->ExceptionClear();
    if (sw <= 0) {  // the native configuration, from the activity's assets
        if (AConfiguration* cfg = AConfiguration_new()) {
            AConfiguration_fromAssetManager(cfg, activity->assetManager);
            sw = AConfiguration_getSmallestScreenWidthDp(cfg);
            AConfiguration_delete(cfg);
        }
    }
    const int want = sw >= 600 ? 13 : 6;  // ActivityInfo SCREEN_ORIENTATION_FULL_USER, else SENSOR_LANDSCAPE
    if (want != g_orientation_asked) {
        jmethodID m = env->GetMethodID(ac, "setRequestedOrientation", "(I)V");
        if (m) env->CallVoidMethod(activity->clazz, m, want);
        if (env->ExceptionCheck()) env->ExceptionClear();
        g_orientation_asked = want;
        logf("android: smallest side %d dp: orientation %s", sw, want == 13 ? "any (large screen)" : "landscape");
    }
    env->DeleteLocalRef(ac);
}

int on_ui_request(int fd, int, void*) {
    char buf[16];
    ssize_t n;
    bool bars = false;
    char keyboard = 0;  // the last keyboard request read: show or hide
    while ((n = read(fd, buf, sizeof buf)) > 0)
        for (ssize_t i = 0; i < n; i++) {
            if (buf[i] == kUiKeyboardShow || buf[i] == kUiKeyboardHide) keyboard = buf[i];
            else bars = true;
        }
    if (!g_activity) return 1;
    if (keyboard) soft_keyboard(g_activity->env, g_activity->clazz, keyboard == kUiKeyboardShow);
    // The keyboard can bring the navigation bar up with it: hidden again once it has gone.
    if (bars || keyboard == kUiKeyboardHide) hide_system_bars(g_activity->env, g_activity->clazz);
    if (bars) apply_orientation(g_activity);
    return 1;  // keep the pipe registered
}

void ui_thread_request(char what) {
    if (g_ui_pipe[1] >= 0) (void)write(g_ui_pipe[1], &what, 1);
}

}  // namespace

namespace uandroid {
void request_system_bars() { ui_thread_request(kUiBars); }
void request_keyboard(bool show) { ui_thread_request(show ? kUiKeyboardShow : kUiKeyboardHide); }
}  // namespace uandroid

// NativeActivity's entry point, on the UI thread: the pipe first (once per process), then the NDK glue, which starts
// android_main on its own thread.
extern "C" JNIEXPORT void ANativeActivity_onCreate(ANativeActivity* activity, void* saved, size_t size) {
    g_activity = activity;
    g_orientation_asked = -1;  // asked again of this activity, which starts in the manifest's orientation
    if (g_text_view) {  // the last activity's: a new one gets its own when a field is edited
        activity->env->DeleteGlobalRef(g_text_view);
        g_text_view = nullptr;
    }
    if (g_ui_pipe[0] < 0 && pipe2(g_ui_pipe, O_NONBLOCK | O_CLOEXEC) == 0)
        ALooper_addFd(ALooper_forThread(), g_ui_pipe[0], ALOOPER_POLL_CALLBACK, ALOOPER_EVENT_INPUT, on_ui_request, nullptr);
    glue_ANativeActivity_onCreate(activity, saved, size);
}
