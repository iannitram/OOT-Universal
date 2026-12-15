/* NativeActivity harness for the bounded Android TinyCC in-memory compiler probe. */
#include <android/asset_manager.h>
#include <android/log.h>
#include <android/native_activity.h>
#include <jni.h>
#include <libtcc.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>
#include <sys/system_properties.h>
#include <unistd.h>

/* Logcat tag shared by the native activity and the host ADB verifier. */
#define TAG "OotCompilerProbe"
/* Nonce-bound entry marker emitted when ANativeActivity_onCreate starts. */
#define STARTED_PREFIX "OOT_COMPILER_STARTED="
/* Nonce-bound pre-call marker emitted right before invoking relocated code. */
#define INVOKING_PREFIX "OOT_COMPILER_INVOKING="
/* Nonce-bound completion marker emitted after normal fixture execution returns. */
#define PREFIX "OOT_COMPILER_RESULT="
/* Upper bound on authored fixture asset size read into heap memory. */
#define MAX_FIXTURE_BYTES 4096
/* Upper bound on captured TinyCC diagnostic text logged on failure. */
#define MAX_DIAGNOSTIC_BYTES 1024

/* Fixed-capacity buffer collecting TinyCC error callbacks without unbounded growth. */
typedef struct {
    /* NUL-terminated diagnostic message prefix collected from TinyCC callbacks. */
    char bytes[MAX_DIAGNOSTIC_BYTES];
    /* Number of non-NUL bytes currently written in `bytes`. */
    size_t used;
} Diagnostic;

/* Appends a TinyCC diagnostic message into the bounded `Diagnostic` buffer. */
static void tcc_error(void *opaque, const char *message) {
    Diagnostic *diagnostic = (Diagnostic *)opaque;
    if (diagnostic == NULL || message == NULL || diagnostic->used >= sizeof(diagnostic->bytes) - 1) return;
    size_t available = sizeof(diagnostic->bytes) - diagnostic->used - 1;
    size_t length = strnlen(message, available);
    memcpy(diagnostic->bytes + diagnostic->used, message, length);
    diagnostic->used += length;
    diagnostic->bytes[diagnostic->used] = '\0';
}

/* Reads `assets/compiler_fixture.c` into a NUL-terminated buffer after size and embedded-NUL checks. */
static char *read_fixture(AAssetManager *manager) {
    if (manager == NULL) return NULL;
    AAsset *asset = AAssetManager_open(manager, "compiler_fixture.c", AASSET_MODE_BUFFER);
    if (asset == NULL) return NULL;
    off64_t length = AAsset_getLength64(asset);
    if (length <= 0 || length > MAX_FIXTURE_BYTES) {
        AAsset_close(asset);
        return NULL;
    }
    size_t size = (size_t)length;
    char *source = (char *)malloc(size + 1);
    if (source == NULL) {
        AAsset_close(asset);
        return NULL;
    }
    int64_t read = AAsset_read(asset, source, size);
    AAsset_close(asset);
    if (read != (int64_t)size || memchr(source, '\0', size) != NULL) {
        free(source);
        return NULL;
    }
    source[size] = '\0';
    return source;
}

/* Compiles, relocates, emits the pre-call marker, and invokes `oot_compiler_fixture`. */
static int run_compiler(
    AAssetManager *manager,
    Diagnostic *diagnostic,
    int cancel_test,
    const char *run_id
) {
    char *source = read_fixture(manager);
    if (source == NULL) return 10;

    TCCState *state = tcc_new();
    if (state == NULL) {
        free(source);
        return 11;
    }
    tcc_set_error_func(state, diagnostic, tcc_error);

    int result = 12;
    /* The authored fixture has no external runtime dependencies. This keeps
       the probe self-contained instead of searching app storage for libtcc1. */
    if (tcc_set_options(state, "-nostdlib") < 0) goto done;
    if (tcc_set_output_type(state, TCC_OUTPUT_MEMORY) < 0) goto done;
    if (tcc_compile_string(state, source) < 0) goto done;
    if (tcc_relocate(state) < 0) {
        result = 13;
        goto done;
    }

    void *symbol = tcc_get_symbol(state, "oot_compiler_fixture");
    if (symbol == NULL) {
        result = 14;
        goto done;
    }
    int (*fixture)(int) = NULL;
    if (sizeof(fixture) != sizeof(symbol)) {
        result = 15;
        goto done;
    }
    memcpy(&fixture, &symbol, sizeof(fixture));
    /* Emit a distinct nonce-bound pre-invocation marker only after asset load,
       compile, relocation, and symbol lookup succeed, right before jumping into
       the relocated ARM64 function. */
    __android_log_print(ANDROID_LOG_INFO, TAG, "%s%s", INVOKING_PREFIX, run_id);
    if (cancel_test) {
        (void)fixture(99);
        result = 18;
        goto done;
    }
    if (fixture(11) != 40) {
        result = 16;
        goto done;
    }
    result = 0;

done:
    tcc_delete(state);
    free(source);
    return result;
}

