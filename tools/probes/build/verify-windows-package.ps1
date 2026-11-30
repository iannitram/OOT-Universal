param(
    [Parameter(Mandatory = $true)][string]$ArchivePath
)

$ErrorActionPreference = 'Stop'

$repoRoot = (Resolve-Path (Join-Path $PSScriptRoot '..\..\..')).Path
$archivePath = (Resolve-Path -LiteralPath $ArchivePath -ErrorAction Stop).Path
$allowed = @('artifact.manifest', 'probe.exe')
$maxArchiveBytes = 128MB
$maxManifestBytes = 256
$maxExecutableBytes = 64MB
$runId = [guid]::NewGuid().ToString('N')
$tempRoot = [System.IO.Path]::GetFullPath([System.IO.Path]::GetTempPath())
$extract = Join-Path $tempRoot "oot package verify $runId"
$ownsExtract = $false

function Copy-BoundedEntry([System.IO.Compression.ZipArchiveEntry]$Entry, [string]$Destination, [long]$Limit) {
    $input = $Entry.Open()
    try {
        $output = [System.IO.File]::Open($Destination, [System.IO.FileMode]::CreateNew,
            [System.IO.FileAccess]::Write, [System.IO.FileShare]::None)
        try {
            $buffer = New-Object byte[] 65536
            [long]$total = 0
            while (($read = $input.Read($buffer, 0, $buffer.Length)) -ne 0) {
                $total += $read
                if ($total -gt $Limit) { throw "ZIP entry '$($Entry.FullName)' exceeds its bounded size." }
                $output.Write($buffer, 0, $read)
            }
        } finally { $output.Dispose() }
    } finally { $input.Dispose() }
}

try {
    $archiveInfo = Get-Item -LiteralPath $archivePath -Force
    if (-not $archiveInfo.PSIsContainer -and $archiveInfo.Length -le $maxArchiveBytes) { }
    else { throw "ZIP is missing, not a regular file, or exceeds the archive size limit." }

    New-Item -ItemType Directory -Path $extract | Out-Null
    $ownsExtract = $true
    $stream = [System.IO.File]::Open($archivePath, [System.IO.FileMode]::Open,
        [System.IO.FileAccess]::Read, [System.IO.FileShare]::Read)
    try {
        $zip = [System.IO.Compression.ZipArchive]::new($stream, [System.IO.Compression.ZipArchiveMode]::Read, $false)
        try {
            $entries = @($zip.Entries)
            if ($entries.Count -ne $allowed.Count) {
                throw "ZIP must contain exactly two entries; found $($entries.Count)."
            }
            $seen = @{}
            foreach ($entry in $entries) {
                if ($entry.FullName -notin $allowed) {
                    throw "ZIP entry '$($entry.FullName)' is outside the exact allowlist."
                }
                if ($seen.ContainsKey($entry.FullName)) {
                    throw "ZIP contains a duplicate entry: $($entry.FullName)."
                }
                $seen[$entry.FullName] = $true
                if ($entry.FullName.EndsWith('/') -or $entry.FullName.Contains('\')) {
                    throw "ZIP entry '$($entry.FullName)' is a directory or traversal path."
                }
                $limit = if ($entry.FullName -ceq 'artifact.manifest') { $maxManifestBytes } else { $maxExecutableBytes }
                if ($entry.Length -gt $limit) {
                    throw "ZIP entry '$($entry.FullName)' exceeds its bounded size."
                }
                Copy-BoundedEntry $entry (Join-Path $extract $entry.FullName) $limit
            }
            foreach ($name in $allowed) {
                if (-not $seen.ContainsKey($name)) { throw "ZIP is missing required entry: $name." }
            }
        } finally { $zip.Dispose() }
    } finally { $stream.Dispose() }

    # This command verifies manifest structure and executable bytes only. It does
    # not execute the extracted probe; execution is reserved for the local build smoke.
    Push-Location $repoRoot
    try {
        & cargo +1.100.0 run --locked --manifest-path crates/build/Cargo.toml --example verify -- $extract
        if ($LASTEXITCODE -ne 0) { throw "Extracted ZIP failed byte verification: $LASTEXITCODE" }
    } finally { Pop-Location }
    Write-Host "Windows synthetic ZIP verified (allowlist, bounds, manifest, and executable bytes): $archivePath"
} finally {
    if ($ownsExtract) {
        $resolvedExtract = [System.IO.Path]::GetFullPath($extract)
        $tempPrefix = $tempRoot.TrimEnd([System.IO.Path]::DirectorySeparatorChar, [System.IO.Path]::AltDirectorySeparatorChar) + [System.IO.Path]::DirectorySeparatorChar
        if (-not $resolvedExtract.StartsWith($tempPrefix, [System.StringComparison]::OrdinalIgnoreCase) -or
            [System.IO.Path]::GetFileName($resolvedExtract) -cne "oot package verify $runId") {
            throw 'Refusing to clean an unexpected temporary extraction directory.'
        }
        Remove-Item -LiteralPath $resolvedExtract -Recurse -Force
    }
}
