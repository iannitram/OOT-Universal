//! One-pass acceptance of a NUP and the unforgeable [`AcceptedCopy`] token.
//!
//! [`accept_nup`] checks the TOC once and runs title selection, the selected
//! ExeFS (every module, the main build ID and the mandatory `main.npdm`) and
//! the selected `RESTBL` on that one snapshot. A second, different TOC can
//! therefore never influence the result.

use super::{compressed, read_checked_toc_snapshot, selected_update};
use super::{
    resource_table, verify_exefs_in_snapshot, verify_resource_table_in_snapshot, NupMainIdentity,
    NupMetadataError, NupUpdate, ResourceTableContentsSummary, ROMFS_TABLE_NAME,
};
use sha2::{Digest, Sha256};
use std::io::{Read, Seek};

const DIGEST_DOMAIN: &[u8] = b"OOT-Universal accepted copy v1\0";

/// Which selected directory an accepted record belongs to.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
pub enum AcceptedArea {
    ExeFs,
    RomFs,
}

/// One verified file record: its name, sizes and SHA-256 from the NUP record.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AcceptedRecord {
    pub area: AcceptedArea,
    pub name: String,
    pub logical_size: u64,
    pub stored_size: u64,
    pub sha256: [u8; 32],
}

/// Proof that one NUP was accepted in a single pass.
///
/// The private field and the lack of any public constructor mean the only way
/// to obtain one is [`accept_nup`]. It records the checked TOC digest and
/// package size, the selected update, the verified main identity, every
/// verified ExeFS and `RESTBL` record, and a canonical digest over all of
/// them, plus the sorted, de-duplicated required asset paths that the `RESTBL`
/// was checked against. It does not cover other RomFS assets.
///
/// The doctests below each fail for exactly one reason: the private field.
/// The control compiles, so the failing ones cannot be failing for a typo.
///
/// ```
/// fn control(c: oot_copy::nup::AcceptedCopy) -> [u8; 32] {
///     c.accepted_digest()
/// }
/// ```
///
/// ```compile_fail,E0616
/// fn read_private(c: oot_copy::nup::AcceptedCopy) {
///     let _ = c._private;
/// }
/// ```
///
/// ```compile_fail,E0616
/// fn forge_digest(mut c: oot_copy::nup::AcceptedCopy) {
///     c.accepted_digest = [0; 32];
/// }
/// ```
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct AcceptedCopy {
    toc_sha256: [u8; 32],
    package_size: u64,
    update: NupUpdate,
    identity: NupMainIdentity,
    records: Vec<AcceptedRecord>,
    resource_table: ResourceTableContentsSummary,
    required_assets: Vec<String>,
    accepted_digest: [u8; 32],
    _private: (),
}

impl AcceptedCopy {
    /// SHA-256 of the one TOC snapshot every check ran against.
    pub fn toc_sha256(&self) -> [u8; 32] {
        self.toc_sha256
    }

    /// Physical size of the accepted package in bytes.
    pub fn package_size(&self) -> u64 {
        self.package_size
    }

    /// The selected supported update.
    pub fn update(&self) -> NupUpdate {
        self.update
    }

    /// The verified supported program, update and main build ID.
    pub fn identity(&self) -> NupMainIdentity {
        self.identity
    }

    /// Verified records, sorted by area then name.
    pub fn records(&self) -> &[AcceptedRecord] {
        &self.records
    }

    /// Census of the verified `RESTBL` contents.
    pub fn resource_table(&self) -> ResourceTableContentsSummary {
        self.resource_table
    }

    /// The required asset paths the `RESTBL` was verified to list, sorted and
    /// de-duplicated. Empty means the asset gate was not asked to check any.
    pub fn required_assets(&self) -> &[String] {
        &self.required_assets
    }

    /// Canonical SHA-256 over every other field of this token.
    pub fn accepted_digest(&self) -> [u8; 32] {
        self.accepted_digest
    }
}

