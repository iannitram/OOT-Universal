// SPDX-License-Identifier: MIT
#![forbid(unsafe_code)]
#![deny(missing_docs)]
// Copyright (c) 2026 seedds
// Adapted from enjoyerofslop/droidplay-core dm/android/spv_shx.h at
// 8115593e8a7f9ebfa0659008a1accadb9c79a8e9 / f9c4792d9a86ba67381562739c069f40d037943f.
// See licenses/droidplay-core-MIT.txt.
//! Bounded SPIR-V subgroup-shuffle to `ShuffleXor` rewrite pass for Qualcomm
//! `libllvm-qgl.so` compatibility.
//!
//! Qualcomm's shader compiler in `V@07xx` proprietary Vulkan drivers (`libllvm-qgl.so`)
//! crashes during pipeline compilation when lowering `OpGroupNonUniformShuffle`.
//! Because `lane ^ (lane ^ index) == index` holds for every lane and every target
//! index (including butterfly `lane ^ mask`, shift-up, shift-down, and arbitrary
//! indexed shuffles), replacing each `OpGroupNonUniformShuffle %T %res %scope %val %idx`
//! with:
//! 1. `OpLoad %uint %lane_val %subgroup_local_invocation_id_var` (4 words),
//! 2. `OpBitwiseXor %uint %xor_mask %lane_val %idx` (5 words), and
//! 3. `OpGroupNonUniformShuffleXor %T %res %scope %val %xor_mask` (6 words)
//!    preserves identical lane semantics while avoiding the `libllvm-qgl.so` fault.
//!
//! Modules without `OpGroupNonUniformShuffle`, without a `BuiltIn SubgroupLocalInvocationId`
//! `Input` variable, without `OpTypeInt 32 0`, or with malformed SPIR-V headers/framing
//! are returned completely unchanged without panicking.

use std::borrow::Cow;

/// SPIR-V little-endian module magic number (`0x07230203`).
pub const SPIRV_MAGIC_NUMBER: u32 = 0x0723_0203;

/// Word length of the fixed SPIR-V module header (`magic`, `version`, `generator`, `bound`, `schema`).
pub const SPIRV_HEADER_WORDS: usize = 5;

/// Net words added per rewritten `OpGroupNonUniformShuffle` site (`SPV_SHX_SITE = 9`:
/// 4 words for `OpLoad` + 5 words for `OpBitwiseXor`).
pub const WORDS_ADDED_PER_SHUFFLE_SITE: usize = 9;

/// Hard upper bound (`1,048,576` words = `4 MiB`) on input SPIR-V module size.
pub const MAX_SPIRV_MODULE_WORDS: usize = 1_048_576;

/// PCI / Vulkan vendor identifier for Qualcomm (`0x5143`).
pub const QUALCOMM_VENDOR_ID: u32 = 0x5143;

/// SPIR-V `OpTypeInt` opcode (`21`).
pub const OP_TYPE_INT: u16 = 21;

/// SPIR-V `OpFunction` opcode (`54`).
pub const OP_FUNCTION: u16 = 54;

/// SPIR-V `OpFunctionEnd` opcode (`56`).
pub const OP_FUNCTION_END: u16 = 56;

/// SPIR-V `OpVariable` opcode (`59`).
pub const OP_VARIABLE: u16 = 59;

/// SPIR-V `OpLoad` opcode (`61`).
pub const OP_LOAD: u16 = 61;

/// SPIR-V `OpDecorate` opcode (`71`).
pub const OP_DECORATE: u16 = 71;

/// SPIR-V `OpBitwiseXor` opcode (`198`).
pub const OP_BITWISE_XOR: u16 = 198;

/// SPIR-V `OpGroupNonUniformShuffle` opcode (`345`).
pub const OP_GROUP_NON_UNIFORM_SHUFFLE: u16 = 345;

/// SPIR-V `OpGroupNonUniformShuffleXor` opcode (`346`).
pub const OP_GROUP_NON_UNIFORM_SHUFFLE_XOR: u16 = 346;

/// SPIR-V `Decoration::BuiltIn` enumerant (`11`).
pub const DECORATION_BUILTIN: u32 = 11;

