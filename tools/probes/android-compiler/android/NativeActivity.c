#include <android/asset_manager.h>
#include <android/log.h>
#include <android/native_activity.h>
#include <jni.h>
#include <libtcc.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

#define TAG "OotCompilerProbe"
#define PREFIX "OOT_COMPILER_RESULT="
#define MAX_FIXTURE_BYTES 4096
#define MAX_DIAGNOSTIC_BYTES 1024

typedef struct {
    char bytes[MAX_DIAGNOSTIC_BYTES];
    size_t used;
} Diagnostic;

static void tcc_error(void *opaque, const char *message) {
    Diagnostic *diagnostic = (Diagnostic *)opaque;
    if (diagnostic == NULL || message == NULL || diagnostic->used >= sizeof(diagnostic->bytes) - 1) return;
    size_t available = sizeof(diagnostic->bytes) - diagnostic->used - 1;
    size_t length = strnlen(message, available);
    memcpy(diagnostic->bytes + diagnostic->used, message, length);
    diagnostic->used += length;
    diagnostic->bytes[diagnostic->used] = '\0';
}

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

static int run_compiler(AAssetManager *manager, Diagnostic *diagnostic, int cancel_test) {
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

static int get_run_id(JNIEnv *env, jobject activity, char out[33]) {
    jclass cls = (*env)->GetObjectClass(env, activity);
    if (cls == NULL || (*env)->ExceptionCheck(env)) goto error;
    jmethodID get_intent = (*env)->GetMethodID(env, cls, "getIntent", "()Landroid/content/Intent;");
    if (get_intent == NULL || (*env)->ExceptionCheck(env)) goto error;
    jobject intent = (*env)->CallObjectMethod(env, activity, get_intent);
    if (intent == NULL || (*env)->ExceptionCheck(env)) goto error;
    jclass intent_cls = (*env)->GetObjectClass(env, intent);
    if (intent_cls == NULL || (*env)->ExceptionCheck(env)) goto error;
    jmethodID get_extra = (*env)->GetMethodID(
        env, intent_cls, "getStringExtra", "(Ljava/lang/String;)Ljava/lang/String;");
    if (get_extra == NULL || (*env)->ExceptionCheck(env)) goto error;
    jstring key = (*env)->NewStringUTF(env, "oot_compiler_run_id");
    if (key == NULL || (*env)->ExceptionCheck(env)) goto error;
    jstring value = (jstring)(*env)->CallObjectMethod(env, intent, get_extra, key);
    if (value == NULL || (*env)->ExceptionCheck(env)) goto error;
    const char *utf = (*env)->GetStringUTFChars(env, value, NULL);
    if (utf == NULL || (*env)->ExceptionCheck(env)) goto error;
    int valid = strlen(utf) == 32;
    for (int i = 0; valid && i < 32; ++i)
        valid = (utf[i] >= '0' && utf[i] <= '9') || (utf[i] >= 'a' && utf[i] <= 'f');
    if (valid) memcpy(out, utf, 33);
    (*env)->ReleaseStringUTFChars(env, value, utf);
    return valid;

error:
    if ((*env)->ExceptionCheck(env)) (*env)->ExceptionClear(env);
    return 0;
}

static int is_cancel_test(JNIEnv *env, jobject activity) {
    jclass cls = (*env)->GetObjectClass(env, activity);
    if (cls == NULL || (*env)->ExceptionCheck(env)) goto error;
    jmethodID get_intent = (*env)->GetMethodID(env, cls, "getIntent", "()Landroid/content/Intent;");
    if (get_intent == NULL || (*env)->ExceptionCheck(env)) goto error;
    jobject intent = (*env)->CallObjectMethod(env, activity, get_intent);
    if (intent == NULL || (*env)->ExceptionCheck(env)) goto error;
    jclass intent_cls = (*env)->GetObjectClass(env, intent);
    if (intent_cls == NULL || (*env)->ExceptionCheck(env)) goto error;
    jmethodID get_boolean = (*env)->GetMethodID(env, intent_cls, "getBooleanExtra", "(Ljava/lang/String;Z)Z");
    if (get_boolean == NULL || (*env)->ExceptionCheck(env)) goto error;
    jstring key = (*env)->NewStringUTF(env, "oot_compiler_cancel_test");
    if (key == NULL || (*env)->ExceptionCheck(env)) goto error;
    jboolean result = (*env)->CallBooleanMethod(env, intent, get_boolean, key, JNI_FALSE);
    if ((*env)->ExceptionCheck(env)) goto error;
    return result == JNI_TRUE;

error:
    if ((*env)->ExceptionCheck(env)) (*env)->ExceptionClear(env);
    return 0;
}

__attribute__((visibility("default")))
void ANativeActivity_onCreate(ANativeActivity *activity, void *saved_state, size_t saved_state_size) {
    (void)saved_state;
    (void)saved_state_size;
    JNIEnv *env = activity->env;
    char run_id[33] = {0};
    int valid_id = get_run_id(env, activity->clazz, run_id);
    int cancel_test = is_cancel_test(env, activity->clazz);
    Diagnostic diagnostic = {{0}, 0};
    if (valid_id) __android_log_print(ANDROID_LOG_INFO, TAG, "OOT_COMPILER_STARTED=%s", run_id);
    int status = valid_id ? run_compiler(activity->assetManager, &diagnostic, cancel_test) : 17;
    if (valid_id) {
        __android_log_print(ANDROID_LOG_INFO, TAG, "%s%s:%s", PREFIX, run_id,
                            status == 0 ? "PASS" : "FAIL");
    }
    if (status != 0 && diagnostic.used != 0)
        __android_log_print(ANDROID_LOG_WARN, TAG, "compiler diagnostic: %s", diagnostic.bytes);
    ANativeActivity_finish(activity);
}
