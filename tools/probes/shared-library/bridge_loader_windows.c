#include "runtime_api.h"

#define WIN32_LEAN_AND_MEAN
#include <windows.h>
#include <stdio.h>
#include <stdlib.h>

const OotRuntimeApi *oot_runtime_api(void);

static int fail(const char *message) {
    fprintf(stderr, "shared-library bridge probe: %s\n", message);
    return EXIT_FAILURE;
}

static int fail_windows(const char *message, DWORD error) {
    fprintf(stderr, "shared-library bridge probe: %s (Windows error %lu)\n",
            message, (unsigned long)error);
    return EXIT_FAILURE;
}

static int separator(wchar_t value) {
    return value == L'\\' || value == L'/';
}

static int absolute_path(const wchar_t *path) {
    wchar_t first = path[0];
    if (((first >= L'A' && first <= L'Z') || (first >= L'a' && first <= L'z')) &&
        path[1] == L':' && separator(path[2])) return 1;

    // Require a UNC server, share and file path, excluding device namespaces.
    if (first != L'\\' || path[1] != L'\\') return 0;
    const wchar_t *server = path + 2;
    const wchar_t *end = server;
    while (*end && !separator(*end)) ++end;
    if (!*end || end == server ||
        (end == server + 1 && (*server == L'?' || *server == L'.'))) return 0;
    const wchar_t *share = end + 1;
    end = share;
    while (*end && !separator(*end)) ++end;
    return end != share && *end && end[1] && !separator(end[1]);
}

int wmain(int argc, wchar_t **argv) {
    if (argc != 2 || !absolute_path(argv[1])) {
        fwprintf(stderr, L"usage: %ls ABSOLUTE_DLL_PATH\n", argv[0]);
        return EXIT_FAILURE;
    }
    DWORD attributes = GetFileAttributesW(argv[1]);
    if (attributes == INVALID_FILE_ATTRIBUTES) {
        return fail_windows("GetFileAttributesW failed", GetLastError());
    }
    if (attributes & FILE_ATTRIBUTE_DIRECTORY) return fail("DLL path is a directory");

    HMODULE library = LoadLibraryExW(argv[1], NULL,
                                     LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR |
                                     LOAD_LIBRARY_SEARCH_SYSTEM32);
    if (library == NULL) return fail_windows("LoadLibraryExW failed", GetLastError());

    FARPROC raw_run = GetProcAddress(library, "oot_shared_run");
    if (raw_run == NULL) {
        DWORD error = GetLastError();
        (void)FreeLibrary(library);
        return fail_windows("required export oot_shared_run missing", error);
    }
    FARPROC raw_version = GetProcAddress(library, "oot_shared_version");
    if (raw_version == NULL) {
        DWORD error = GetLastError();
        (void)FreeLibrary(library);
        return fail_windows("required export oot_shared_version missing", error);
    }
    FARPROC missing = GetProcAddress(library, "oot_shared_symbol_that_does_not_exist");
    if (missing != NULL) {
        (void)FreeLibrary(library);
        return fail("absent export unexpectedly found");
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
    if (!FreeLibrary(library)) return fail_windows("FreeLibrary failed", GetLastError());

    puts("PASS: LoadLibraryExW loaded absolute DLL path; version 1 table, missing export, incompatible table, Rust ABI scenario and FreeLibrary verified");
    return EXIT_SUCCESS;
}
