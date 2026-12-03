#include <android/native_activity.h>
#include <android/log.h>
#include <jni.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

extern int32_t oot_storage_probe(const char *, const char *, const char *);

static int failed(JNIEnv *env) {
    if (!(*env)->ExceptionCheck(env)) return 0;
    (*env)->ExceptionClear(env);
    return 1;
}

static int get_run_id(JNIEnv *env, jobject activity, char out[33]) {
    jclass cls = (*env)->GetObjectClass(env, activity);
    if (failed(env) || cls == NULL) return 0;
    jmethodID get_intent = (*env)->GetMethodID(env, cls, "getIntent", "()Landroid/content/Intent;");
    if (failed(env) || get_intent == NULL) return 0;
    jobject intent = (*env)->CallObjectMethod(env, activity, get_intent);
    if (failed(env) || intent == NULL) return 0;
    jclass intent_cls = (*env)->GetObjectClass(env, intent);
    if (failed(env) || intent_cls == NULL) return 0;
    jmethodID get_string_extra = (*env)->GetMethodID(
        env, intent_cls, "getStringExtra", "(Ljava/lang/String;)Ljava/lang/String;");
    if (failed(env) || get_string_extra == NULL) return 0;
    jstring key = (*env)->NewStringUTF(env, "oot_storage_run_id");
    if (failed(env) || key == NULL) return 0;
    jstring value = (jstring)(*env)->CallObjectMethod(env, intent, get_string_extra, key);
    if (failed(env) || value == NULL) return 0;
    const char *utf = (*env)->GetStringUTFChars(env, value, NULL);
    if (failed(env) || utf == NULL) return 0;
    int valid = strlen(utf) == 32;
    for (int i = 0; valid && i < 32; ++i)
        valid = (utf[i] >= '0' && utf[i] <= '9') || (utf[i] >= 'a' && utf[i] <= 'f');
    if (valid) memcpy(out, utf, 33);
    (*env)->ReleaseStringUTFChars(env, value, utf);
    return valid;
}

static int copy_path(JNIEnv *env, jobject activity, const char *method, char **out) {
    jclass cls = (*env)->GetObjectClass(env, activity);
    if (failed(env) || cls == NULL) return 0;
    jmethodID get_dir = (*env)->GetMethodID(env, cls, method, "()Ljava/io/File;");
    if (failed(env) || get_dir == NULL) return 0;
    jobject file = (*env)->CallObjectMethod(env, activity, get_dir);
    if (failed(env) || file == NULL) return 0;
    jclass file_cls = (*env)->GetObjectClass(env, file);
    if (failed(env) || file_cls == NULL) return 0;
    jmethodID get_absolute_path = (*env)->GetMethodID(
        env, file_cls, "getAbsolutePath", "()Ljava/lang/String;");
    if (failed(env) || get_absolute_path == NULL) return 0;
    jstring path = (jstring)(*env)->CallObjectMethod(env, file, get_absolute_path);
    if (failed(env) || path == NULL) return 0;
    const char *utf = (*env)->GetStringUTFChars(env, path, NULL);
    if (failed(env) || utf == NULL) return 0;
    *out = strdup(utf);
    (*env)->ReleaseStringUTFChars(env, path, utf);
    return *out != NULL;
}

__attribute__((visibility("default")))
void ANativeActivity_onCreate(ANativeActivity *activity, void *state, size_t size) {
    (void)state;
    (void)size;
    JNIEnv *env = activity->env;
    if ((*env)->PushLocalFrame(env, 16) != JNI_OK) {
        if ((*env)->ExceptionCheck(env)) (*env)->ExceptionClear(env);
        return;
    }
    char run_id[33] = {0};
    char *files = NULL;
    char *no_backup = NULL;
    int has_run_id = get_run_id(env, activity->clazz, run_id);
    int ok = has_run_id && copy_path(env, activity->clazz, "getFilesDir", &files);
    if (ok) ok = copy_path(env, activity->clazz, "getNoBackupFilesDir", &no_backup);
    int result = ok ? oot_storage_probe(files, no_backup, run_id) : 1;
    if (has_run_id) {
        __android_log_print(ANDROID_LOG_INFO, "OotStorageProbe",
                            "OOT_STORAGE_RESULT=%s:%s", run_id,
                            result == 0 ? "PASS" : "FAIL");
    }
    free(files);
    free(no_backup);
    (*env)->PopLocalFrame(env, NULL);
}
