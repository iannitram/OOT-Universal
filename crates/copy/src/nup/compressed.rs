use super::{
    copy_prefix, resource_table, NupMetadataError, ResourceTableContentsSummary, StreamedMain,
    MAIN_VERIFY_BUFFER_BYTES, MAIN_VERIFY_MAX_BLOCKS, MAIN_VERIFY_MAX_WINDOW_BYTES,
    NSO_HEADER_BYTES, RESOURCE_TABLE_CONTENT_MAX_BYTES,
};
use ruzstd::decoding::{errors::FrameDecoderError, BlockDecodingStrategy, FrameDecoder};
use sha2::{Digest, Sha256};
use std::io::{self, Chain, Cursor, Read, Write};
use std::sync::atomic::{AtomicBool, Ordering};

pub(super) const MAX_PREFIX_INPUT_BYTES: u64 = 16 * 1024 * 1024;
const MAX_PREFIX_WINDOW: u64 = 64 * 1024 * 1024;
const MAX_PREFIX_BLOCKS: usize = 1024;

// Map low-level ruzstd frame errors into metadata limit or decode errors.
fn decoder_error(error: FrameDecoderError) -> NupMetadataError {
    match error {
        FrameDecoderError::WindowSizeTooBig { .. } => {
            NupMetadataError::MainVerificationLimit("64 MiB decoder window")
        }
        other => NupMetadataError::CompressedMain(io::Error::other(other)),
    }
}

/// Decode up to `PREFIX` decompressed leading bytes from a Zstandard frame.
///
/// Bounds compressed input at 16 MiB, window size at 64 MiB, and block count
/// at `block_limit.min(1024)`. Returns the number of blocks decoded once
/// `header` is filled, or fails if the frame terminates early or mismatches
/// `logical_size`.
pub(super) fn read_prefix<const PREFIX: usize>(
    source: impl Read,
    stored_size: u64,
    logical_size: u64,
    header: &mut [u8; PREFIX],
    block_limit: usize,
) -> Result<usize, NupMetadataError> {
    if logical_size < PREFIX as u64 {
        return Err(NupMetadataError::ShortCompressedPrefix);
    }
    let mut source = source.take(stored_size.min(MAX_PREFIX_INPUT_BYTES));
    let mut decoder = FrameDecoder::new();
    decoder.set_max_window_size(MAX_PREFIX_WINDOW);
    decoder.init(&mut source).map_err(|error| match error {
        FrameDecoderError::WindowSizeTooBig { .. } => {
            NupMetadataError::CompressedPrefixLimit("64 MiB decoder window")
        }
        _ => NupMetadataError::CompressedPrefix(io::Error::other(error)),
    })?;
    let declared_size = decoder.content_size();
    if declared_size != 0 && declared_size != logical_size {
        return Err(NupMetadataError::Invalid(
            "compressed ExeFS frame size disagrees with the file record",
        ));
    }

    // Decode at most one block per iteration so prefix extraction stops as soon
    // as `header` is populated without decompressing the entire record.
    let mut received = 0;
    for blocks in 0..block_limit.min(MAX_PREFIX_BLOCKS) {
        if let Err(error) = decoder.decode_blocks(&mut source, BlockDecodingStrategy::UptoBlocks(1))
        {
            if source.limit() == 0 && stored_size > MAX_PREFIX_INPUT_BYTES {
                return Err(NupMetadataError::CompressedPrefixLimit("16 MiB input"));
            }
            return Err(NupMetadataError::CompressedPrefix(io::Error::other(error)));
        }
        received += decoder
            .read(&mut header[received..])
            .map_err(NupMetadataError::CompressedPrefix)?;
        if received == header.len() {
            return Ok(blocks + 1);
        }
        if decoder.is_finished() {
            return Err(NupMetadataError::ShortCompressedPrefix);
        }
    }
    Err(NupMetadataError::CompressedPrefixLimit(
        "1,024 Zstandard blocks",
    ))
}

