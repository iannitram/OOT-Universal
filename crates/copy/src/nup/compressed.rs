use super::{
    copy_prefix, NupMetadataError, StreamedMain, MAIN_VERIFY_BUFFER_BYTES, MAIN_VERIFY_MAX_BLOCKS,
    MAIN_VERIFY_MAX_WINDOW_BYTES, NSO_HEADER_BYTES,
};
use ruzstd::decoding::{errors::FrameDecoderError, BlockDecodingStrategy, FrameDecoder};
use sha2::{Digest, Sha256};
use std::io::{self, Read};

const MAX_PREFIX_INPUT: u64 = 16 * 1024 * 1024;
const MAX_PREFIX_WINDOW: u64 = 64 * 1024 * 1024;
const MAX_PREFIX_BLOCKS: usize = 1024;

fn decoder_error(error: FrameDecoderError) -> NupMetadataError {
    match error {
        FrameDecoderError::WindowSizeTooBig { .. } => {
            NupMetadataError::MainVerificationLimit("64 MiB decoder window")
        }
        other => NupMetadataError::CompressedMain(io::Error::other(other)),
    }
}

pub(super) fn read_header(
    source: impl Read,
    stored_size: u64,
    logical_size: u64,
    header: &mut [u8; NSO_HEADER_BYTES],
) -> Result<(), NupMetadataError> {
    let mut source = source.take(stored_size.min(MAX_PREFIX_INPUT));
    let mut decoder = FrameDecoder::new();
    decoder.set_max_window_size(MAX_PREFIX_WINDOW);
    decoder.init(&mut source).map_err(|error| match error {
        FrameDecoderError::WindowSizeTooBig { .. } => {
            NupMetadataError::CompressedPrefixLimit("64 MiB decoder window")
        }
        _ => NupMetadataError::CompressedMain(io::Error::other(error)),
    })?;
    let declared_size = decoder.content_size();
    if declared_size != 0 && declared_size != logical_size {
        return Err(NupMetadataError::Invalid(
            "compressed main frame size disagrees with the file record",
        ));
    }

    let mut received = 0;
    for _ in 0..MAX_PREFIX_BLOCKS {
        if let Err(error) = decoder.decode_blocks(&mut source, BlockDecodingStrategy::UptoBlocks(1))
        {
            if source.limit() == 0 && stored_size > MAX_PREFIX_INPUT {
                return Err(NupMetadataError::CompressedPrefixLimit("16 MiB input"));
            }
            return Err(NupMetadataError::CompressedMain(io::Error::other(error)));
        }
        received += decoder
            .read(&mut header[received..])
            .map_err(NupMetadataError::CompressedMain)?;
        if received == header.len() {
            return Ok(());
        }
        if decoder.is_finished() {
            return Err(NupMetadataError::ShortCompressedMainHeader);
        }
    }
    Err(NupMetadataError::CompressedPrefixLimit(
        "1,024 Zstandard blocks",
    ))
}

pub(super) fn verify_main<R: Read>(
    reader: &mut R,
    stored_size: u64,
    logical_size: u64,
) -> Result<StreamedMain, NupMetadataError> {
    let mut source = reader.take(stored_size);
    let mut decoder = FrameDecoder::new();
    decoder.set_max_window_size(MAIN_VERIFY_MAX_WINDOW_BYTES);
    decoder.init(&mut source).map_err(decoder_error)?;
    let declared_size = decoder.content_size();
    if declared_size != 0 && declared_size != logical_size {
        return Err(NupMetadataError::MainLogicalSizeMismatch);
    }

    let mut hasher = Sha256::new();
    let mut header = [0; NSO_HEADER_BYTES];
    let mut buffer = [0; MAIN_VERIFY_BUFFER_BYTES];
    let mut decoded_size = 0u64;
    while !decoder.is_finished() {
        if decoder.blocks_decoded() >= MAIN_VERIFY_MAX_BLOCKS {
            return Err(NupMetadataError::MainVerificationLimit(
                "65,536 Zstandard blocks",
            ));
        }
        decoder
            .decode_blocks(&mut source, BlockDecodingStrategy::UptoBlocks(1))
            .map_err(decoder_error)?;

        loop {
            let remaining = logical_size.saturating_sub(decoded_size);
            let request = usize::try_from(remaining.saturating_add(1))
                .unwrap_or(usize::MAX)
                .min(buffer.len());
            let count = decoder
                .read(&mut buffer[..request])
                .map_err(NupMetadataError::CompressedMain)?;
            if count == 0 {
                break;
            }
            let new_size = decoded_size + count as u64;
            if new_size > logical_size {
                return Err(NupMetadataError::MainLogicalSizeMismatch);
            }
            copy_prefix(&mut header, decoded_size, &buffer[..count]);
            hasher.update(&buffer[..count]);
            decoded_size = new_size;
        }
    }

    if source.limit() != 0 {
        return Err(NupMetadataError::MainTrailingData);
    }
    if decoded_size != logical_size {
        return Err(NupMetadataError::MainLogicalSizeMismatch);
    }
    if let Some(expected) = decoder.get_checksum_from_data() {
        let actual = decoder
            .get_calculated_checksum()
            .ok_or(NupMetadataError::CompressedMain(io::Error::other(
                "Zstandard checksum unavailable after full decode",
            )))?;
        if actual != expected {
            return Err(NupMetadataError::ZstdChecksumMismatch);
        }
    }
    Ok(StreamedMain {
        header,
        logical_size: decoded_size,
        sha256: hasher.finalize().into(),
    })
}
