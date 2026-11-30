#include "runtime_api.h"

#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <stdio.h>
#include <stdlib.h>

const OotRuntimeApi *oot_runtime_api(void);

static int fail(const char *message) {
    fprintf(stderr, "shared-library bridge probe: %s (Windows error %lu)\n",
            message, (unsigned long)GetLastError());
    return EXIT_FAILURE;
}

int wmain(int argc, wchar_t **argv) {
    if (argc != 2 || !GetFileAttributesW(argv[1]) ||
        GetFileAttributesW(argv[1]) == INVALID_FILE_ATTRIBUTES ||
        !((argv[1][0] && argv[1][1] == L':') ||
          (argv[1][0] == L'\\' && argv[1][1] == L'\\'))) {
        fwprintf(stderr, L"usage: %ls ABSOLUTE_DLL_PATH\n", argv[0]);
        return EXIT_FAILURE;
    }

    HMODULE library = LoadLibraryExW(argv[1], NULL,
                                     LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR |
                                     LOAD_LIBRARY_SEARCH_SYSTEM32);
    if (library == NULL) return fail("LoadLibraryExW failed");

    FARPROC raw_run = GetProcAddress(library, "oot_shared_run");
    FARPROC raw_version = GetProcAddress(library, "oot_shared_version");
    FARPROC missing = GetProcAddress(library, "oot_shared_symbol_that_does_not_exist");
    if (raw_run == NULL || raw_version == NULL || missing != NULL) {
        (void)FreeLibrary(library);
        return fail("required export missing or absent export unexpectedly found");
    }

    oot_shared_run_fn run = (oot_shared_run_fn)raw_run;
    oot_shared_version_fn version = (oot_shared_version_fn)raw_version;
    if (version() != OOT_RUNTIME_API_VERSION) {
        (void)FreeLibrary(library);
        return fail("missing or unsupported shared-library version");
    }

    OotRuntimeApi api = *oot_runtime_api();
    if (run(NULL) != OOT_SHARED_INVALID) {
        (void)FreeLibrary(library);
        return fail("null runtime table was not rejected");
    }
    api.version++;
    if (run(&api) != OOT_SHARED_INVALID) {
        (void)FreeLibrary(library);
        return fail("wrong runtime table version was not rejected");
    }
    api = *oot_runtime_api();
    api.write = NULL;
    if (run(&api) != OOT_SHARED_INVALID) {
        (void)FreeLibrary(library);
        return fail("runtime table with missing function was not rejected");
    }
    if (run(oot_runtime_api()) != OOT_SHARED_OK) {
        (void)FreeLibrary(library);
        return fail("Rust ABI scenario or invalid-request control flow failed");
    }
    if (!FreeLibrary(library)) return fail("FreeLibrary failed");

    puts("PASS: LoadLibraryExW loaded absolute DLL path; version 1 table, missing export, incompatible table, Rust ABI scenario and FreeLibrary verified");
    return EXIT_SUCCESS;
}