/// Decode the leading NSO header bytes from a compressed `main` executable record.
///
/// Wraps [`read_prefix`] and translates prefix errors into `main`-specific variants.
pub(super) fn read_header(
    source: impl Read,
    stored_size: u64,
    logical_size: u64,
    header: &mut [u8; NSO_HEADER_BYTES],
) -> Result<(), NupMetadataError> {
    match read_prefix(source, stored_size, logical_size, header, MAX_PREFIX_BLOCKS) {
        Err(NupMetadataError::CompressedPrefix(error)) => {
            Err(NupMetadataError::CompressedMain(error))
        }
        Err(NupMetadataError::ShortCompressedPrefix) => {
            Err(NupMetadataError::ShortCompressedMainHeader)
        }
        Err(NupMetadataError::Invalid(
            "compressed ExeFS frame size disagrees with the file record",
        )) => Err(NupMetadataError::Invalid(
            "compressed main frame size disagrees with the file record",
        )),
        result => result.map(|_| ()),
    }
}

/// Stream-verify a complete compressed `main` record under the default 65,536-block cap.
pub(super) fn verify_main<R: Read>(
    reader: &mut R,
    stored_size: u64,
    logical_size: u64,
) -> Result<StreamedMain, NupMetadataError> {
    verify_main_with_block_limit(
        reader,
        stored_size,
        logical_size,
        MAIN_VERIFY_MAX_BLOCKS,
        "65,536 Zstandard blocks",
    )
}

/// Verifies one complete frame with a caller-supplied maximum block count.
/// Existing main and resource-table callers keep their established limit.
pub(super) fn verify_main_with_block_limit<R: Read>(
    reader: &mut R,
    stored_size: u64,
    logical_size: u64,
    block_limit: usize,
    block_limit_description: &'static str,
) -> Result<StreamedMain, NupMetadataError> {
    verify_main_with_observer(
        reader,
        stored_size,
        logical_size,
        block_limit,
        block_limit_description,
        |_, _| {},
    )
}

pub(crate) enum StreamWriteError {
    Metadata(NupMetadataError),
    Write(io::Error),
    Cancelled,
}

/// Stream-verify one compressed record while passing decoded `(offset, slice)` chunks
/// to `observe`, capping blocks at `block_limit.min(MAIN_VERIFY_MAX_BLOCKS)` and discarding decoded bytes.
pub(super) fn verify_main_with_observer<R: Read>(
    reader: &mut R,
    stored_size: u64,
    logical_size: u64,
    block_limit: usize,
    block_limit_description: &'static str,
    observe: impl FnMut(u64, &[u8]),
) -> Result<StreamedMain, NupMetadataError> {
    let never = AtomicBool::new(false);
    match stream_zstd_to_writer(
        reader,
        &mut io::sink(),
        stored_size,
        logical_size,
        block_limit.min(MAIN_VERIFY_MAX_BLOCKS),
        block_limit_description,
        &never,
        observe,
    ) {
        Ok(streamed) => Ok(streamed),
        Err(StreamWriteError::Metadata(error)) => Err(error),
        Err(StreamWriteError::Write(error)) => Err(NupMetadataError::Io(error)),
        Err(StreamWriteError::Cancelled) => Err(NupMetadataError::Cancelled),
    }
}

