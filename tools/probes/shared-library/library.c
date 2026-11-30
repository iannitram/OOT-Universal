#include <stdint.h>

#if defined(_WIN32)
#define OOT_LIBRARY_EXPORT __declspec(dllexport)
#else
#define OOT_LIBRARY_EXPORT
#endif

OOT_LIBRARY_EXPORT int32_t oot_shared_transform(int32_t value) {
    return value ^ INT32_C(0x13579bdf);
}

OOT_LIBRARY_EXPORT uint32_t oot_shared_version(void) {
    return UINT32_C(1);
}
