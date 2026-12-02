param(
    [ValidateSet('relink', 'longshot')][string]$Emitter,
    [string]$StagingPath,
    [string]$ClangPath
)

$ErrorActionPreference = 'Stop'
$PSNativeCommandUseErrorActionPreference = $true

$rustcVersion = (& rustc --version).Split(' ')[1]
if ($rustcVersion -ne '1.100.0') { throw "Expected Rust 1.100.0, found $rustcVersion" }
$repo = (Resolve-Path (Join-Path $PSScriptRoot '../../..')).Path
if (-not $ClangPath) {
    $clangCommand = Get-Command clang.exe -ErrorAction SilentlyContinue
    $ClangPath = if ($clangCommand) { $clangCommand.Source } else { Join-Path $env:ProgramFiles 'LLVM/bin/clang.exe' }
}
$clang = (Resolve-Path -LiteralPath $ClangPath).Path
$ownedStage = -not $StagingPath
if ($ownedStage) {
    $StagingPath = Join-Path ([IO.Path]::GetTempPath()) "oot-relink-worker-$([Guid]::NewGuid().ToString('N'))"
    New-Item -ItemType Directory -Path $StagingPath | Out-Null
}
$StagingPath = (Resolve-Path -LiteralPath $StagingPath).Path
$tempRoot = (Resolve-Path -LiteralPath ([IO.Path]::GetTempPath())).Path
$StagingPath = (Resolve-Path -LiteralPath $StagingPath).Path
$work = Join-Path $StagingPath 'worker'
New-Item -ItemType Directory -Path $work | Out-Null
try {
    Push-Location $repo
    try {
        cargo build --locked --manifest-path tools/probes/abi/Cargo.toml --release --target-dir (Join-Path $work 'target')
        $probe = Join-Path $repo 'tools/probes/shared-library'
        $abi = Join-Path $repo 'tools/probes/abi'
        $callbackFlags = @()
        if ($Emitter) {
            $generated = Join-Path $work 'g2'
            New-Item -ItemType Directory -Path $generated | Out-Null
            $clangxx = Join-Path (Split-Path -Parent $clang) 'clang++.exe'
            python -B tools/probes/g2/probe.py --candidate $Emitter --clang $clang --clangxx $clangxx --emit-dir $generated --temp-root $generated
            $callbackFlags = @('-DOOT_RECOMPILED_CALLBACK', '-I', (Join-Path $generated $Emitter))
            Write-Host "Using the pinned $Emitter recompiler for the DLL callback"
        }
        $dll = Join-Path $work 'oot_bridge.dll'
        $unicodeDir = Join-Path $work 'DLL path Ω with spaces'
        $exe = Join-Path $work 'oot-bridge-loader.exe'
        & $clang -std=c11 -Wall -Wextra -Werror -shared -I$abi @callbackFlags `
            (Join-Path $probe 'library.c') (Join-Path $probe 'bridge_library.c') -o $dll
        New-Item -ItemType Directory -Path $unicodeDir | Out-Null
        $unicodeDll = Join-Path $unicodeDir 'oot bridge.dll'
        Copy-Item -LiteralPath $dll -Destination $unicodeDll
        $missingExportDll = Join-Path $work 'missing-export.dll'
        & $clang -std=c11 -Wall -Wextra -Werror -shared `
            (Join-Path $probe 'library.c') -o $missingExportDll
        & $clang -std=c11 -Wall -Wextra -Werror -I$probe -I$abi `
            (Join-Path $probe 'bridge_loader_windows.c') `
            (Join-Path $probe 'runtime_bridge.c') `
            (Join-Path $work 'target/release/oot_abi_probe.lib') `
            -o $exe -lws2_32 -luserenv -lbcrypt -ladvapi32 -lntdll -lsynchronization
        $nativeErrorPreference = $PSNativeCommandUseErrorActionPreference
        $PSNativeCommandUseErrorActionPreference = $false
        try {
            $missingExport = & $exe $missingExportDll 2>&1
            if ($LASTEXITCODE -eq 0 -or "$missingExport" -notmatch 'required export oot_shared_run missing') {
                throw "Expected the missing oot_shared_run diagnostic, got: $missingExport"
            }
            Write-Host "PASS: $missingExport"
            Push-Location $work
            try {
                $relativeDll = [IO.Path]::GetPathRoot($dll).TrimEnd('\') + [IO.Path]::GetFileName($dll)
                foreach ($invalidPath in @($relativeDll, '\\server', '\\server\share', '\\?\C:\bridge.dll')) {
                    $rejected = & $exe $invalidPath 2>&1
                    if ($LASTEXITCODE -eq 0 -or "$rejected" -notmatch 'ABSOLUTE_DLL_PATH') {
                        throw "Expected invalid-path rejection, got: $rejected"
                    }
                }
                Write-Host 'PASS: rejected drive-relative, incomplete UNC and device DLL paths'
            } finally { Pop-Location }
        } finally { $PSNativeCommandUseErrorActionPreference = $nativeErrorPreference }
        & $exe $unicodeDll
        if ($LASTEXITCODE -ne 0) { throw "Windows bridge probe failed with exit code $LASTEXITCODE" }
        if ($Emitter) { Write-Host 'PASS: emitted ADD, STR, and LDR exercised the Rust ABI' }
        $publishedDll = Join-Path $StagingPath 'oot-bridge.dll'
        Copy-Item -LiteralPath $unicodeDll -Destination $publishedDll
        $digest = (Get-FileHash -LiteralPath $publishedDll -Algorithm SHA256).Hash.ToLowerInvariant()
        $size = (Get-Item -LiteralPath $publishedDll).Length
        Set-Content -LiteralPath (Join-Path $StagingPath 'artifact.manifest') -NoNewline -Encoding ascii `
            -Value "format_version=1`nartifact_id=oot-build-probe.relink-dll.v1`ndll_size=$size`nsha256=$digest`n"
    } finally { Pop-Location }
} finally {
    $resolvedWork = Resolve-Path -LiteralPath $work -ErrorAction SilentlyContinue
    if ($resolvedWork -and (Split-Path -Parent $resolvedWork.Path) -eq $StagingPath) {
        Remove-Item -LiteralPath $resolvedWork.Path -Recurse -Force -ErrorAction SilentlyContinue
    }
    if ($ownedStage -and (Test-Path -LiteralPath $StagingPath)) {
        Remove-Item -LiteralPath $StagingPath -Recurse -Force -ErrorAction SilentlyContinue
    }
}