/// SPIR-V `BuiltIn::SubgroupLocalInvocationId` enumerant (`41`).
pub const BUILTIN_SUBGROUP_LOCAL_INVOCATION_ID: u32 = 41;

/// SPIR-V `StorageClass::Input` enumerant (`1`).
pub const STORAGE_CLASS_INPUT: u32 = 1;

/// Summary of a SPIR-V module preflight scan before rewriting.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpirvShuffleAnalysis {
    /// Whether the word stream is a well-framed SPIR-V module within [`MAX_SPIRV_MODULE_WORDS`].
    pub valid_module: bool,
    /// Number of `OpGroupNonUniformShuffle` (`op == 345, len == 6`) sites found inside functions.
    pub shuffle_sites: usize,
    /// Discovered 32-bit unsigned integer type ID (`OpTypeInt %id 32 0`), if present.
    pub uint32_type_id: Option<u32>,
    /// Discovered `Input` variable ID decorated with `BuiltIn SubgroupLocalInvocationId`, if present.
    pub subgroup_lane_var_id: Option<u32>,
}

impl SpirvShuffleAnalysis {
    /// Returns `true` when the module is valid, contains at least one shuffle site,
    /// and defines both `OpTypeInt 32 0` and `SubgroupLocalInvocationId`.
    pub fn is_rewritable(&self) -> bool {
        self.valid_module
            && self.shuffle_sites > 0
            && self.uint32_type_id.is_some()
            && self.subgroup_lane_var_id.is_some()
    }
}

/// Result of running [`rewrite_spirv_shuffles_to_xor`] on a `&[u32]` module slice.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SpirvShuffleRewrite<'a> {
    /// Output SPIR-V words: borrowed unchanged input when `rewritten_sites == 0`,
    /// or newly allocated rewritten module when `rewritten_sites > 0`.
    pub words: Cow<'a, [u32]>,
    /// Number of `OpGroupNonUniformShuffle` instructions rewritten to `OpGroupNonUniformShuffleXor`.
    pub rewritten_sites: usize,
}

/// Returns `true` if a Vulkan driver matches Qualcomm's affected `libllvm-qgl.so`
/// family (`vendor_id == 0x5143`, `V@07xx` proprietary driver series or unspecified driver string).
pub fn qualcomm_driver_needs_shuffle_xor(vendor_id: u32, driver_info: Option<&str>) -> bool {
    if vendor_id != QUALCOMM_VENDOR_ID {
        return false;
    }
    let Some(info) = driver_info else {
        return true;
    };
    if contains_ascii_ci(info, "turnip") || contains_ascii_ci(info, "mesa") {
        return false;
    }
    if let Some(pos) = find_ascii_ci(info, "v@0") {
        let digits = &info.as_bytes()[pos + 3..];
        if let Some(&major_hundreds) = digits.first() {
            return major_hundreds == b'7';
        }
    }
    true
}

/// Counts `OpGroupNonUniformShuffle` instructions in `words`, matching `spv_shx_count`
/// in `spv_shx.h`. Returns `0` for malformed, oversized, or non-SPIR-V buffers.
pub fn count_spirv_shuffles(words: &[u32]) -> usize {
    analyze_spirv_shuffles(words).shuffle_sites
}

