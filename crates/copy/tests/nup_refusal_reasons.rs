use oot_contracts::setup_progress::CopyRefusalReason;
use oot_copy::nup::NupMetadataError;
use std::io;

#[test]
fn every_nup_metadata_error_maps_to_expected_refusal_reason() {
    let io_err = || io::Error::other("synthetic io error");
    let cases = [
        (NupMetadataError::Io(io_err()), CopyRefusalReason::Damaged),
        (
            NupMetadataError::Invalid("expected a NUP v1 header"),
            CopyRefusalReason::WrongGame,
        ),
        (
            NupMetadataError::Invalid("inconsistent file, TOC or payload bounds"),
            CopyRefusalReason::Damaged,
        ),
        (NupMetadataError::TocTooLarge, CopyRefusalReason::Damaged),
        (NupMetadataError::DigestMismatch, CopyRefusalReason::Damaged),
        (
            NupMetadataError::MissingUpdate,
            CopyRefusalReason::WrongUpdate,
        ),
        (
            NupMetadataError::DuplicateUpdate,
            CopyRefusalReason::WrongUpdate,
        ),
        (NupMetadataError::MissingMain, CopyRefusalReason::Incomplete),
        (NupMetadataError::DuplicateMain, CopyRefusalReason::Damaged),
        (
            NupMetadataError::UnsupportedCodec { codec: 9 },
            CopyRefusalReason::Damaged,
        ),
        (
            NupMetadataError::UnsupportedResourceTableCodec { codec: 9 },
            CopyRefusalReason::Damaged,
        ),
        (
            NupMetadataError::CompressedMain(io_err()),
            CopyRefusalReason::Damaged,
        ),
        (
            NupMetadataError::CompressedPrefix(io_err()),
            CopyRefusalReason::Damaged,
        ),
        (
            NupMetadataError::CompressedPrefixLimit("prefix"),
            CopyRefusalReason::Damaged,
        ),
        (
            NupMetadataError::MainVerificationLimit("main"),
            CopyRefusalReason::Damaged,
        ),
        (
            NupMetadataError::ShortCompressedPrefix,
            CopyRefusalReason::Damaged,
        ),
        (
            NupMetadataError::ShortCompressedMainHeader,
            CopyRefusalReason::Damaged,
        ),
        (
            NupMetadataError::MainDigestMismatch,
            CopyRefusalReason::Damaged,
        ),
        (
            NupMetadataError::MainTrailingData,
            CopyRefusalReason::Damaged,
        ),
        (
            NupMetadataError::MainLogicalSizeMismatch,
            CopyRefusalReason::Damaged,
        ),
        (
            NupMetadataError::ZstdChecksumMismatch,
            CopyRefusalReason::Damaged,
        ),
        (
            NupMetadataError::ResourceTableLimit("table"),
            CopyRefusalReason::Damaged,
        ),
        (
            NupMetadataError::ResourceTableSizeMismatch,
            CopyRefusalReason::Damaged,
        ),
        (
            NupMetadataError::ResourceTableDigestMismatch,
            CopyRefusalReason::Damaged,
        ),
        (
            NupMetadataError::ResourceTableOuterTrailingData,
            CopyRefusalReason::Damaged,
        ),
        (
            NupMetadataError::ResourceTableInnerTrailingData,
            CopyRefusalReason::Damaged,
        ),
        (
            NupMetadataError::ResourceTableFrame(io_err()),
            CopyRefusalReason::Damaged,
        ),
        (
            NupMetadataError::ResourceTableInvalidHeader("hdr"),
            CopyRefusalReason::Damaged,
        ),
        (
            NupMetadataError::UnsupportedResourceTableVersion { version: 2 },
            CopyRefusalReason::WrongBuild,
        ),
        (
            NupMetadataError::ResourceTableContentLimit("entries"),
            CopyRefusalReason::Damaged,
        ),
        (
            NupMetadataError::ResourceTableInvalidEntry("entry"),
            CopyRefusalReason::Damaged,
        ),
        (
            NupMetadataError::ResourceTableInvalidPath,
            CopyRefusalReason::Damaged,
        ),
        (
            NupMetadataError::ResourceTableDuplicateEntry,
            CopyRefusalReason::Damaged,
        ),
        (
            NupMetadataError::MissingRequiredResourceAsset,
            CopyRefusalReason::Incomplete,
        ),
        (
            NupMetadataError::MissingResourceTable,
            CopyRefusalReason::Incomplete,
        ),
        (
            NupMetadataError::DuplicateResourceTable,
            CopyRefusalReason::Damaged,
        ),
        (
            NupMetadataError::InvalidNsoMagic(*b"NOPE"),
            CopyRefusalReason::WrongBuild,
        ),
        (
            NupMetadataError::InvalidExeFsModuleMagic(*b"NOPE"),
            CopyRefusalReason::WrongBuild,
        ),
        (
            NupMetadataError::UnsupportedBuildId(*b"BAD!"),
            CopyRefusalReason::WrongBuild,
        ),
        (
            NupMetadataError::ExeFsModuleLimit,
            CopyRefusalReason::Damaged,
        ),
        (
            NupMetadataError::ExeFsInvalidName,
            CopyRefusalReason::Damaged,
        ),
        (
            NupMetadataError::ExeFsDuplicateName,
            CopyRefusalReason::Damaged,
        ),
        (
            NupMetadataError::ExeFsUnsafeRecord,
            CopyRefusalReason::Damaged,
        ),
        (
            NupMetadataError::ExeFsPrefixLimit,
            CopyRefusalReason::Damaged,
        ),
        (
            NupMetadataError::RomFsAssetLimit("limit"),
            CopyRefusalReason::Damaged,
        ),
        (
            NupMetadataError::RomFsAssetInvalidPath,
            CopyRefusalReason::Damaged,
        ),
        (
            NupMetadataError::RomFsAssetDuplicateRequest,
            CopyRefusalReason::Damaged,
        ),
        (
            NupMetadataError::RomFsAssetPathCollision,
            CopyRefusalReason::Damaged,
        ),
        (
            NupMetadataError::RomFsAssetMissing,
            CopyRefusalReason::Incomplete,
        ),
        (
            NupMetadataError::RomFsAssetAmbiguous,
            CopyRefusalReason::Damaged,
        ),
        (
            NupMetadataError::RomFsAssetUnsafeRecord,
            CopyRefusalReason::Damaged,
        ),
        (
            NupMetadataError::RomFsAssetSizeMismatch,
            CopyRefusalReason::Damaged,
        ),
        (
            NupMetadataError::RomFsAssetDigestMismatch,
            CopyRefusalReason::Damaged,
        ),
        (
            NupMetadataError::RomFsAssetFrame(io_err()),
            CopyRefusalReason::Damaged,
        ),
        (NupMetadataError::MissingNpdm, CopyRefusalReason::Incomplete),
        (NupMetadataError::DuplicateNpdm, CopyRefusalReason::Damaged),
        (
            NupMetadataError::NpdmLimit("limit"),
            CopyRefusalReason::Damaged,
        ),
        (
            NupMetadataError::NpdmDigestMismatch,
            CopyRefusalReason::Damaged,
        ),
        (
            NupMetadataError::NpdmInvalid("bad"),
            CopyRefusalReason::Damaged,
        ),
        (
            NupMetadataError::SourceNotRegular,
            CopyRefusalReason::FileChanged,
        ),
        (
            NupMetadataError::SourceChanged,
            CopyRefusalReason::FileChanged,
        ),
    ];

    assert_eq!(cases.len(), 61);
    for (err, expected) in cases {
        assert_eq!(err.refusal_reason(), expected, "{err:?}");
        assert_eq!(CopyRefusalReason::from(&err), expected, "{err:?}");
    }
}
