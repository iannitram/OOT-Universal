/* Vulkan-header-free C11 policy header for issue #159 (SteamOS / Mesa RADV iGPU WAIT_GPU). */
#ifndef OOT_RELINK_WAIT_GPU_POLICY_H
#define OOT_RELINK_WAIT_GPU_POLICY_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

#define RELINK_VK_DRIVER_ID_AMD_PROPRIETARY 1u
#define RELINK_VK_DRIVER_ID_AMD_OPEN_SOURCE 2u
#define RELINK_VK_DRIVER_ID_MESA_RADV 15u

#define RELINK_VK_DEVICE_TYPE_INTEGRATED_GPU 1u
#define RELINK_VK_DEVICE_TYPE_DISCRETE_GPU 2u

#define RELINK_WAIT_GPU_MIN_FRAMES 0u
#define RELINK_WAIT_GPU_MAX_FRAMES 8u

static inline int relink_is_amd_igpu(uint32_t driver_id, uint32_t device_type) {
    return device_type == RELINK_VK_DEVICE_TYPE_INTEGRATED_GPU &&
           (driver_id == RELINK_VK_DRIVER_ID_MESA_RADV ||
            driver_id == RELINK_VK_DRIVER_ID_AMD_PROPRIETARY);
}

static inline int relink_parse_wait_gpu_env(const char *raw, uint32_t *out_frames) {
    if (raw == NULL || out_frames == NULL) {
        return 0;
    }
    while (*raw == ' ' || *raw == '\t' || *raw == '\r' || *raw == '\n') {
        raw++;
    }
    if (*raw == '\0') {
        return 0;
    }
    uint32_t value = 0;
    while (*raw >= '0' && *raw <= '9') {
        uint32_t digit = (uint32_t)(*raw - '0');
        if (value > RELINK_WAIT_GPU_MAX_FRAMES) {
            return 0;
        }
        value = value * 10u + digit;
        if (value > RELINK_WAIT_GPU_MAX_FRAMES) {
            return 0;
        }
        raw++;
    }
    while (*raw == ' ' || *raw == '\t' || *raw == '\r' || *raw == '\n') {
        raw++;
    }
    if (*raw != '\0') {
        return 0;
    }
    *out_frames = value;
    return 1;
}

static inline uint32_t relink_resolve_wait_gpu_frames(
    uint32_t driver_id,
    uint32_t device_type,
    uint32_t default_frames_ahead,
    const char *env_override
) {
    uint32_t parsed = 0;
    if (env_override != NULL && relink_parse_wait_gpu_env(env_override, &parsed)) {
        return parsed;
    }
    if (relink_is_amd_igpu(driver_id, device_type)) {
        return 0u;
    }
    return default_frames_ahead;
}

#ifdef __cplusplus
}
#endif

#endif /* OOT_RELINK_WAIT_GPU_POLICY_H */