/// Validates SPIR-V header/instruction framing and locates `OpTypeInt 32 0`,
/// `BuiltIn SubgroupLocalInvocationId`, and eligible `OpGroupNonUniformShuffle` sites.
pub fn analyze_spirv_shuffles(words: &[u32]) -> SpirvShuffleAnalysis {
    let invalid = SpirvShuffleAnalysis {
        valid_module: false,
        shuffle_sites: 0,
        uint32_type_id: None,
        subgroup_lane_var_id: None,
    };

    if words.len() < SPIRV_HEADER_WORDS
        || words.len() > MAX_SPIRV_MODULE_WORDS
        || words[0] != SPIRV_MAGIC_NUMBER
        || words[3] == 0
    {
        return invalid;
    }

    let bound = words[3];
    let mut lane_decorated_ids: Vec<u32> = Vec::new();
    let mut lane_var: Option<u32> = None;
    let mut uint32_type: Option<u32> = None;
    let mut shuffle_sites: usize = 0;
    let mut inside_function = false;

    let mut idx = SPIRV_HEADER_WORDS;
    while idx < words.len() {
        let header_word = words[idx];
        let word_count = (header_word >> 16) as usize;
        let opcode = (header_word & 0xffff) as u16;
        if word_count == 0 || word_count > words.len() - idx {
            return invalid;
        }
        let inst = &words[idx..idx + word_count];

        match opcode {
            OP_DECORATE => {
                if word_count >= 4
                    && inst[2] == DECORATION_BUILTIN
                    && inst[3] == BUILTIN_SUBGROUP_LOCAL_INVOCATION_ID
                {
                    if inst[1] == 0 || inst[1] >= bound {
                        return invalid;
                    }
                    if !lane_decorated_ids.contains(&inst[1]) {
                        lane_decorated_ids.push(inst[1]);
                    }
                }
            }
            OP_TYPE_INT => {
                if word_count != 4 {
                    return invalid;
                }
                if inst[2] == 32 && inst[3] == 0 && uint32_type.is_none() {
                    if inst[1] == 0 || inst[1] >= bound {
                        return invalid;
                    }
                    uint32_type = Some(inst[1]);
                }
            }
            OP_VARIABLE => {
                if word_count < 4 {
                    return invalid;
                }
                if inst[3] == STORAGE_CLASS_INPUT
                    && lane_decorated_ids.contains(&inst[2])
                    && lane_var.is_none()
                {
                    if inst[2] == 0 || inst[2] >= bound {
                        return invalid;
                    }
                    lane_var = Some(inst[2]);
                }
            }
            OP_FUNCTION => {
                if word_count != 5 || inside_function {
                    return invalid;
                }
                inside_function = true;
            }
            OP_FUNCTION_END => {
                if word_count != 1 || !inside_function {
                    return invalid;
                }
                inside_function = false;
            }
            OP_GROUP_NON_UNIFORM_SHUFFLE => {
                if word_count != 6 || !inside_function {
                    return invalid;
                }
                if inst[1] == 0
                    || inst[1] >= bound
                    || inst[2] == 0
                    || inst[2] >= bound
                    || inst[3] == 0
                    || inst[3] >= bound
                    || inst[4] == 0
                    || inst[4] >= bound
                    || inst[5] == 0
                    || inst[5] >= bound
                {
                    return invalid;
                }
                shuffle_sites += 1;
            }
            _ => {}
        }

        idx += word_count;
    }

    if inside_function {
        return invalid;
    }

    SpirvShuffleAnalysis {
        valid_module: true,
        shuffle_sites,
        uint32_type_id: uint32_type,
        subgroup_lane_var_id: lane_var,
    }
}

