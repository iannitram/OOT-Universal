#include <android/native_activity.h>
#include <android/log.h>
#include <jni.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

extern int32_t oot_storage_probe(const char *, const char *, const char *);
static int copy_path(JNIEnv *env, jobject activity, const char *method, char **out) {
    jclass cls = (*env)->GetObjectClass(env, activity);
    jmethodID mid = cls ? (*env)->GetMethodID(env, cls, method, "()Ljava/io/File;") : NULL;
    jobject file = mid ? (*env)->CallObjectMethod(env, activity, mid) : NULL;
    jclass file_cls = file ? (*env)->GetObjectClass(env, file) : NULL;
    jmethodID abs_mid = file_cls ? (*env)->GetMethodID(env, file_cls, "getAbsolutePath", "()Ljava/lang/String;") : NULL;
    jstring path = abs_mid ? (jstring)(*env)->CallObjectMethod(env, file, abs_mid) : NULL;
    if ((*env)->ExceptionCheck(env) || !path) { (*env)->ExceptionClear(env); return 0; }
    const char *utf = (*env)->GetStringUTFChars(env, path, NULL);
    if (!utf) return 0;
    *out = strdup(utf);
    (*env)->ReleaseStringUTFChars(env, path, utf);
    return *out != NULL;
}
static int get_run_id(JNIEnv *env, jobject activity, char out[33]) {
    jclass cls = (*env)->GetObjectClass(env, activity);
    jmethodID gi = cls ? (*env)->GetMethodID(env, cls, "getIntent", "()Landroid/content/Intent;") : NULL;
    jobject intent = gi ? (*env)->CallObjectMethod(env, activity, gi) : NULL;
    jclass ic = intent ? (*env)->GetObjectClass(env, intent) : NULL;
    jmethodID gs = ic ? (*env)->GetMethodID(env, ic, "getStringExtra", "(Ljava/lang/String;)Ljava/lang/String;") : NULL;
    jstring key = (*env)->NewStringUTF(env, "oot_storage_run_id");
    jstring value = gs ? (jstring)(*env)->CallObjectMethod(env, intent, gs, key) : NULL;
    if ((*env)->ExceptionCheck(env) || !value) { (*env)->ExceptionClear(env); return 0; }
    const char *utf = (*env)->GetStringUTFChars(env, value, NULL);
    if (!utf) return 0;
    int ok = strlen(utf) == 32;
    for (int i = 0; ok && i < 32; ++i) ok = (utf[i] >= '0' && utf[i] <= '9') || (utf[i] >= 'a' && utf[i] <= 'f');
    if (ok) memcpy(out, utf, 33);
    (*env)->ReleaseStringUTFChars(env, value, utf);
    return ok;
}
__attribute__((visibility("default")))
void ANativeActivity_onCreate(ANativeActivity *activity, void *state, size_t size) {
    (void)state; (void)size;
    JNIEnv *env = activity->env;
    char *files = NULL, *no_backup = NULL, run_id[33] = {0};
    int ok = copy_path(env, activity->clazz, "getFilesDir", &files) &&
             copy_path(env, activity->clazz, "getNoBackupFilesDir", &no_backup) &&
             get_run_id(env, activity->clazz, run_id);
    int result = ok ? oot_storage_probe(files, no_backup, run_id) : 1;
    __android_log_print(ANDROID_LOG_INFO, "OotStorageProbe", "OOT_STORAGE_RESULT=%s:%s", run_id,
                        result == 0 ? "PASS" : "FAIL");
    free(files); free(no_backup);
}
