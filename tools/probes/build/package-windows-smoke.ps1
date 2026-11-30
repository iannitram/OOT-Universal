param([string]$OutputPath)

$ErrorActionPreference = 'Stop'

$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..\..')).Path
$tempRoot = [System.IO.Path]::GetFullPath([System.IO.Path]::GetTempPath())
$runId = [guid]::NewGuid().ToString('N')
$work = Join-Path $tempRoot "oot synthetic package $runId"
if (-not $OutputPath) { $OutputPath = Join-Path $tempRoot "oot-universal-synthetic-$runId.zip" }
$OutputPath = [System.IO.Path]::GetFullPath($OutputPath)
$temporaryArchive = Join-Path ([System.IO.Path]::GetDirectoryName($OutputPath)) ".oot-synthetic-$runId.tmp"
$ownsWork = $false
$ownsArchive = $false
$allowed = @('artifact.manifest', 'probe.exe')
Push-Location $repoRoot
try {
    New-Item -ItemType Directory -Path $work | Out-Null
    $ownsWork = $true
    $clangCommand = Get-Command clang.exe -ErrorAction SilentlyContinue
    if ($clangCommand) { $clang = $clangCommand.Source }
    else { $clang = Join-Path $env:ProgramFiles 'LLVM\bin\clang.exe' }
    if (-not (Test-Path -LiteralPath $clang -PathType Leaf)) { throw 'Could not find native clang.exe.' }
    $clang = (Resolve-Path -LiteralPath $clang).Path

    $outputRoot = Join-Path $work 'output'
    & cargo +1.100.0 run --locked --manifest-path crates/build/Cargo.toml --example smoke -- $clang $outputRoot
    if ($LASTEXITCODE -ne 0) { throw "Synthetic build failed: $LASTEXITCODE" }
    $generations = @(Get-ChildItem -LiteralPath $outputRoot -Directory -Filter 'generation-*')
    if ($generations.Count -ne 1) { throw "Expected one generation, got $($generations.Count)." }
    $generation = $generations[0].FullName

    # Use the crate's bounded record and digest verifier before staging release entries.
    & cargo +1.100.0 run --locked --manifest-path crates/build/Cargo.toml --example verify -- $generation
    if ($LASTEXITCODE -ne 0) { throw "Artifact verification failed: $LASTEXITCODE" }
    $exe = Join-Path $generation 'probe.exe'
    $output = @(& $exe)
    if ($LASTEXITCODE -ne 0 -or ($output -join "`n") -ne 'synthetic-build-ok') {
        throw 'Verified executable smoke failed before packaging.'
    }

    function Assert-AllowlistedStage([string]$Source) {
        $actual = @(Get-ChildItem -LiteralPath $Source -Force)
        $names = @($actual | ForEach-Object { $_.Name })
        if ($actual.Count -ne $allowed.Count -or
            ($allowed | Where-Object { $_ -cnotin $names }) -or
            ($actual | Where-Object { $_.PSIsContainer -or ($_.Attributes -band [System.IO.FileAttributes]::ReparsePoint) })) {
            throw "Staging directory violates exact allowlist: $($names -join ', ')"
        }
    }

    function Write-AllowlistedArchive([string]$Source, [System.IO.Stream]$Stream) {
        $zip = [System.IO.Compression.ZipArchive]::new($Stream, [System.IO.Compression.ZipArchiveMode]::Create, $true)
        try {
            foreach ($name in $allowed) {
                $entry = $zip.CreateEntry($name, [System.IO.Compression.CompressionLevel]::Optimal)
                $sourceFile = [System.IO.File]::OpenRead((Join-Path $Source $name))
                try {
                    $destination = $entry.Open()
                    try { $sourceFile.CopyTo($destination) } finally { $destination.Dispose() }
                } finally { $sourceFile.Dispose() }
            }
        } finally { $zip.Dispose() }
    }

    # Create a fresh private package stage from only the verified allowlist.
    $packageStage = Join-Path $work 'package-stage'
    New-Item -ItemType Directory -Path $packageStage | Out-Null
    Copy-Item -LiteralPath (Join-Path $generation 'artifact.manifest') -Destination $packageStage
    Copy-Item -LiteralPath $exe -Destination $packageStage

    # Prove the packager rejects compiler or other unexpected staged output.
    $dirty = Join-Path $work 'dirty-stage'
    Copy-Item -LiteralPath $packageStage -Destination $dirty -Recurse
    Set-Content -LiteralPath (Join-Path $dirty 'compiler-source.c') -Value 'synthetic extra'
    $rejected = $false
    try { Assert-AllowlistedStage $dirty }
    catch {
        if ($_.Exception.Message -notlike 'Staging directory violates exact allowlist:*') { throw }
        $rejected = $true
    }
    if (-not $rejected) { throw 'Packaging accepted an unwanted staged extra.' }

    Assert-AllowlistedStage $packageStage
    $stream = [System.IO.File]::Open($temporaryArchive, [System.IO.FileMode]::CreateNew)
    $ownsArchive = $true
    try { Write-AllowlistedArchive $packageStage $stream }
    finally { $stream.Dispose() }
    $readZip = [System.IO.Compression.ZipFile]::OpenRead($temporaryArchive)
    try { $archiveEntries = @($readZip.Entries | ForEach-Object { $_.FullName }) }
    finally { $readZip.Dispose() }
    if ($archiveEntries.Count -ne $allowed.Count -or
        $archiveEntries[0] -cne $allowed[0] -or $archiveEntries[1] -cne $allowed[1]) {
        throw "Archive entries violate exact allowlist: $($archiveEntries -join ', ')"
    }
    $extract = Join-Path $work 'extracted'
    [System.IO.Compression.ZipFile]::ExtractToDirectory($temporaryArchive, $extract)
    & cargo +1.100.0 run --locked --manifest-path crates/build/Cargo.toml --example verify -- $extract
    if ($LASTEXITCODE -ne 0) { throw 'Extracted archive failed artifact verification.' }
    $extractedOutput = @(& (Join-Path $extract 'probe.exe'))
    if ($LASTEXITCODE -ne 0 -or ($extractedOutput -join "`n") -ne 'synthetic-build-ok') {
        throw 'Extracted archived executable failed its smoke run.'
    }
    [System.IO.File]::Move($temporaryArchive, $OutputPath)
    $ownsArchive = $false
    Write-Host "Windows synthetic package passed: $OutputPath"
    Write-Host 'Validated exact two-entry allowlist, extracted verification, executable run, and unwanted-extra rejection.'
} finally {
    try {
        if ($ownsArchive) { [System.IO.File]::Delete($temporaryArchive) }
    } finally {
        try {
            if ($ownsWork) {
                $resolvedWork = [System.IO.Path]::GetFullPath($work)
                $expectedLeaf = "oot synthetic package $runId"
                $tempPrefix = $tempRoot.TrimEnd([System.IO.Path]::DirectorySeparatorChar, [System.IO.Path]::AltDirectorySeparatorChar) + [System.IO.Path]::DirectorySeparatorChar
                if (-not $resolvedWork.StartsWith($tempPrefix, [System.StringComparison]::OrdinalIgnoreCase) -or
                    [System.IO.Path]::GetFileName($resolvedWork) -cne $expectedLeaf) {
                    throw 'Refusing to clean an unexpected temporary work directory.'
                }
                Remove-Item -LiteralPath $resolvedWork -Recurse -Force
            }
        } finally { Pop-Location }
    }
}