/// Rewrites every eligible `OpGroupNonUniformShuffle` in `words` into
/// `OpLoad(SubgroupLocalInvocationId) + OpBitwiseXor + OpGroupNonUniformShuffleXor`,
/// matching `spv_shx` in `droidplay-core` `dm/android/spv_shx.h`.
///
/// Returns `Cow::Borrowed(words)` with `rewritten_sites == 0` whenever `words`
/// is malformed, exceeds bounds, lacks `SubgroupLocalInvocationId` or `OpTypeInt 32 0`,
/// would overflow the 32-bit SPIR-V ID bound, or contains no `OpGroupNonUniformShuffle`.
pub fn rewrite_spirv_shuffles_to_xor(words: &[u32]) -> SpirvShuffleRewrite<'_> {
    let analysis = analyze_spirv_shuffles(words);
    if !analysis.is_rewritable() {
        return SpirvShuffleRewrite {
            words: Cow::Borrowed(words),
            rewritten_sites: 0,
        };
    }

    let Some(uint_ty) = analysis.uint32_type_id else {
        return SpirvShuffleRewrite {
            words: Cow::Borrowed(words),
            rewritten_sites: 0,
        };
    };
    let Some(lane_var) = analysis.subgroup_lane_var_id else {
        return SpirvShuffleRewrite {
            words: Cow::Borrowed(words),
            rewritten_sites: 0,
        };
    };

    let Ok(sites_u32) = u32::try_from(analysis.shuffle_sites) else {
        return SpirvShuffleRewrite {
            words: Cow::Borrowed(words),
            rewritten_sites: 0,
        };
    };
    let Some(id_delta) = sites_u32.checked_mul(2) else {
        return SpirvShuffleRewrite {
            words: Cow::Borrowed(words),
            rewritten_sites: 0,
        };
    };
    let mut bound = words[3];
    if bound.checked_add(id_delta).is_none() {
        return SpirvShuffleRewrite {
            words: Cow::Borrowed(words),
            rewritten_sites: 0,
        };
    }

    let Some(extra_words) = analysis
        .shuffle_sites
        .checked_mul(WORDS_ADDED_PER_SHUFFLE_SITE)
    else {
        return SpirvShuffleRewrite {
            words: Cow::Borrowed(words),
            rewritten_sites: 0,
        };
    };
    let Some(out_cap) = words.len().checked_add(extra_words) else {
        return SpirvShuffleRewrite {
            words: Cow::Borrowed(words),
            rewritten_sites: 0,
        };
    };

    let mut out = Vec::with_capacity(out_cap);
    out.extend_from_slice(&words[..SPIRV_HEADER_WORDS]);

    let mut rewritten = 0usize;
    let mut idx = SPIRV_HEADER_WORDS;
    while idx < words.len() {
        let header_word = words[idx];
        let word_count = (header_word >> 16) as usize;
        let opcode = (header_word & 0xffff) as u16;
        let inst = &words[idx..idx + word_count];
        idx += word_count;

        if opcode == OP_GROUP_NON_UNIFORM_SHUFFLE && word_count == 6 {
            let loaded_lane_id = bound;
            bound += 1;
            let xor_mask_id = bound;
            bound += 1;

            // OpLoad %uint %loaded_lane_id %lane_var
            out.extend_from_slice(&[
                (4u32 << 16) | u32::from(OP_LOAD),
                uint_ty,
                loaded_lane_id,
                lane_var,
            ]);
            // OpBitwiseXor %uint %xor_mask_id %loaded_lane_id %index
            out.extend_from_slice(&[
                (5u32 << 16) | u32::from(OP_BITWISE_XOR),
                uint_ty,
                xor_mask_id,
                loaded_lane_id,
                inst[5],
            ]);
            // OpGroupNonUniformShuffleXor %result_type %result_id %scope %value %xor_mask_id
            out.extend_from_slice(&[
                (6u32 << 16) | u32::from(OP_GROUP_NON_UNIFORM_SHUFFLE_XOR),
                inst[1],
                inst[2],
                inst[3],
                inst[4],
                xor_mask_id,
            ]);
            rewritten += 1;
        } else {
            out.extend_from_slice(inst);
        }
    }

    out[3] = bound;
    debug_assert_eq!(out.len(), out_cap);
    SpirvShuffleRewrite {
        words: Cow::Owned(out),
        rewritten_sites: rewritten,
    }
}

/// Writes the rewritten SPIR-V module into a caller-supplied destination slice `out`,
/// mirroring `spv_shx(w, n, o, cap, &nsites)`.
///
/// Returns `Some((words_written, sites_rewritten))` on rewrite, or `None` without
/// writing beyond `out` if nothing was rewritten or `out.len()` is too small.
pub fn rewrite_spirv_shuffles_into(words: &[u32], out: &mut [u32]) -> Option<(usize, usize)> {
    let res = rewrite_spirv_shuffles_to_xor(words);
    if res.rewritten_sites == 0 || out.len() < res.words.len() {
        return None;
    }
    out[..res.words.len()].copy_from_slice(&res.words);
    Some((res.words.len(), res.rewritten_sites))
}

/// Finds the byte index of an ASCII case-insensitive substring match.
fn find_ascii_ci(haystack: &str, needle: &str) -> Option<usize> {
    if needle.is_empty() || needle.len() > haystack.len() {
        return None;
    }
    haystack
        .as_bytes()
        .windows(needle.len())
        .position(|w| w.eq_ignore_ascii_case(needle.as_bytes()))
}

/// Checks whether `haystack` contains `needle` ASCII case-insensitively.
fn contains_ascii_ci(haystack: &str, needle: &str) -> bool {
    find_ascii_ci(haystack, needle).is_some()
}