/// Accepts a NUP in one pass over one checked TOC snapshot.
///
/// Selects the exact supported update, verifies every selected ExeFS module
/// (including the main build ID) and the mandatory `main.npdm`, then verifies
/// the selected `RESTBL` and that it lists `required_assets`. Any failure
/// returns the underlying error and no token. Other RomFS assets are not read.
pub fn accept_nup<R: Read + Seek>(
    reader: &mut R,
    required_assets: &[&str],
) -> Result<AcceptedCopy, NupMetadataError> {
    let required = resource_table::prepare_required_assets(required_assets)?;
    let mut checked_assets: Vec<String> = required_assets.iter().map(|p| (*p).to_owned()).collect();
    checked_assets.sort();
    checked_assets.dedup();
    let snapshot = read_checked_toc_snapshot(reader)?;
    let update = selected_update(&snapshot.toc, &snapshot.layout)?;
    let (exefs, modules) = verify_exefs_in_snapshot(reader, &snapshot, update)?;
    if !exefs.npdm_validated {
        return Err(NupMetadataError::MissingNpdm);
    }
    let (table, table_sha256, contents) =
        verify_resource_table_in_snapshot(reader, &snapshot, update, |source| {
            compressed::verify_resource_table_inner_contents(source, required)
        })?;

    let mut records: Vec<AcceptedRecord> = modules
        .into_iter()
        .map(|(name, record)| AcceptedRecord {
            area: AcceptedArea::ExeFs,
            // Names were validated as ASCII by the ExeFS check.
            name: String::from_utf8_lossy(&name).into_owned(),
            logical_size: record.logical_size,
            stored_size: record.stored_size,
            sha256: record.sha256,
        })
        .collect();
    records.push(AcceptedRecord {
        area: AcceptedArea::RomFs,
        name: String::from_utf8_lossy(ROMFS_TABLE_NAME).into_owned(),
        logical_size: table.logical_size,
        stored_size: table.stored_size,
        sha256: table_sha256,
    });
    records.sort_by(|a, b| (a.area, &a.name).cmp(&(b.area, &b.name)));

    let accepted_digest = canonical_digest(
        &snapshot.toc_sha256,
        snapshot.physical_size,
        update,
        exefs.identity.build_id,
        &records,
        &contents,
        &checked_assets,
    );
    Ok(AcceptedCopy {
        toc_sha256: snapshot.toc_sha256,
        package_size: snapshot.physical_size,
        update,
        identity: exefs.identity,
        records,
        resource_table: contents,
        required_assets: checked_assets,
        accepted_digest,
        _private: (),
    })
}

fn canonical_digest(
    toc_sha256: &[u8; 32],
    package_size: u64,
    update: NupUpdate,
    build_id: [u8; 4],
    records: &[AcceptedRecord],
    table: &ResourceTableContentsSummary,
    required_assets: &[String],
) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(DIGEST_DOMAIN);
    hash.update(toc_sha256);
    hash.update(package_size.to_le_bytes());
    hash.update(update.program_id.to_le_bytes());
    for value in [
        update.version,
        update.title_index,
        update.root_directory,
        update.exefs_directory,
        update.romfs_directory,
    ] {
        hash.update(value.to_le_bytes());
    }
    hash.update(build_id);
    for value in [
        table.version,
        table.string_block_size,
        table.crc_entry_count,
        table.name_entry_count,
    ] {
        hash.update(value.to_le_bytes());
    }
    hash.update(table.decoded_bytes.to_le_bytes());
    hash.update((required_assets.len() as u64).to_le_bytes());
    for path in required_assets {
        hash.update((path.len() as u64).to_le_bytes());
        hash.update(path.as_bytes());
    }
    hash.update((records.len() as u64).to_le_bytes());
    for record in records {
        hash.update([record.area as u8]);
        hash.update((record.name.len() as u64).to_le_bytes());
        hash.update(record.name.as_bytes());
        hash.update(record.logical_size.to_le_bytes());
        hash.update(record.stored_size.to_le_bytes());
        hash.update(record.sha256);
    }
    hash.finalize().into()
}
