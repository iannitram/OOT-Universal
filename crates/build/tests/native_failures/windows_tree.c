#include <stdio.h>
#include <string.h>
#include <windows.h>

int main(int argc, char **argv) {
    if (argc == 2 && strcmp(argv[1], "descendant") == 0) {
        HANDLE lock = CreateFileW(L"tree-lock", GENERIC_WRITE, 0, NULL,
                                  CREATE_NEW, FILE_ATTRIBUTE_NORMAL, NULL);
        if (lock == INVALID_HANDLE_VALUE) return 21;
        FILE *marker = NULL;
        if (fopen_s(&marker, "tree-child.tmp", "w")) return 22;
        fprintf(marker, "%lu", (unsigned long)GetCurrentProcessId());
        if (fclose(marker) || !MoveFileW(L"tree-child.tmp", L"tree-child.pid")) return 23;
        Sleep(30000);
        CloseHandle(lock);
        return 24;
    }

    if (GetFileAttributesW(L"../../normal-compiler-exit") != INVALID_FILE_ATTRIBUTES && argc == 1) {
        HANDLE lock = CreateFileW(L"tree-lock", GENERIC_WRITE, 0, NULL,
                                  OPEN_EXISTING, FILE_ATTRIBUTE_NORMAL, NULL);
        if (lock == INVALID_HANDLE_VALUE) return 25;
        CloseHandle(lock);
        puts("synthetic-build-ok");
        return 0;
    }

    WCHAR executable[MAX_PATH];
    DWORD length = GetModuleFileNameW(NULL, executable, MAX_PATH);
    if (length == 0 || length >= MAX_PATH) return 26;
    WCHAR command[] = L"tree.exe descendant";
    STARTUPINFOW startup = {0};
    PROCESS_INFORMATION process = {0};
    startup.cb = sizeof(startup);
    if (!CreateProcessW(executable, command, NULL, NULL, FALSE, 0, NULL, NULL,
                        &startup, &process)) return 27;
    CloseHandle(process.hThread);
    CloseHandle(process.hProcess);

    if (GetFileAttributesW(L"../../normal-compiler-exit") != INVALID_FILE_ATTRIBUTES) {
        if (!CopyFileW(executable, L"probe.exe", TRUE)) return 28;
        for (int attempt = 0; attempt < 1000; ++attempt) {
            if (GetFileAttributesW(L"tree-child.pid") != INVALID_FILE_ATTRIBUTES) return 0;
            Sleep(10);
        }
        return 29;
    }
    Sleep(30000);
    return 30;
}
