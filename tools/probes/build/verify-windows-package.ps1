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

# Validate the packager's two-entry central directory before ZipArchive
# enumerates it. Read the expected CRCs here for Windows PowerShell as well.
if (-not ('OotSyntheticZip' -as [type])) {
    Add-Type -TypeDefinition @'
using System;
using System.IO;
using System.IO.Compression;

public static class OotSyntheticZip
{
    public sealed class Entry
    {
        public uint Crc;
        public long Header;
        public long Start;
        public long End;
        public ushort Method;
    }

    public static Entry[] ReadEntries(Stream archive)
    {
        const int endLength = 22;
        const int entryLength = 46;
        if (archive.Length < endLength)
            throw new InvalidDataException("ZIP end record is missing.");
        long endOffset = archive.Length - endLength;
        archive.Position = endOffset;
        var reader = new BinaryReader(archive);
        if (reader.ReadUInt32() != 0x06054b50 || reader.ReadUInt32() != 0 ||
            reader.ReadUInt16() != 2 || reader.ReadUInt16() != 2)
            throw new InvalidDataException("ZIP must contain exactly two central directory entries.");
        uint size = reader.ReadUInt32();
        uint offset = reader.ReadUInt32();
        if (reader.ReadUInt16() != 0 || (long)offset + size != endOffset)
            throw new InvalidDataException("ZIP central directory bounds are invalid.");

        var entries = new Entry[2];
        archive.Position = offset;
        for (int i = 0; i < entries.Length; i++)
        {
            long start = archive.Position;
            if (endOffset - start < entryLength || reader.ReadUInt32() != 0x02014b50)
                throw new InvalidDataException("ZIP central directory entry is malformed.");
            archive.Position = start + 8;
            ushort flags = reader.ReadUInt16();
            ushort method = reader.ReadUInt16();
            if ((flags & 1) != 0 || (method != 0 && method != 8))
                throw new InvalidDataException("ZIP entries must be unencrypted stored or deflated files.");
            archive.Position = start + 16;
            uint crc = reader.ReadUInt32();
            uint encoded = reader.ReadUInt32();
            uint decoded = reader.ReadUInt32();
            ushort nameLength = reader.ReadUInt16();
            int variableLength = nameLength + reader.ReadUInt16() + reader.ReadUInt16();
            if (reader.ReadUInt16() != 0 || endOffset - start - entryLength < variableLength)
                throw new InvalidDataException("ZIP central directory entry bounds are invalid.");
            archive.Position = start + 42;
            uint local = reader.ReadUInt32();
            byte[] name = reader.ReadBytes(nameLength);

            const int localLength = 30;
            if ((long)local + localLength > offset)
                throw new InvalidDataException("ZIP local header is outside the archive data.");
            archive.Position = local;
            if (reader.ReadUInt32() != 0x04034b50)
                throw new InvalidDataException("ZIP local header is malformed.");
            archive.Position = local + 6L;
            if (reader.ReadUInt16() != flags || reader.ReadUInt16() != method)
                throw new InvalidDataException("ZIP local and central compression metadata differ.");
            archive.Position = local + 14L;
            uint localCrc = reader.ReadUInt32();
            uint localEncoded = reader.ReadUInt32();
            uint localDecoded = reader.ReadUInt32();
            if ((flags & 8) == 0 && (localCrc != crc || localEncoded != encoded || localDecoded != decoded))
                throw new InvalidDataException("ZIP local and central CRC-32 or declared size metadata differ.");
            ushort localNameLength = reader.ReadUInt16();
            ushort localExtraLength = reader.ReadUInt16();
            long data = (long)local + localLength + localNameLength + localExtraLength;
            if (data + encoded > offset || localNameLength != nameLength)
                throw new InvalidDataException("ZIP local entry bounds are invalid.");
            for (int j = 0; j < name.Length; j++)
                if (reader.ReadByte() != name[j])
                    throw new InvalidDataException("ZIP local and central entry names differ.");

            entries[i] = new Entry { Crc = crc, Method = method, Header = local, Start = data, End = data + encoded };
            archive.Position = start + entryLength + variableLength;
        }
        if (archive.Position != endOffset)
            throw new InvalidDataException("ZIP central directory contains unexpected bytes.");
        if (entries[0].Header < entries[1].End && entries[1].Header < entries[0].End)
            throw new InvalidDataException("ZIP entries overlap.");
        archive.Position = 0;
        return entries;
    }

    // Read only the compressed bytes belonging to this entry. ZipArchiveEntry.Open
    // can truncate decompressed output to the declared size on newer runtimes.
    sealed class EntryStream : Stream
    {
        readonly Stream archive;
        long remaining;

        public EntryStream(Stream archive, Entry entry)
        {
            this.archive = archive;
            archive.Position = entry.Start;
            remaining = entry.End - entry.Start;
        }

        public override int Read(byte[] buffer, int offset, int count)
        {
            int read = archive.Read(buffer, offset, (int)Math.Min(count, remaining));
            remaining -= read;
            return read;
        }

        public override bool CanRead { get { return true; } }
        public override bool CanSeek { get { return false; } }
        public override bool CanWrite { get { return false; } }
        public override long Length { get { throw new NotSupportedException(); } }
        public override long Position
        {
            get { throw new NotSupportedException(); }
            set { throw new NotSupportedException(); }
        }
        public override void Flush() { throw new NotSupportedException(); }
        public override long Seek(long offset, SeekOrigin origin) { throw new NotSupportedException(); }
        public override void SetLength(long value) { throw new NotSupportedException(); }
        public override void Write(byte[] buffer, int offset, int count) { throw new NotSupportedException(); }
    }

    public static void ExtractEntry(Stream archive, Entry entry, Stream output, long length)
    {
        using (var compressed = new EntryStream(archive, entry))
        {
            if (entry.Method == 0)
                CopyEntry(compressed, output, length, entry.Crc);
            else
                using (var decoded = new DeflateStream(compressed, CompressionMode.Decompress))
                    CopyEntry(decoded, output, length, entry.Crc);
        }
    }

    static void CopyEntry(Stream input, Stream output, long length, uint expectedCrc)
    {
        uint[] table = new uint[256];
        for (uint i = 0; i < table.Length; i++)
        {
            uint value = i;
            for (int bit = 0; bit < 8; bit++)
                value = (value >> 1) ^ ((value & 1) == 0 ? 0u : 0xedb88320u);
            table[i] = value;
        }

        uint crc = 0xffffffffu;
        long total = 0;
        byte[] buffer = new byte[65536];
        while (true)
        {
            int count = input.Read(buffer, 0, (int)Math.Min(buffer.Length, length - total + 1));
            if (count == 0)
                break;
            total += count;
            if (total > length)
                throw new InvalidDataException("ZIP entry exceeds its declared size.");
            for (int i = 0; i < count; i++)
                crc = (crc >> 8) ^ table[(crc ^ buffer[i]) & 0xff];
            output.Write(buffer, 0, count);
        }
        if (total != length)
            throw new InvalidDataException("ZIP entry ended before its declared size.");
        if (~crc != expectedCrc)
            throw new InvalidDataException("ZIP entry CRC-32 mismatch.");
    }
}
'@
}

