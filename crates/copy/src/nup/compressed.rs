use super::{NupMetadataError, NSO_HEADER_BYTES};
use ruzstd::decoding::{errors::FrameDecoderError, BlockDecodingStrategy, FrameDecoder};
use std::io::{self, Read};

const MAX_PREFIX_INPUT: u64 = 16 * 1024 * 1024;
const MAX_PREFIX_WINDOW: u64 = 64 * 1024 * 1024;
const MAX_PREFIX_BLOCKS: usize = 1024;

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
