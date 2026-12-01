#include "runtime_api.h"

#include <stddef.h>

#if defined(_WIN32)
#define OOT_SHARED_EXPORT __declspec(dllexport)
#else
#define OOT_SHARED_EXPORT
#endif

#if defined(OOT_RECOMPILED_CALLBACK)
typedef struct {
    uint64_t x[32];
    const OotRuntimeApi *api;
    OotAbiProbe *probe;
    int32_t memory_status;
} CallbackContext;

static int32_t add_context(void *context, int32_t value) {
    CallbackContext *c = context;
    c->x[0] = (uint64_t)value;
#include "add.inc"
    return (int32_t)c->x[0];
}

static void recomp_store64(CallbackContext *c, uint64_t address, uint64_t value) {
    uint8_t bytes[8];
    for (unsigned i = 0; i < sizeof(bytes); ++i) bytes[i] = (uint8_t)(value >> (8 * i));
    c->memory_status = c->api->write(c->probe, address, sizeof(bytes), bytes);
}

static uint64_t recomp_load64(CallbackContext *c, uint64_t address) {
    uint8_t bytes[8];
    c->memory_status = c->api->read(c->probe, address, sizeof(bytes), bytes);
    if (c->memory_status != OOT_ABI_OK) return 0;
    uint64_t value = 0;
    for (unsigned i = 0; i < sizeof(bytes); ++i) value |= (uint64_t)bytes[i] << (8 * i);
    return value;
}

static void store(CallbackContext *c) {
#include "store.inc"
}

static void load(CallbackContext *c) {
#include "load.inc"
}

static int32_t check_generated_memory(CallbackContext *c) {
    const uint8_t expected[] = {0xef, 0xcd, 0xab, 0x89, 0x67, 0x45, 0x23, 0x01};
    uint8_t bytes[sizeof(expected)];
    c->x[0] = UINT64_C(0x0123456789abcdef);
    c->x[1] = 56;
    store(c);
    if (c->memory_status != OOT_ABI_OK) return 20;
    c->x[0] = 0;
    c->x[1] = 57;
    store(c);
    if (c->memory_status != OOT_ABI_INVALID) return 21;
    c->x[2] = UINT64_MAX;
    load(c);
    if (c->memory_status != OOT_ABI_INVALID || c->x[2] != 0) return 22;
    if (c->api->read(c->probe, 56, sizeof(bytes), bytes) != OOT_ABI_OK) return 23;
    for (unsigned i = 0; i < sizeof(bytes); ++i) {
        if (bytes[i] != expected[i]) return 24;
    }
    c->x[1] = 56;
    load(c);
    if (c->memory_status != OOT_ABI_OK || c->x[2] != UINT64_C(0x0123456789abcdef)) return 25;
    return OOT_SHARED_OK;
}
#else
typedef int32_t CallbackContext;

static int32_t add_context(void *context, int32_t value) {
    return value + *(const int32_t *)context;
}
#endif

OOT_SHARED_EXPORT int32_t oot_shared_run(const OotRuntimeApi *api) {
    if (api == NULL || api->version != OOT_RUNTIME_API_VERSION || api->create == NULL ||
        api->call == NULL || api->read == NULL || api->write == NULL || api->shutdown == NULL) {
        return OOT_SHARED_INVALID;
    }

    OotAbiProbe *probe = NULL;
#if defined(OOT_RECOMPILED_CALLBACK)
    CallbackContext context = {0};
#else
    CallbackContext context = 7;
#endif
    int32_t result = 0;
    uint8_t initial[2] = { 0xff, 0xff };
    const uint8_t written[2] = { 0xaa, 0xbb };
    uint8_t readback[2] = { 0, 0 };
    int32_t scenario_status = OOT_SHARED_OK;

    if (api->create(NULL, &context, &probe) != OOT_ABI_INVALID || probe != NULL) {
        if (probe != NULL) (void)api->shutdown(&probe);
        return 10;
    }
    if (api->create(add_context, &context, &probe) != OOT_ABI_OK || probe == NULL) {
        if (probe != NULL) (void)api->shutdown(&probe);
        return 11;
    }
    if (api->call(probe, 35, &result) != OOT_ABI_OK || result != 42) scenario_status = 12;
    else if (api->read(probe, 62, 2, initial) != OOT_ABI_OK || initial[0] != 0 || initial[1] != 0) scenario_status = 13;
    else if (api->write(probe, 62, 2, written) != OOT_ABI_OK) scenario_status = 14;
    else if (api->write(probe, 63, 2, written) != OOT_ABI_INVALID) scenario_status = 15;
    else if (api->read(probe, 62, 2, readback) != OOT_ABI_OK ||
             readback[0] != written[0] || readback[1] != written[1]) scenario_status = 16;
    else if (api->write(probe, UINT64_MAX, 1, written) != OOT_ABI_INVALID) scenario_status = 17;

#if defined(OOT_RECOMPILED_CALLBACK)
    if (scenario_status == OOT_SHARED_OK) {
        context.api = api;
        context.probe = probe;
        scenario_status = check_generated_memory(&context);
    }
#endif
    if (api->shutdown(&probe) != OOT_ABI_OK || probe != NULL) return 18;
    if (api->shutdown(&probe) != OOT_ABI_INVALID || probe != NULL) return 19;
    return scenario_status;
}
