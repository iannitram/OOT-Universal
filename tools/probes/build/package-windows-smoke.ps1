param([string]$OutputPath)

$ErrorActionPreference = 'Stop'

$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..\..')).Path
Push-Location $repoRoot
$tempRoot = [System.IO.Path]::GetFullPath([System.IO.Path]::GetTempPath())
$runId = [guid]::NewGuid().ToString('N')
$work = Join-Path $tempRoot "oot synthetic package $runId"
if (-not $OutputPath) { $OutputPath = Join-Path $tempRoot "oot-universal-synthetic-$runId.zip" }
$OutputPath = [System.IO.Path]::GetFullPath($OutputPath)
try {
    New-Item -ItemType Directory -Path $work | Out-Null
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

    function New-AllowlistedArchive([string]$Source, [string]$Archive) {
        $allowed = @('artifact.manifest', 'probe.exe')
        $actual = @(Get-ChildItem -LiteralPath $Source -Force | ForEach-Object { $_.Name } | Sort-Object)
        $expected = @($allowed | Sort-Object)
        if (($actual -join "`n") -cne ($expected -join "`n")) {
            throw "Staging directory violates exact allowlist: $($actual -join ', ')"
        }
        $stream = [System.IO.File]::Open($Archive, [System.IO.FileMode]::CreateNew)
        try {
            $zip = [System.IO.Compression.ZipArchive]::new($stream, [System.IO.Compression.ZipArchiveMode]::Create, $false)
            try {
                foreach ($name in $allowed) {
                    $entry = $zip.CreateEntry($name, [System.IO.Compression.CompressionLevel]::Optimal)
                    $input = [System.IO.File]::OpenRead((Join-Path $Source $name))
                    try {
                        $destination = $entry.Open()
                        try { $input.CopyTo($destination) } finally { $destination.Dispose() }
                    } finally { $input.Dispose() }
                }
            } finally { $zip.Dispose() }
        } finally { $stream.Dispose() }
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
    $forbiddenArchive = Join-Path $work 'must-not-exist.zip'
    try { New-AllowlistedArchive $dirty $forbiddenArchive }
    catch {
        if ($_.Exception.Message -notlike 'Staging directory violates exact allowlist:*') { throw }
        $rejected = $true
    }
    if (Test-Path -LiteralPath $forbiddenArchive) { throw 'Rejected stage unexpectedly created an archive.' }
    if (-not $rejected) { throw 'Packaging accepted an unwanted staged extra.' }

    New-AllowlistedArchive $packageStage $OutputPath
    $readZip = [System.IO.Compression.ZipFile]::OpenRead($OutputPath)
    try { $archiveEntries = @($readZip.Entries | ForEach-Object { $_.FullName } | Sort-Object) }
    finally { $readZip.Dispose() }
    $expectedEntries = @('artifact.manifest', 'probe.exe')
    if (($archiveEntries -join "`n") -cne ($expectedEntries -join "`n")) {
        throw "Archive entries violate exact allowlist: $($archiveEntries -join ', ')"
    }
    $extract = Join-Path $work 'extracted'
    [System.IO.Compression.ZipFile]::ExtractToDirectory($OutputPath, $extract)
    & cargo +1.100.0 run --locked --manifest-path crates/build/Cargo.toml --example verify -- $extract
    if ($LASTEXITCODE -ne 0) { throw 'Extracted archive failed artifact verification.' }
    $extractedOutput = @(& (Join-Path $extract 'probe.exe'))
    if ($LASTEXITCODE -ne 0 -or ($extractedOutput -join "`n") -ne 'synthetic-build-ok') {
        throw 'Extracted archived executable failed its smoke run.'
    }
    Write-Host "Windows synthetic package passed: $OutputPath"
    Write-Host 'Validated exact two-entry allowlist, extracted verification, executable run, and unwanted-extra rejection.'
} finally {
    $resolvedWork = [System.IO.Path]::GetFullPath($work)
    $expectedLeaf = "oot synthetic package $runId"
    $tempPrefix = $tempRoot.TrimEnd([System.IO.Path]::DirectorySeparatorChar, [System.IO.Path]::AltDirectorySeparatorChar) + [System.IO.Path]::DirectorySeparatorChar
    if (-not $resolvedWork.StartsWith($tempPrefix, [System.StringComparison]::OrdinalIgnoreCase) -or
        [System.IO.Path]::GetFileName($resolvedWork) -cne $expectedLeaf) {
        throw 'Refusing to clean an unexpected temporary work directory.'
    }
    if (Test-Path -LiteralPath $resolvedWork) { Remove-Item -LiteralPath $resolvedWork -Recurse -Force }
    Pop-Location
}