/* Extracts and validates the 32-char lowercase hex `oot_compiler_run_id` string extra. */
static int get_run_id(JNIEnv *env, jobject activity, char out[33]) {
    if ((*env)->PushLocalFrame(env, 16) != JNI_OK) goto error;
    jclass cls = (*env)->GetObjectClass(env, activity);
    if (cls == NULL || (*env)->ExceptionCheck(env)) goto pop_error;
    jmethodID get_intent = (*env)->GetMethodID(env, cls, "getIntent", "()Landroid/content/Intent;");
    if (get_intent == NULL || (*env)->ExceptionCheck(env)) goto pop_error;
    jobject intent = (*env)->CallObjectMethod(env, activity, get_intent);
    if (intent == NULL || (*env)->ExceptionCheck(env)) goto pop_error;
    jclass intent_cls = (*env)->GetObjectClass(env, intent);
    if (intent_cls == NULL || (*env)->ExceptionCheck(env)) goto pop_error;
    jmethodID get_extra = (*env)->GetMethodID(
        env, intent_cls, "getStringExtra", "(Ljava/lang/String;)Ljava/lang/String;");
    if (get_extra == NULL || (*env)->ExceptionCheck(env)) goto pop_error;
    jstring key = (*env)->NewStringUTF(env, "oot_compiler_run_id");
    if (key == NULL || (*env)->ExceptionCheck(env)) goto pop_error;
    jstring value = (jstring)(*env)->CallObjectMethod(env, intent, get_extra, key);
    if (value == NULL || (*env)->ExceptionCheck(env)) goto pop_error;
    const char *utf = (*env)->GetStringUTFChars(env, value, NULL);
    if (utf == NULL || (*env)->ExceptionCheck(env)) goto pop_error;
    int valid = strlen(utf) == 32;
    for (int i = 0; valid && i < 32; ++i)
        valid = (utf[i] >= '0' && utf[i] <= '9') || (utf[i] >= 'a' && utf[i] <= 'f');
    if (valid) memcpy(out, utf, 33);
    (*env)->ReleaseStringUTFChars(env, value, utf);
    (*env)->PopLocalFrame(env, NULL);
    return valid;

pop_error:
    if ((*env)->ExceptionCheck(env)) (*env)->ExceptionClear(env);
    (*env)->PopLocalFrame(env, NULL);
    return 0;

error:
    if ((*env)->ExceptionCheck(env)) (*env)->ExceptionClear(env);
    return 0;
}

/* Reads the boolean `oot_compiler_cancel_test` extra selecting nonreturning dwell mode. */
static int is_cancel_test(JNIEnv *env, jobject activity) {
    if ((*env)->PushLocalFrame(env, 16) != JNI_OK) goto error;
    jclass cls = (*env)->GetObjectClass(env, activity);
    if (cls == NULL || (*env)->ExceptionCheck(env)) goto pop_error;
    jmethodID get_intent = (*env)->GetMethodID(env, cls, "getIntent", "()Landroid/content/Intent;");
    if (get_intent == NULL || (*env)->ExceptionCheck(env)) goto pop_error;
    jobject intent = (*env)->CallObjectMethod(env, activity, get_intent);
    if (intent == NULL || (*env)->ExceptionCheck(env)) goto pop_error;
    jclass intent_cls = (*env)->GetObjectClass(env, intent);
    if (intent_cls == NULL || (*env)->ExceptionCheck(env)) goto pop_error;
    jmethodID get_boolean = (*env)->GetMethodID(env, intent_cls, "getBooleanExtra", "(Ljava/lang/String;Z)Z");
    if (get_boolean == NULL || (*env)->ExceptionCheck(env)) goto pop_error;
    jstring key = (*env)->NewStringUTF(env, "oot_compiler_cancel_test");
    if (key == NULL || (*env)->ExceptionCheck(env)) goto pop_error;
    jboolean result = (*env)->CallBooleanMethod(env, intent, get_boolean, key, JNI_FALSE);
    if ((*env)->ExceptionCheck(env)) goto pop_error;
    (*env)->PopLocalFrame(env, NULL);
    return result == JNI_TRUE;

pop_error:
    if ((*env)->ExceptionCheck(env)) (*env)->ExceptionClear(env);
    (*env)->PopLocalFrame(env, NULL);
    return 0;

error:
    if ((*env)->ExceptionCheck(env)) (*env)->ExceptionClear(env);
    return 0;
}