/// Bounded streaming Zstandard decode-to-writer using vendored `ruzstd`.
///
/// Enforces exact stored extent consumption, a 64 MiB maximum window, caller
/// block limit, exact decoded logical size, and optional RFC 8878 checksum,
/// while computing SHA-256 and checking `cancelled` between 64 KiB chunks.
#[allow(clippy::too_many_arguments)]
pub(crate) fn stream_zstd_to_writer<R: Read, W: Write>(
    reader: &mut R,
    writer: &mut W,
    stored_size: u64,
    logical_size: u64,
    block_limit: usize,
    block_limit_description: &'static str,
    cancelled: &AtomicBool,
    mut observe: impl FnMut(u64, &[u8]),
) -> Result<StreamedMain, StreamWriteError> {
    if cancelled.load(Ordering::Relaxed) {
        return Err(StreamWriteError::Cancelled);
    }
    if block_limit == 0 {
        return Err(StreamWriteError::Metadata(
            NupMetadataError::MainVerificationLimit("aggregate Zstandard block budget"),
        ));
    }
    // Bound compressed reads to `stored_size` and enforce the 64 MiB window limit
    // before reading any frame payload.
    let mut source = reader.take(stored_size);
    let mut decoder = FrameDecoder::new();
    decoder.set_max_window_size(MAIN_VERIFY_MAX_WINDOW_BYTES);
    decoder
        .init(&mut source)
        .map_err(|error| StreamWriteError::Metadata(decoder_error(error)))?;
    let declared_size = decoder.content_size();
    if declared_size != 0 && declared_size != logical_size {
        return Err(StreamWriteError::Metadata(
            NupMetadataError::MainLogicalSizeMismatch,
        ));
    }

    let mut hasher = Sha256::new();
    let mut header = [0; NSO_HEADER_BYTES];
    let mut buffer = [0; MAIN_VERIFY_BUFFER_BYTES];
    let mut decoded_size = 0u64;
    loop {
        if cancelled.load(Ordering::Relaxed) {
            return Err(StreamWriteError::Cancelled);
        }
        // Request one byte past `remaining` so unexpected extra decoded output is detected.
        let remaining = logical_size.saturating_sub(decoded_size);
        let request = usize::try_from(remaining.saturating_add(1))
            .unwrap_or(usize::MAX)
            .min(buffer.len());
        let count = read_frame_chunk(
            &mut decoder,
            &mut source,
            &mut buffer[..request],
            None,
            block_limit,
            block_limit_description,
        )
        .map_err(|error| StreamWriteError::Metadata(error.for_main()))?;
        if count == 0 {
            break;
        }
        let new_size = decoded_size + count as u64;
        if new_size > logical_size {
            return Err(StreamWriteError::Metadata(
                NupMetadataError::MainLogicalSizeMismatch,
            ));
        }
        copy_prefix(&mut header, decoded_size, &buffer[..count]);
        observe(decoded_size, &buffer[..count]);
        hasher.update(&buffer[..count]);
        writer
            .write_all(&buffer[..count])
            .map_err(StreamWriteError::Write)?;
        decoded_size = new_size;
        if cancelled.load(Ordering::Relaxed) {
            return Err(StreamWriteError::Cancelled);
        }
    }

    // Require exact consumption of `stored_size` and `logical_size` plus checksum match.
    if source.limit() != 0 {
        return Err(StreamWriteError::Metadata(
            NupMetadataError::MainTrailingData,
        ));
    }
    if decoded_size != logical_size {
        return Err(StreamWriteError::Metadata(
            NupMetadataError::MainLogicalSizeMismatch,
        ));
    }
    check_checksum(&decoder).map_err(|error| StreamWriteError::Metadata(error.for_main()))?;
    Ok(StreamedMain {
        header,
        logical_size: decoded_size,
        sha256: hasher.finalize().into(),
        blocks: decoder.blocks_decoded(),
    })
}

enum FrameReadError {
    Decoder(FrameDecoderError),
    Io(io::Error),
    BlockLimit(&'static str),
    BlockSizeLimit,
    ChecksumUnavailable,
    ChecksumMismatch,
}

impl FrameReadError {
    // Convert a block-level frame read error into a `main`-level metadata error.
    fn for_main(self) -> NupMetadataError {
        match self {
            Self::Decoder(error) => decoder_error(error),
            Self::BlockLimit(description) => NupMetadataError::MainVerificationLimit(description),
            Self::ChecksumMismatch => NupMetadataError::ZstdChecksumMismatch,
            other => NupMetadataError::CompressedMain(other.into_io()),
        }
    }

