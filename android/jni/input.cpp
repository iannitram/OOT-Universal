// SPDX-License-Identifier: MIT
// Written for iannitram/universal-libs (issue #84).
//
// JNI input-device queries for NativeActivity ports: inspect android.view.InputDevice metadata (vendor/product ids,
// sources, keyboard type, virtual flag, and name) and detect attached physical alphabetic hardware keyboards.
//
// Threading & locking rule: call query_input_device and has_hardware_keyboard on android_main's thread (for example on
// APP_CMD_INIT_WINDOW, APP_CMD_CONFIG_CHANGED, or from android_main's frame/poll loop when onInputEvent queues a
// previously unseen device_id, outside onInputEvent and off the input-dispatch ANR timer path). Never hold an input
// mutex across a JNI call.
#include "universal_android_jni.h"

#include <android/configuration.h>
#include <jni.h>

#include <string>
#include <utility>

namespace {

JNIEnv* attach(android_app* app) {
    JNIEnv* env = nullptr;
    if (!app || !app->activity || !app->activity->vm) return nullptr;
    if (app->activity->vm->AttachCurrentThread(&env, nullptr) != JNI_OK) return nullptr;
    return env;
}

bool has_hardware_keyboard_config(android_app* app) {
    if (!app || !app->config) return false;
    return uandroid::is_hardware_keyboard_config(AConfiguration_getKeyboard(app->config),
                                                 AConfiguration_getKeysHidden(app->config));
}

}  // namespace