try {
    $stream = [System.IO.File]::Open($archivePath, [System.IO.FileMode]::Open,
        [System.IO.FileAccess]::Read, [System.IO.FileShare]::Read)
    try {
        if ($stream.Length -gt $maxArchiveBytes) { throw 'ZIP exceeds the archive size limit.' }
        $metadata = [OotSyntheticZip]::ReadEntries($stream)
        $zip = [System.IO.Compression.ZipArchive]::new($stream, [System.IO.Compression.ZipArchiveMode]::Read, $true)
        try {
            $entries = @($zip.Entries)
            $seen = @{}
            foreach ($entry in $entries) {
                if ([Array]::IndexOf($allowed, $entry.FullName) -lt 0) {
                    throw "ZIP entry '$($entry.FullName)' is outside the exact allowlist."
                }
                if ($seen.ContainsKey($entry.FullName)) {
                    throw "ZIP contains a duplicate entry: $($entry.FullName)."
                }
                $seen[$entry.FullName] = $true
                $attributes = $entry.ExternalAttributes
                $unixType = ($attributes -shr 16) -band 0xf000
                if (($attributes -band 0x410) -or $unixType -notin @(0, 0x8000)) {
                    throw "ZIP entry '$($entry.FullName)' is not a regular file."
                }
                $limit = if ($entry.FullName -ceq 'artifact.manifest') { $maxManifestBytes } else { $maxExecutableBytes }
                if ($entry.Length -lt 0 -or $entry.Length -gt $limit) {
                    throw "ZIP entry '$($entry.FullName)' exceeds its bounded size."
                }
            }
            if ($seen.Count -ne $allowed.Count) { throw 'ZIP must contain both required entries.' }

            New-Item -ItemType Directory -Path $extract | Out-Null
            $ownsExtract = $true
            for ($i = 0; $i -lt $entries.Count; $i++) {
                $entry = $entries[$i]
                $output = [System.IO.File]::Open((Join-Path $extract $entry.FullName),
                    [System.IO.FileMode]::CreateNew, [System.IO.FileAccess]::Write, [System.IO.FileShare]::None)
                try { [OotSyntheticZip]::ExtractEntry($stream, $metadata[$i], $output, $entry.Length) }
                finally { $output.Dispose() }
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