    // Convert a block-level frame read error into an `io::Error`.
    fn into_io(self) -> io::Error {
        match self {
            Self::Decoder(error) => io::Error::new(io::ErrorKind::InvalidData, error),
            Self::Io(error) => error,
            Self::BlockLimit(description) => {
                io::Error::new(io::ErrorKind::InvalidData, description)
            }
            Self::BlockSizeLimit => io::Error::new(
                io::ErrorKind::InvalidData,
                "block size exceeds the frame limit",
            ),
            Self::ChecksumUnavailable => io::Error::new(
                io::ErrorKind::InvalidData,
                "Zstandard checksum unavailable after full decode",
            ),
            Self::ChecksumMismatch => {
                io::Error::new(io::ErrorKind::InvalidData, "Zstandard checksum mismatch")
            }
        }
    }
}

// Pull up to `output.len()` decoded bytes from `decoder`, decoding at most one
// block per step while enforcing `block_limit` and optional `block_size_limit`.
fn read_frame_chunk(
    decoder: &mut FrameDecoder,
    source: &mut impl Read,
    output: &mut [u8],
    block_size_limit: Option<u64>,
    block_limit: usize,
    block_limit_description: &'static str,
) -> Result<usize, FrameReadError> {
    if output.is_empty() {
        return Ok(0);
    }
    loop {
        let count = decoder.read(output).map_err(FrameReadError::Io)?;
        if count != 0 || decoder.is_finished() {
            return Ok(count);
        }
        if decoder.blocks_decoded() >= block_limit {
            return Err(FrameReadError::BlockLimit(block_limit_description));
        }
        if let Some(limit) = block_size_limit {
            // The decoder bounds decoded blocks. Check the declared stored
            // block size against this frame's window before feeding the block.
            let mut header = [0; 4];
            source
                .read_exact(&mut header[..3])
                .map_err(FrameReadError::Io)?;
            if u64::from(u32::from_le_bytes(header) >> 3) > limit {
                return Err(FrameReadError::BlockSizeLimit);
            }
            let mut block = Cursor::new(&header[..3]).chain(&mut *source);
            decoder
                .decode_blocks(&mut block, BlockDecodingStrategy::UptoBlocks(1))
                .map_err(FrameReadError::Decoder)?;
        } else {
            decoder
                .decode_blocks(&mut *source, BlockDecodingStrategy::UptoBlocks(1))
                .map_err(FrameReadError::Decoder)?;
        }
    }
}

// Verify the optional RFC 8878 content checksum once a Zstandard frame finishes.
fn check_checksum(decoder: &FrameDecoder) -> Result<(), FrameReadError> {
    if let Some(expected) = decoder.get_checksum_from_data() {
        let actual = decoder
            .get_calculated_checksum()
            .ok_or(FrameReadError::ChecksumUnavailable)?;
        if actual != expected {
            return Err(FrameReadError::ChecksumMismatch);
        }
    }
    Ok(())
}

// The inner decoded table is discarded. This caps decompression work even when
// the table frame leaves its content size unspecified.
const TABLE_MAX_DECODED_BYTES: u64 = 1024 * 1024 * 1024;

pub(super) struct TableFrame<R> {
    source: Chain<Cursor<[u8; 6]>, R>,
    decoder: FrameDecoder,
    layer: &'static str,
    expected_size: Option<u64>,
    size_limit: u64,
    block_size_limit: u64,
    decoded: u64,
}

// Construct a tagged `InvalidData` error for nested `RESTBL` frame decoding.
fn table_error(layer: &str, error: impl std::fmt::Display) -> io::Error {
    io::Error::new(
        io::ErrorKind::InvalidData,
        format!("{layer} Zstandard frame: {error}"),
    )
}

impl<R: Read> TableFrame<R> {
    /// Initialize a bounded Zstandard reader for one `RESTBL` frame layer.
    ///
    /// Inspects the 6-byte frame prefix to validate standard Zstandard magic,
    /// checks that the reserved frame-header descriptor bit (`0x08`) is clear, checks any declared content size
    /// against `size_limit` and `expected_size`, and derives a per-block cap.
    pub(super) fn new(
        mut input: R,
        layer: &'static str,
        size_limit: u64,
        expected_size: Option<u64>,
    ) -> io::Result<Self> {
        let mut prefix = [0; 6];
        input
            .read_exact(&mut prefix)
            .map_err(|e| table_error(layer, e))?;
        if prefix[..4] != [0x28, 0xb5, 0x2f, 0xfd] || prefix[4] & 0x08 != 0 {
            return Err(table_error(
                layer,
                "invalid standard frame magic or reserved descriptor bit",
            ));
        }

        let mut source = Cursor::new(prefix).chain(input);
        let mut decoder = FrameDecoder::new();
        decoder.set_max_window_size(MAIN_VERIFY_MAX_WINDOW_BYTES);
        decoder
            .init(&mut source)
            .map_err(|e| table_error(layer, e))?;
        let declared_size = (prefix[4] & 0xe0 != 0).then(|| decoder.content_size());
        if let Some(size) = declared_size {
            if size > size_limit || expected_size.is_some_and(|expected| expected != size) {
                return Err(table_error(
                    layer,
                    "declared content size exceeds the limit or disagrees with the NUP record",
                ));
            }
        }
        let window = if prefix[4] & 0x20 != 0 {
            decoder.content_size()
        } else {
            let descriptor = u64::from(prefix[5]);
            let base = 1_u64 << (10 + (descriptor >> 3));
            base + (base / 8) * (descriptor & 7)
        };
        Ok(Self {
            source,
            decoder,
            layer,
            expected_size: expected_size.or(declared_size),
            size_limit,
            block_size_limit: window.min(128 * 1024),
            decoded: 0,
        })
    }

