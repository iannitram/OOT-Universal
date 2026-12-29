/* Strict C11 truth-table regression probe for issue #159 wait_gpu_policy.h. */
#include "wait_gpu_policy.h"

#include <stdio.h>
#include <stdlib.h>

static int check_eq(const char *label, uint32_t got, uint32_t want) {
    if (got != want) {
        fprintf(stderr, "FAIL %s: got=%u want=%u\n", label, got, want);
        return 1;
    }
    return 0;
}

int main(void) {
    int fail = 0;

    /* RADV integrated defaults to 0. */
    fail |= check_eq(
        "radv_igpu_default",
        relink_resolve_wait_gpu_frames(
            RELINK_VK_DRIVER_ID_MESA_RADV, RELINK_VK_DEVICE_TYPE_INTEGRATED_GPU, 2u, NULL),
        0u);

    /* AMD proprietary integrated defaults to 0. */
    fail |= check_eq(
        "amd_prop_igpu_default",
        relink_resolve_wait_gpu_frames(
            RELINK_VK_DRIVER_ID_AMD_PROPRIETARY, RELINK_VK_DEVICE_TYPE_INTEGRATED_GPU, 2u, NULL),
        0u);

    /* Discrete RADV keeps default_frames_ahead. */
    fail |= check_eq(
        "radv_dgpu_default",
        relink_resolve_wait_gpu_frames(
            RELINK_VK_DRIVER_ID_MESA_RADV, RELINK_VK_DEVICE_TYPE_DISCRETE_GPU, 2u, NULL),
        2u);

    /* Non-RADV integrated keeps default_frames_ahead. */
    fail |= check_eq(
        "other_igpu_default",
        relink_resolve_wait_gpu_frames(
            RELINK_VK_DRIVER_ID_AMD_OPEN_SOURCE, RELINK_VK_DEVICE_TYPE_INTEGRATED_GPU, 2u, NULL),
        2u);

    /* Explicit valid env override always wins (0..=8). */
    fail |= check_eq(
        "env_override_radv_igpu_3",
        relink_resolve_wait_gpu_frames(
            RELINK_VK_DRIVER_ID_MESA_RADV, RELINK_VK_DEVICE_TYPE_INTEGRATED_GPU, 2u, "3"),
        3u);
    fail |= check_eq(
        "env_override_dgpu_0",
        relink_resolve_wait_gpu_frames(
            RELINK_VK_DRIVER_ID_MESA_RADV, RELINK_VK_DEVICE_TYPE_DISCRETE_GPU, 2u, "0"),
        0u);
    fail |= check_eq(
        "env_override_max_8",
        relink_resolve_wait_gpu_frames(
            RELINK_VK_DRIVER_ID_MESA_RADV, RELINK_VK_DEVICE_TYPE_INTEGRATED_GPU, 2u, " 8 "),
        8u);

    /* Invalid overrides fail closed to the policy default. */
    fail |= check_eq(
        "env_invalid_9",
        relink_resolve_wait_gpu_frames(
            RELINK_VK_DRIVER_ID_MESA_RADV, RELINK_VK_DEVICE_TYPE_INTEGRATED_GPU, 2u, "9"),
        0u);
    fail |= check_eq(
        "env_invalid_neg",
        relink_resolve_wait_gpu_frames(
            RELINK_VK_DRIVER_ID_MESA_RADV, RELINK_VK_DEVICE_TYPE_DISCRETE_GPU, 2u, "-1"),
        2u);
    fail |= check_eq(
        "env_invalid_text",
        relink_resolve_wait_gpu_frames(
            RELINK_VK_DRIVER_ID_MESA_RADV, RELINK_VK_DEVICE_TYPE_INTEGRATED_GPU, 2u, "auto"),
        0u);

    if (fail) {
        return EXIT_FAILURE;
    }
    puts("wait_gpu_policy C11 probe OK");
    return EXIT_SUCCESS;
}