/* Verifies on API 34+ via public `Activity.getLaunchedFromUid()` that nonreturning
 * mode was requested only by root (0), system (1000), ADB shell (2000), or this UID
 * when the launcher shares its identity, backing up the manifest's
 * `android.permission.DUMP` gate; an unshared identity (INVALID_UID) relies on that gate.
 */
static int is_privileged_caller(JNIEnv *env, jobject activity) {
    char sdk_prop[PROP_VALUE_MAX] = {0};
    if (__system_property_get("ro.build.version.sdk", sdk_prop) <= 0) return 0;
    long sdk = strtol(sdk_prop, NULL, 10);
    if (sdk < 34) {
        /* Below API 34 `getLaunchedFromUid` is not a public SDK method; manifest
           `android.permission.DUMP` still blocks unprivileged third-party callers. */
        return 1;
    }
    if ((*env)->PushLocalFrame(env, 8) != JNI_OK) goto error;
    jclass cls = (*env)->GetObjectClass(env, activity);
    if (cls == NULL || (*env)->ExceptionCheck(env)) goto pop_error;
    jmethodID get_uid = (*env)->GetMethodID(env, cls, "getLaunchedFromUid", "()I");
    if (get_uid == NULL || (*env)->ExceptionCheck(env)) goto pop_error;
    jint caller_uid = (*env)->CallIntMethod(env, activity, get_uid);
    if ((*env)->ExceptionCheck(env)) goto pop_error;
    (*env)->PopLocalFrame(env, NULL);
    /* `adb shell am start` does not share its identity, so API 34+ returns
       Process.INVALID_UID (-1) for it; the manifest's DUMP permission gate,
       enforced by the activity manager before launch, is then the guard. */
    if (caller_uid < 0) return 1;
    uid_t uid = (uid_t)caller_uid;
    return uid == 0 || uid == 1000 || uid == 2000 || uid == getuid();

pop_error:
    if ((*env)->ExceptionCheck(env)) (*env)->ExceptionClear(env);
    (*env)->PopLocalFrame(env, NULL);
    return 0;

error:
    if ((*env)->ExceptionCheck(env)) (*env)->ExceptionClear(env);
    return 0;
}

/* NativeActivity entry point running the bounded TinyCC compile/execute check in `:compiler`. */
__attribute__((visibility("default")))
void ANativeActivity_onCreate(ANativeActivity *activity, void *saved_state, size_t saved_state_size) {
    (void)saved_state;
    (void)saved_state_size;
    JNIEnv *env = activity->env;
    char run_id[33] = {0};
    int valid_id = get_run_id(env, activity->clazz, run_id);
    int cancel_test = is_cancel_test(env, activity->clazz);
    Diagnostic diagnostic = {{0}, 0};
    if (valid_id) __android_log_print(ANDROID_LOG_INFO, TAG, "%s%s", STARTED_PREFIX, run_id);
    int status = 17;
    if (valid_id) {
        if (cancel_test && !is_privileged_caller(env, activity->clazz)) {
            status = 19;
        } else {
            status = run_compiler(activity->assetManager, &diagnostic, cancel_test, run_id);
        }
    }
    if (valid_id) {
        __android_log_print(ANDROID_LOG_INFO, TAG, "%s%s:%s", PREFIX, run_id,
                            status == 0 ? "PASS" : "FAIL");
    }
    if (status != 0 && diagnostic.used != 0)
        __android_log_print(ANDROID_LOG_WARN, TAG, "compiler diagnostic: %s", diagnostic.bytes);
    ANativeActivity_finish(activity);
}