    /// Return the expected decoded size if known from the NUP record or frame header.
    pub(super) fn expected_size(&self) -> Option<u64> {
        self.expected_size
    }
}

impl<R: Read> Read for TableFrame<R> {
    // Decode bounded chunks from the table frame, enforcing total decoded size
    // and checking the frame checksum upon EOF.
    fn read(&mut self, output: &mut [u8]) -> io::Result<usize> {
        if output.is_empty() {
            return Ok(0);
        }
        let limit = self.expected_size.unwrap_or(self.size_limit);
        let request = output.len().min((limit - self.decoded + 1) as usize);
        let count = read_frame_chunk(
            &mut self.decoder,
            &mut self.source,
            &mut output[..request],
            Some(self.block_size_limit),
            MAIN_VERIFY_MAX_BLOCKS,
            "65,536 Zstandard block limit",
        )
        .map_err(|error| table_error(self.layer, error.into_io()))?;
        if self.decoded + count as u64 > limit {
            return Err(table_error(
                self.layer,
                "decoded content exceeds the expected size or output limit",
            ));
        }
        self.decoded += count as u64;
        if count == 0 {
            if self.expected_size.is_some_and(|size| self.decoded != size) {
                return Err(table_error(
                    self.layer,
                    "decoded content does not match the expected size",
                ));
            }
            check_checksum(&self.decoder)
                .map_err(|error| table_error(self.layer, error.into_io()))?;
        }
        Ok(count)
    }
}

struct HashedRecord<R> {
    source: R,
    hasher: Sha256,
    length: u64,
}

impl<R: Read> Read for HashedRecord<R> {
    // Pass reads through while updating the running SHA-256 digest and byte counter.
    fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
        let count = self.source.read(buffer)?;
        self.hasher.update(&buffer[..count]);
        self.length += count as u64;
        Ok(count)
    }
}

// Wrap `source` in a SHA-256 hashing reader, decode one inner `RESTBL`
// Zstandard frame under `size_limit`, reject trailing inner bytes, and return
// `(compressed_bytes, sha256, result)`.
fn verify_resource_table_frame<R: Read, T>(
    source: R,
    size_limit: u64,
    consume: impl FnOnce(&mut TableFrame<&mut HashedRecord<R>>) -> Result<T, NupMetadataError>,
) -> Result<(u64, [u8; 32], T), NupMetadataError> {
    let mut record = HashedRecord {
        source,
        hasher: Sha256::new(),
        length: 0,
    };
    let mut frame = TableFrame::new(&mut record, "inner", size_limit, None)
        .map_err(NupMetadataError::ResourceTableFrame)?;
    let result = consume(&mut frame)?;
    drop(frame);
    if record
        .read(&mut [0])
        .map_err(NupMetadataError::ResourceTableFrame)?
        != 0
    {
        return Err(NupMetadataError::ResourceTableInnerTrailingData);
    }
    Ok((record.length, record.hasher.finalize().into(), result))
}

/// Verify and discard a compressed inner `RESTBL` stream up to 1 GiB decoded bytes.
pub(super) fn verify_resource_table_inner(
    source: impl Read,
) -> Result<(u64, [u8; 32], u64), NupMetadataError> {
    verify_resource_table_frame(source, TABLE_MAX_DECODED_BYTES, |frame| {
        io::copy(frame, &mut io::sink()).map_err(NupMetadataError::ResourceTableFrame)
    })
}