namespace uandroid {

bool query_input_device(android_app* app, int32_t device_id, InputDeviceInfo& out) {
    out = {};
    JNIEnv* env = attach(app);
    if (!env) return false;
    if (env->PushLocalFrame(32) != JNI_OK) {
        env->ExceptionClear();
        return false;
    }

    // Check between every single JNI call so no call ever executes with a pending Java exception.
    auto ok = [&](const void* p) -> bool {
        if (env->ExceptionCheck()) {
            env->ExceptionClear();
            return false;
        }
        return p != nullptr;
    };
    auto no_exc = [&]() -> bool {
        if (env->ExceptionCheck()) {
            env->ExceptionClear();
            return false;
        }
        return true;
    };

    bool succeeded = false;
    InputDeviceInfo info{};
    info.id = device_id;

    [&] {
        jclass cls = env->FindClass("android/view/InputDevice");
        if (!ok(cls)) return;
        jmethodID get_device = env->GetStaticMethodID(cls, "getDevice", "(I)Landroid/view/InputDevice;");
        if (!ok(get_device)) return;
        jobject dev = env->CallStaticObjectMethod(cls, get_device, static_cast<jint>(device_id));
        if (!ok(dev)) return;

        jmethodID get_vendor = env->GetMethodID(cls, "getVendorId", "()I");
        if (!ok(get_vendor)) return;
        jmethodID get_product = env->GetMethodID(cls, "getProductId", "()I");
        if (!ok(get_product)) return;
        jmethodID get_sources = env->GetMethodID(cls, "getSources", "()I");
        if (!ok(get_sources)) return;
        jmethodID get_kbd_type = env->GetMethodID(cls, "getKeyboardType", "()I");
        if (!ok(get_kbd_type)) return;
        jmethodID get_virtual = env->GetMethodID(cls, "isVirtual", "()Z");
        if (!ok(get_virtual)) return;
        jmethodID get_name = env->GetMethodID(cls, "getName", "()Ljava/lang/String;");
        if (!ok(get_name)) return;

        const jint vendor = env->CallIntMethod(dev, get_vendor);
        if (!no_exc()) return;
        const jint product = env->CallIntMethod(dev, get_product);
        if (!no_exc()) return;
        const jint sources = env->CallIntMethod(dev, get_sources);
        if (!no_exc()) return;
        const jint kbd_type = env->CallIntMethod(dev, get_kbd_type);
        if (!no_exc()) return;
        const jboolean is_virt = env->CallBooleanMethod(dev, get_virtual);
        if (!no_exc()) return;
        auto jname = static_cast<jstring>(env->CallObjectMethod(dev, get_name));
        if (!no_exc()) return;

        if (jname) {
            const char* cs = env->GetStringUTFChars(jname, nullptr);
            if (!ok(cs)) return;
            info.name = cs;
            env->ReleaseStringUTFChars(jname, cs);
            if (!no_exc()) return;
        }

        info.vendor_id = static_cast<int32_t>(vendor);
        info.product_id = static_cast<int32_t>(product);
        info.sources = static_cast<int32_t>(sources);
        info.keyboard_type = static_cast<int32_t>(kbd_type);
        info.is_virtual = (is_virt == JNI_TRUE);
        succeeded = true;
    }();

    if (env->ExceptionCheck()) env->ExceptionClear();
    env->PopLocalFrame(nullptr);
    if (succeeded) out = std::move(info);
    return succeeded;
}

bool has_hardware_keyboard(android_app* app) {
    JNIEnv* env = attach(app);
    if (!env) return has_hardware_keyboard_config(app);
    if (env->PushLocalFrame(32) != JNI_OK) {
        env->ExceptionClear();
        return has_hardware_keyboard_config(app);
    }

    auto ok = [&](const void* p) -> bool {
        if (env->ExceptionCheck()) {
            env->ExceptionClear();
            return false;
        }
        return p != nullptr;
    };
    auto no_exc = [&]() -> bool {
        if (env->ExceptionCheck()) {
            env->ExceptionClear();
            return false;
        }
        return true;
    };

    bool jni_ok = false;
    bool found = false;

    [&] {
        jclass cls = env->FindClass("android/view/InputDevice");
        if (!ok(cls)) return;
        jmethodID get_ids = env->GetStaticMethodID(cls, "getDeviceIds", "()[I");
        if (!ok(get_ids)) return;
        jmethodID get_device = env->GetStaticMethodID(cls, "getDevice", "(I)Landroid/view/InputDevice;");
        if (!ok(get_device)) return;
        jmethodID get_sources = env->GetMethodID(cls, "getSources", "()I");
        if (!ok(get_sources)) return;
        jmethodID get_kbd_type = env->GetMethodID(cls, "getKeyboardType", "()I");
        if (!ok(get_kbd_type)) return;
        jmethodID get_virtual = env->GetMethodID(cls, "isVirtual", "()Z");
        if (!ok(get_virtual)) return;

        auto ids_arr = static_cast<jintArray>(env->CallStaticObjectMethod(cls, get_ids));
        if (!ok(ids_arr)) return;

        const jsize len = env->GetArrayLength(ids_arr);
        if (!no_exc()) return;
        if (len <= 0) {
            jni_ok = true;
            return;
        }

        jint* ids = env->GetIntArrayElements(ids_arr, nullptr);
        if (!ok(ids)) return;

        bool loop_ok = true;
        for (jsize i = 0; i < len && !found; ++i) {
            if (env->PushLocalFrame(16) != JNI_OK) {
                env->ExceptionClear();
                loop_ok = false;
                break;
            }
            [&] {
                jobject dev = env->CallStaticObjectMethod(cls, get_device, ids[i]);
                if (!ok(dev)) return;
                const jint sources = env->CallIntMethod(dev, get_sources);
                if (!no_exc()) return;
                const jint kbd_type = env->CallIntMethod(dev, get_kbd_type);
                if (!no_exc()) return;
                const jboolean is_virt = env->CallBooleanMethod(dev, get_virtual);
                if (!no_exc()) return;
                if (is_hardware_keyboard(static_cast<int32_t>(sources),
                                         static_cast<int32_t>(kbd_type),
                                         is_virt == JNI_TRUE)) {
                    found = true;
                }
            }();
            if (env->ExceptionCheck()) env->ExceptionClear();
            env->PopLocalFrame(nullptr);
        }

        env->ReleaseIntArrayElements(ids_arr, ids, JNI_ABORT);
        if (no_exc()) jni_ok = loop_ok;
    }();

    if (env->ExceptionCheck()) env->ExceptionClear();
    env->PopLocalFrame(nullptr);
    return jni_ok ? found : has_hardware_keyboard_config(app);
}

}  // namespace uandroid
