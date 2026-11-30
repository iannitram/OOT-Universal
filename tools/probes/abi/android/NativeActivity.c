#include <android/native_activity.h>
#include <android/log.h>
#include <string.h>

enum { RUN_ID_LENGTH = 32 };

static int get_run_id(ANativeActivity *activity, char run_id[RUN_ID_LENGTH + 1]) {
    JNIEnv *env = activity->env;
    if ((*env)->PushLocalFrame(env, 5) != JNI_OK) {
        if ((*env)->ExceptionCheck(env)) (*env)->ExceptionClear(env);
        return 0;
    }
    int valid = 0;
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
    if (utf8 == NULL) goto failed;
    valid = strlen(utf8) == RUN_ID_LENGTH;
    for (size_t index = 0; valid && index < RUN_ID_LENGTH; ++index) {
        char character = utf8[index];
        valid = (character >= '0' && character <= '9') ||
                (character >= 'a' && character <= 'f');
    }
    if (valid) memcpy(run_id, utf8, RUN_ID_LENGTH + 1);
    (*env)->ReleaseStringUTFChars(env, value, utf8);

failed:
    if ((*env)->ExceptionCheck(env)) (*env)->ExceptionClear(env);
    (*env)->PopLocalFrame(env, NULL);
    return valid;
}

extern int oot_abi_driver_main(void);

__attribute__((visibility("default")))
void ANativeActivity_onCreate(ANativeActivity *activity, void *saved_state,
                              size_t saved_state_size) {
    (void)saved_state;
    (void)saved_state_size;
    char run_id[RUN_ID_LENGTH + 1];
    int has_run_id = get_run_id(activity, run_id);
    int result = oot_abi_driver_main();
    if (has_run_id) {
        __android_log_print(ANDROID_LOG_INFO, "OotAbiProbe",
                            "OOT_ABI_RESULT=%s:%s", run_id,
                            result == 0 ? "PASS" : "FAIL");
    }
}