/// Decode and structurally validate a compressed inner `RESTBL` stream against
/// `required`, returning `(compressed_bytes, sha256, summary)`.
pub(super) fn verify_resource_table_inner_contents(
    source: impl Read,
    required: Vec<resource_table::RequiredAsset<'_>>,
) -> Result<(u64, [u8; 32], ResourceTableContentsSummary), NupMetadataError> {
    verify_resource_table_frame(source, RESOURCE_TABLE_CONTENT_MAX_BYTES, |frame| {
        let declared = frame.expected_size();
        resource_table::verify_stream(
            frame,
            declared,
            required,
            NupMetadataError::ResourceTableFrame,
        )
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use ruzstd::encoding::{compress_to_vec, CompressionLevel};

    #[test]
    fn stream_zstd_to_writer_decodes_hashes_and_cancels_mid_stream() {
        let mut payload = Vec::with_capacity(220 * 1024);
        for index in 0..payload.capacity() {
            payload.push(((index.wrapping_mul(31) ^ (index >> 4)) & 0xff) as u8);
        }
        let frame = compress_to_vec(payload.as_slice(), CompressionLevel::Fastest);
        let mut out = Vec::new();
        let cancel = AtomicBool::new(false);
        let streamed = stream_zstd_to_writer(
            &mut Cursor::new(&frame),
            &mut out,
            frame.len() as u64,
            payload.len() as u64,
            1024,
            "test block limit",
            &cancel,
            |_, _| {},
        );
        let streamed = match streamed {
            Ok(result) => result,
            Err(_) => panic!("expected successful decode"),
        };
        assert_eq!(out, payload);
        assert_eq!(streamed.logical_size, payload.len() as u64);
        assert_eq!(streamed.sha256[..], Sha256::digest(&payload)[..]);

        struct CancelOnSecondChunk<'a> {
            inner: Vec<u8>,
            writes: usize,
            cancel: &'a AtomicBool,
        }
        impl Write for CancelOnSecondChunk<'_> {
            fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
                self.writes += 1;
                self.inner.extend_from_slice(buf);
                if self.writes >= 2 {
                    self.cancel.store(true, Ordering::Relaxed);
                }
                Ok(buf.len())
            }
            fn flush(&mut self) -> io::Result<()> {
                Ok(())
            }
        }

        let cancel = AtomicBool::new(false);
        let mut sink = CancelOnSecondChunk {
            inner: Vec::new(),
            writes: 0,
            cancel: &cancel,
        };
        let result = stream_zstd_to_writer(
            &mut Cursor::new(&frame),
            &mut sink,
            frame.len() as u64,
            payload.len() as u64,
            1024,
            "test block limit",
            &cancel,
            |_, _| {},
        );
        assert!(matches!(result, Err(StreamWriteError::Cancelled)));
        assert!(sink.inner.len() < payload.len());
    }

    #[test]
    fn stream_zstd_to_writer_rejects_trailing_data_and_bad_size() {
        let payload = b"hello zstd writer".repeat(16);
        let mut frame = compress_to_vec(payload.as_slice(), CompressionLevel::Fastest);
        frame.extend_from_slice(&[0u8; 4]);
        let cancel = AtomicBool::new(false);
        let mut out = Vec::new();
        let err = stream_zstd_to_writer(
            &mut Cursor::new(&frame),
            &mut out,
            frame.len() as u64,
            payload.len() as u64,
            1024,
            "test block limit",
            &cancel,
            |_, _| {},
        );
        assert!(matches!(
            err,
            Err(StreamWriteError::Metadata(
                NupMetadataError::MainTrailingData
            ))
        ));

        let valid = compress_to_vec(payload.as_slice(), CompressionLevel::Fastest);
        let err = stream_zstd_to_writer(
            &mut Cursor::new(&valid),
            &mut Vec::new(),
            valid.len() as u64,
            payload.len() as u64 + 1,
            1024,
            "test block limit",
            &cancel,
            |_, _| {},
        );
        assert!(matches!(
            err,
            Err(StreamWriteError::Metadata(
                NupMetadataError::MainLogicalSizeMismatch
            ))
        ));
    }
}
