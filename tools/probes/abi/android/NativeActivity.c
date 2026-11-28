#include <android/native_activity.h>
#include <android/log.h>
#include <string.h>

static int get_run_id(ANativeActivity *activity, char *buffer, size_t size) {
    JNIEnv *env = activity->env;
    jclass activity_class = (*env)->GetObjectClass(env, activity->clazz);
    if (activity_class == NULL || (*env)->ExceptionCheck(env)) goto failed;
    jmethodID get_intent = (*env)->GetMethodID(
        env, activity_class, "getIntent", "()Landroid/content/Intent;");
    if (get_intent == NULL || (*env)->ExceptionCheck(env)) goto failed;
    jobject intent = (*env)->CallObjectMethod(env, activity->clazz, get_intent);
    if (intent == NULL || (*env)->ExceptionCheck(env)) goto failed;
    jclass intent_class = (*env)->GetObjectClass(env, intent);
    if (intent_class == NULL || (*env)->ExceptionCheck(env)) goto failed;
    jmethodID get_string_extra = (*env)->GetMethodID(
        env, intent_class, "getStringExtra", "(Ljava/lang/String;)Ljava/lang/String;");
    if (get_string_extra == NULL || (*env)->ExceptionCheck(env)) goto failed;
    jstring key = (*env)->NewStringUTF(env, "oot_abi_run_id");
    if (key == NULL || (*env)->ExceptionCheck(env)) goto failed;
    jstring value = (jstring)(*env)->CallObjectMethod(env, intent, get_string_extra, key);
    if ((*env)->ExceptionCheck(env) || value == NULL) {
        goto failed;
    }
    const char *utf8 = (*env)->GetStringUTFChars(env, value, NULL);
    if (utf8 == NULL || (*env)->ExceptionCheck(env)) goto failed;
    int valid = strlen(utf8) == 32;
    for (size_t index = 0; valid && index < 32; ++index) {
        char character = utf8[index];
        valid = (character >= '0' && character <= '9') ||
                (character >= 'a' && character <= 'f');
    }
    if (valid && size >= 33) memcpy(buffer, utf8, 33);
    (*env)->ReleaseStringUTFChars(env, value, utf8);
    return valid && size >= 33;

failed:
    if ((*env)->ExceptionCheck(env)) (*env)->ExceptionClear(env);
    return 0;
}

extern int oot_abi_driver_main(void);

__attribute__((visibility("default")))
void ANativeActivity_onCreate(ANativeActivity *activity, void *saved_state,
                              size_t saved_state_size) {
    (void)activity;
    (void)saved_state;
    (void)saved_state_size;
    char run_id[33];
    int has_run_id = get_run_id(activity, run_id, sizeof(run_id));
    int result = oot_abi_driver_main();
    if (has_run_id) {
        __android_log_print(ANDROID_LOG_INFO, "OotAbiProbe",
                            "OOT_ABI_RESULT=%s:%s", run_id,
                            result == 0 ? "PASS" : "FAIL");
    }
}
