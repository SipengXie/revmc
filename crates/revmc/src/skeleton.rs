//! Skeleton-aware compilation support: variance classification and data table construction.
//!
//! An opcode skeleton is a bytecode with PUSH immediate bytes stripped.
//! Contracts sharing the same skeleton can use a single compiled function,
//! with variant PUSH values loaded from a per-instance data table at runtime.

use revm_bytecode::opcode as op;
use revm_primitives::U256;

/// Classification of a single PUSH instruction within a skeleton.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PushClassification {
    /// Same value across all skeleton instances — compiled as `iconst_256`.
    Invariant,
    /// Different values across instances — loaded from data table at runtime.
    /// `table_index` is the variant PUSH ordinal (0, 1, 2, ...).
    /// Byte offset into the data table = `table_index * 32`.
    Variant {
        /// The variant PUSH ordinal (0, 1, 2, ...).
        table_index: u32,
    },
}

/// Variance map for an opcode skeleton.
/// One entry per PUSH1..PUSH32 instruction, in opcode order.
/// PUSH0 is excluded (value is always 0, always invariant).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SkeletonVariance {
    /// Classification of each PUSH1..PUSH32, in opcode order.
    pub pushes: Vec<PushClassification>,
    /// Total number of variant PUSHes.
    pub num_variant: u32,
}

/// Per-instance data table: contiguous array of 32-byte LE i256 values,
/// one entry per variant PUSH. Layout: `[variant_0: [u8; 32], variant_1: [u8; 32], ...]`.
#[derive(Debug)]
pub struct ImmDataTable {
    /// Raw bytes: length = num_variant_pushes * 32.
    pub data: Vec<u8>,
}

/// Classification mode for [`analyze_skeleton_group_with_mode`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ClassifyMode {
    /// Default: compare across instances; only differing PUSHes become Variant.
    Auto,
    /// Ablation: mark every non-PUSH0 as Variant regardless of cross-instance equality.
    /// Disables LLVM constant folding over PUSH immediates while keeping skeleton sharing.
    ForceAllVariant,
    /// The caller supplies the variant set as a mask over PUSH ordinals
    /// (a reuse descriptor, a widened family, or an offline variant-set file).
    /// Only [`analyze_skeleton_group_with_mask`] accepts this mode.
    Explicit,
}

impl ClassifyMode {
    /// Stable tag used in CLI flags, logs, and cache-file names.
    pub fn as_str(self) -> &'static str {
        match self {
            ClassifyMode::Auto => "auto",
            ClassifyMode::ForceAllVariant => "force-all-variant",
            ClassifyMode::Explicit => "explicit",
        }
    }
}

impl core::str::FromStr for ClassifyMode {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "auto" => Ok(ClassifyMode::Auto),
            "force-all-variant" => Ok(ClassifyMode::ForceAllVariant),
            "explicit" => Ok(ClassifyMode::Explicit),
            other => Err(format!(
                "unknown classify mode '{other}', expected auto|force-all-variant|explicit"
            )),
        }
    }
}

/// Why an explicit variant mask cannot be applied to a group of bytecodes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExplicitMaskError {
    /// The mask does not have one entry per PUSH1..PUSH32 of the skeleton.
    LengthMismatch {
        /// Entries in the mask.
        mask_len: usize,
        /// PUSH1..PUSH32 instructions in the bytecode.
        push_count: usize,
    },
    /// A variant ordinal is past the last PUSH of the skeleton.
    OrdinalOutOfRange {
        /// The offending PUSH ordinal.
        push_ordinal: u32,
        /// PUSH1..PUSH32 instructions in the bytecode.
        push_count: usize,
    },
    /// Variant ordinals must be strictly increasing (no duplicates).
    NonMonotonicOrdinals,
    /// The mask marks a PUSH that feeds an adjacent static JUMP/JUMPI. The
    /// backend folds such jumps at compile time, so the position can never be
    /// a table load; a member that differs there must be compiled per hash.
    StaticJumpVariant {
        /// The offending PUSH ordinal.
        push_ordinal: u32,
    },
    /// A member differs from the reference at a position the mask keeps
    /// invariant, so one artifact with that position baked cannot serve both.
    MemberDiffersAtInvariant {
        /// Index of the member in the analyzed group.
        member: usize,
        /// The PUSH ordinal where the values differ.
        push_ordinal: u32,
    },
}

impl core::fmt::Display for ExplicitMaskError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::LengthMismatch { mask_len, push_count } => {
                write!(f, "mask has {mask_len} entries but the skeleton has {push_count} PUSHes")
            }
            Self::OrdinalOutOfRange { push_ordinal, push_count } => write!(
                f,
                "variant ordinal {push_ordinal} is out of range ({push_count} PUSHes)"
            ),
            Self::NonMonotonicOrdinals => write!(f, "variant ordinals are not strictly increasing"),
            Self::StaticJumpVariant { push_ordinal } => write!(
                f,
                "mask marks PUSH ordinal {push_ordinal}, which feeds a static JUMP/JUMPI"
            ),
            Self::MemberDiffersAtInvariant { member, push_ordinal } => write!(
                f,
                "member {member} differs from the reference at invariant PUSH ordinal {push_ordinal}"
            ),
        }
    }
}

impl std::error::Error for ExplicitMaskError {}

/// Turn a list of variant PUSH ordinals into a mask over `push_count` PUSHes.
pub fn mask_from_ordinals(
    ordinals: &[u32],
    push_count: usize,
) -> Result<Vec<bool>, ExplicitMaskError> {
    if ordinals.windows(2).any(|w| w[0] >= w[1]) {
        return Err(ExplicitMaskError::NonMonotonicOrdinals);
    }
    let mut mask = vec![false; push_count];
    for &k in ordinals {
        let slot = mask
            .get_mut(k as usize)
            .ok_or(ExplicitMaskError::OrdinalOutOfRange { push_ordinal: k, push_count })?;
        *slot = true;
    }
    Ok(mask)
}

/// PUSH ordinals classified Variant, in ascending order.
pub fn variant_ordinals(variance: &SkeletonVariance) -> Vec<u32> {
    variance
        .pushes
        .iter()
        .enumerate()
        .filter(|(_, p)| matches!(p, PushClassification::Variant { .. }))
        .map(|(k, _)| k as u32)
        .collect()
}

/// Analyze a group of bytecodes sharing the same opcode skeleton.
/// Compares PUSH1..PUSH32 immediates across all instances to classify each as
/// Invariant (same value everywhere) or Variant (differs in at least one instance).
///
/// # Panics
/// - If `bytecodes` is empty.
/// - If bytecodes don't share the same opcode skeleton (different PUSH counts).
pub fn analyze_skeleton_group(bytecodes: &[&[u8]]) -> SkeletonVariance {
    analyze_skeleton_group_with_mode(bytecodes, ClassifyMode::Auto)
}

/// Variant of [`analyze_skeleton_group`] parameterized by [`ClassifyMode`].
///
/// # Panics
/// Same panic conditions as [`analyze_skeleton_group`], and on
/// [`ClassifyMode::Explicit`], which needs a mask
/// ([`analyze_skeleton_group_with_mask`]).
pub fn analyze_skeleton_group_with_mode(
    bytecodes: &[&[u8]],
    mode: ClassifyMode,
) -> SkeletonVariance {
    assert!(
        mode != ClassifyMode::Explicit,
        "ClassifyMode::Explicit needs a mask; call analyze_skeleton_group_with_mask"
    );
    assert!(!bytecodes.is_empty(), "need at least one bytecode");

    let reference = bytecodes[0];
    let ref_pushes = extract_push_immediates(reference);

    let mut is_variant = vec![false; ref_pushes.len()];
    for &bytecode in &bytecodes[1..] {
        let pushes = extract_push_immediates(bytecode);
        assert_eq!(
            pushes.len(),
            ref_pushes.len(),
            "bytecodes have different number of PUSH instructions"
        );
        if mode == ClassifyMode::Auto {
            for (i, (ref_imm, imm)) in ref_pushes.iter().zip(pushes.iter()).enumerate() {
                if ref_imm != imm {
                    is_variant[i] = true;
                }
            }
        }
    }
    if mode == ClassifyMode::ForceAllVariant {
        let skip_logic = skip_logic_push_mask(reference);
        // Hard assert, not debug_assert: the indexing below would otherwise
        // become an out-of-bounds abort in release with no diagnosis.
        assert_eq!(skip_logic.len(), ref_pushes.len());
        for (i, v) in is_variant.iter_mut().enumerate() {
            *v = !skip_logic[i];
        }
    }

    variance_from_flags(&is_variant)
}

/// [`analyze_skeleton_group_with_mode`] extended with a caller-supplied
/// variant mask (one entry per PUSH ordinal of the skeleton).
///
/// `mask` must be `Some` exactly when `mode` is [`ClassifyMode::Explicit`].
/// Under Explicit the variant positions are the mask, and the result is
/// checked against the group: a mask that marks a PUSH feeding a static
/// JUMP/JUMPI is an error (never silently dropped), and so is a member that
/// differs from `bytecodes[0]` at a position the mask keeps invariant. Pass
/// only the bytecodes that will run on the resulting artifact; a single
/// member is enough to fix the table layout (the descriptor case).
///
/// # Panics
/// If `bytecodes` is empty, if their PUSH counts differ, or if `mask` and
/// `mode` disagree.
pub fn analyze_skeleton_group_with_mask(
    bytecodes: &[&[u8]],
    mode: ClassifyMode,
    mask: Option<&[bool]>,
) -> Result<SkeletonVariance, ExplicitMaskError> {
    let mask = match (mode, mask) {
        (ClassifyMode::Explicit, Some(mask)) => mask,
        (ClassifyMode::Explicit, None) => panic!("ClassifyMode::Explicit needs a mask"),
        (other, Some(_)) => panic!("a mask is only valid with ClassifyMode::Explicit, got {other:?}"),
        (other, None) => return Ok(analyze_skeleton_group_with_mode(bytecodes, other)),
    };
    assert!(!bytecodes.is_empty(), "need at least one bytecode");

    let reference = bytecodes[0];
    let ref_pushes = extract_push_immediates(reference);
    if mask.len() != ref_pushes.len() {
        return Err(ExplicitMaskError::LengthMismatch {
            mask_len: mask.len(),
            push_count: ref_pushes.len(),
        });
    }
    let skip_logic = skip_logic_push_mask(reference);
    assert_eq!(skip_logic.len(), ref_pushes.len());
    if let Some(k) = (0..mask.len()).find(|&k| mask[k] && skip_logic[k]) {
        return Err(ExplicitMaskError::StaticJumpVariant { push_ordinal: k as u32 });
    }
    for (member, &bytecode) in bytecodes.iter().enumerate().skip(1) {
        let pushes = extract_push_immediates(bytecode);
        assert_eq!(
            pushes.len(),
            ref_pushes.len(),
            "bytecodes have different number of PUSH instructions"
        );
        if let Some(k) = (0..mask.len()).find(|&k| !mask[k] && pushes[k] != ref_pushes[k]) {
            return Err(ExplicitMaskError::MemberDiffersAtInvariant {
                member,
                push_ordinal: k as u32,
            });
        }
    }
    Ok(variance_from_flags(mask))
}

/// Number the variant positions in PUSH order (table index = rank).
fn variance_from_flags(is_variant: &[bool]) -> SkeletonVariance {
    let mut num_variant = 0u32;
    let pushes = is_variant
        .iter()
        .map(|&variant| {
            if variant {
                let idx = num_variant;
                num_variant += 1;
                PushClassification::Variant { table_index: idx }
            } else {
                PushClassification::Invariant
            }
        })
        .collect();
    SkeletonVariance { pushes, num_variant }
}

/// Build a per-instance data table from a specific bytecode and its variance map.
/// Each variant PUSH value is stored as 32-byte little-endian i256.
pub fn build_data_table(bytecode: &[u8], variance: &SkeletonVariance) -> ImmDataTable {
    let pushes = extract_push_immediates(bytecode);
    assert_eq!(
        pushes.len(),
        variance.pushes.len(),
        "variance map doesn't match bytecode PUSH count"
    );

    let mut data = vec![0u8; variance.num_variant as usize * 32];
    for ((declared_len, imm), classification) in pushes.iter().zip(variance.pushes.iter()) {
        if let PushClassification::Variant { table_index } = classification {
            let offset = *table_index as usize * 32;
            let le_bytes = normalize_push_immediate(imm, *declared_len);
            data[offset..offset + 32].copy_from_slice(&le_bytes);
        }
    }

    ImmDataTable { data }
}

/// Normalize a PUSH immediate to its 32-byte LE runtime value.
///
/// `declared_len` is the PUSH opcode's declared width. When the immediate is
/// truncated by the physical end of code, the EVM reads the missing bytes as
/// zero — i.e. the value is zero-extended on the RIGHT (low side), so the
/// present bytes must be shifted up to their declared positions.
pub(crate) fn normalize_push_immediate(imm: &[u8], declared_len: usize) -> [u8; 32] {
    let missing = declared_len.saturating_sub(imm.len());
    (U256::from_be_slice(imm) << (8 * missing)).to_le_bytes::<32>()
}

/// Mask of PUSH1..PUSH32 instructions whose immediate is baked into a static
/// JUMP/JUMPI (what the bytecode analysis would mark as `SKIP_LOGIC`). The mask
/// is indexed by PUSH ordinal, matching [`extract_push_immediates`] (PUSH0 is
/// skipped). A `true` entry means the PUSH's value is consumed by an adjacent
/// `JUMP` or `JUMPI`, so classifying it as Variant would invalidate the
/// static-jump resolution done by the backend.
///
/// Target validity is deliberately NOT required. An invalid target makes the
/// backend emit an unconditional `InvalidJump` trap instead of folding the
/// branch, which is equally incompatible with a runtime table lookup — and
/// worse, produces no assert, so the mismatch would be silent.
pub fn skip_logic_push_mask(bytecode: &[u8]) -> Vec<bool> {
    // Mark PUSH<N> at ordinal k iff it is immediately followed by JUMP/JUMPI
    // and the immediate fits in a usize (wider immediates cannot be a PC, and
    // the backend's own analysis rejects them the same way).
    let mut mask = Vec::new();
    let mut i = 0usize;
    while i < bytecode.len() {
        let op_byte = bytecode[i];
        if op_byte >= op::PUSH1 && op_byte <= op::PUSH32 {
            let n = (op_byte - op::PUSH0) as usize;
            let imm_start = i + 1;
            let imm_end = (imm_start + n).min(bytecode.len());
            let jump_pc = imm_end;
            let mut is_skip = false;
            if jump_pc < bytecode.len() && n <= std::mem::size_of::<usize>() {
                let jump_op = bytecode[jump_pc];
                if jump_op == op::JUMP || jump_op == op::JUMPI {
                    is_skip = true;
                }
            }
            mask.push(is_skip);
            i = imm_end;
        } else {
            i += 1;
        }
    }
    mask
}

/// `true` if any Variant-classified PUSH feeds an adjacent static JUMP/JUMPI
/// (`skip_logic_push_mask`): the backend folds such jumps to compile-time
/// targets, which is incompatible with a runtime table lookup —
/// `apply_variance` asserts on the combination. Families where members
/// genuinely jump to different targets must be degraded to per-member
/// compilation by the caller.
pub fn variance_conflicts_static_jumps(reference: &[u8], variance: &SkeletonVariance) -> bool {
    let skip = skip_logic_push_mask(reference);
    // Hard assert: a silent zip truncation here would reopen the
    // apply_variance abort this pre-check exists to prevent.
    assert_eq!(skip.len(), variance.pushes.len());
    variance
        .pushes
        .iter()
        .zip(skip.iter())
        .any(|(p, s)| *s && matches!(p, PushClassification::Variant { .. }))
}

/// `true` if this family cannot share one artifact because a PUSH consumed by
/// an adjacent static JUMP/JUMPI differs between members.
///
/// Answered from the member bytecodes rather than from an existing
/// [`SkeletonVariance`], because [`ClassifyMode::ForceAllVariant`] forces
/// exactly those PUSHes back to Invariant — so
/// [`variance_conflicts_static_jumps`] applied to a ForceAllVariant variance
/// answers `false` for every family, whatever the members contain. Callers
/// must use this one when the run's classify mode is not fixed to `Auto`.
pub fn members_conflict_static_jumps(bytecodes: &[&[u8]]) -> bool {
    if bytecodes.len() < 2 {
        return false;
    }
    let auto = analyze_skeleton_group_with_mode(bytecodes, ClassifyMode::Auto);
    variance_conflicts_static_jumps(bytecodes[0], &auto)
}

/// Extract the opcode skeleton: all opcodes kept, PUSH1..PUSH32 immediate
/// bytes removed.
pub fn extract_opcode_skeleton(bytecode: &[u8]) -> Vec<u8> {
    let mut skeleton = Vec::with_capacity(bytecode.len());
    let mut i = 0;
    while i < bytecode.len() {
        let op_byte = bytecode[i];
        skeleton.push(op_byte);
        i += 1;
        if op_byte >= op::PUSH1 && op_byte <= op::PUSH32 {
            i += (op_byte - op::PUSH0) as usize;
        }
    }
    skeleton
}

/// Byte offset of the opcode of each PUSH1..PUSH32, in ordinal order (the
/// ordinal space of [`extract_push_immediates`]).
pub fn push_opcode_offsets(bytecode: &[u8]) -> Vec<usize> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < bytecode.len() {
        let op_byte = bytecode[i];
        if op_byte >= op::PUSH1 && op_byte <= op::PUSH32 {
            out.push(i);
            i += 1 + (op_byte - op::PUSH0) as usize;
        } else {
            i += 1;
        }
    }
    out
}

/// Extract PUSH1..PUSH32 immediates as `(declared_len, bytes)` pairs, in
/// opcode order. `bytes` is shorter than `declared_len` only for a PUSH
/// truncated by the physical end of code. Skips PUSH0 (no immediate bytes,
/// always zero).
pub fn extract_push_immediates(bytecode: &[u8]) -> Vec<(usize, &[u8])> {
    let mut result = Vec::new();
    let mut i = 0;
    while i < bytecode.len() {
        let op_byte = bytecode[i];
        i += 1;
        if op_byte >= op::PUSH1 && op_byte <= op::PUSH32 {
            let n = (op_byte - op::PUSH0) as usize;
            let end = (i + n).min(bytecode.len());
            result.push((n, &bytecode[i..end]));
            i = end;
        }
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_all_invariant() {
        let bc = &[0x60, 0x42, 0x61, 0x00, 0x01, 0x00];
        let variance = analyze_skeleton_group(&[bc, bc]);
        assert_eq!(variance.pushes.len(), 2);
        assert_eq!(variance.pushes[0], PushClassification::Invariant);
        assert_eq!(variance.pushes[1], PushClassification::Invariant);
        assert_eq!(variance.num_variant, 0);
    }

    #[test]
    fn test_one_variant() {
        let bc1 = &[0x60, 0x42, 0x60, 0x01, 0x00];
        let bc2 = &[0x60, 0x42, 0x60, 0x02, 0x00];
        let variance = analyze_skeleton_group(&[bc1, bc2]);
        assert_eq!(variance.pushes.len(), 2);
        assert_eq!(variance.pushes[0], PushClassification::Invariant);
        assert_eq!(variance.pushes[1], PushClassification::Variant { table_index: 0 });
        assert_eq!(variance.num_variant, 1);
    }

    #[test]
    fn test_build_data_table() {
        let bc1 = &[0x60, 0x42, 0x60, 0x01, 0x00];
        let bc2 = &[0x60, 0x42, 0x60, 0x02, 0x00];
        let variance = analyze_skeleton_group(&[bc1, bc2]);

        let table1 = build_data_table(bc1, &variance);
        assert_eq!(table1.data.len(), 32);
        assert_eq!(table1.data[0], 0x01);
        assert_eq!(table1.data[1..32], [0u8; 31]);

        let table2 = build_data_table(bc2, &variance);
        assert_eq!(table2.data[0], 0x02);
    }

    #[test]
    fn test_push32_variant() {
        let mut bc1 = vec![0x7f];
        bc1.extend_from_slice(&[0xff; 32]);
        bc1.push(0x00);

        let mut bc2 = vec![0x7f];
        bc2.extend_from_slice(&[0xaa; 32]);
        bc2.push(0x00);

        let variance = analyze_skeleton_group(&[&bc1, &bc2]);
        assert_eq!(variance.num_variant, 1);

        let table = build_data_table(&bc1, &variance);
        assert!(table.data.iter().all(|&b| b == 0xff));
    }

    #[test]
    fn test_normalize_push_immediate_matches_build_data_table_semantics() {
        let mut bc = vec![0x60, 0x2a, 0x7f];
        bc.extend_from_slice(&[0xff; 32]);

        let pushes = extract_push_immediates(&bc);
        let a = normalize_push_immediate(pushes[0].1, pushes[0].0);
        let b = normalize_push_immediate(pushes[1].1, pushes[1].0);

        assert_eq!(a[0], 0x2a);
        assert_eq!(a[1..], [0u8; 31]);
        assert_eq!(b, [0xff; 32]);
    }

    #[test]
    fn test_truncated_push_immediate_zero_extends_right() {
        // PUSH2 with only one immediate byte present: the EVM reads the
        // missing byte as zero, so the value is 0xAB00, not 0x00AB.
        let bc = &[0x61, 0xAB];
        let pushes = extract_push_immediates(bc);
        assert_eq!(pushes, vec![(2usize, &bc[1..2])]);
        let le = normalize_push_immediate(pushes[0].1, pushes[0].0);
        assert_eq!(le[0], 0x00);
        assert_eq!(le[1], 0xAB);
        assert_eq!(le[2..], [0u8; 30]);

        // End-to-end through the data table with two differing members.
        let bc1 = &[0x61, 0xAB];
        let bc2 = &[0x61, 0xCD];
        let variance = analyze_skeleton_group(&[bc1, bc2]);
        assert_eq!(variance.num_variant, 1);
        let table = build_data_table(bc1, &variance);
        assert_eq!(table.data[0], 0x00);
        assert_eq!(table.data[1], 0xAB);
    }

    #[test]
    fn test_singleton_all_invariant() {
        let bc = &[0x60, 0x42, 0x60, 0x01, 0x00];
        let variance = analyze_skeleton_group(&[bc]);
        assert_eq!(variance.num_variant, 0);
        assert!(variance.pushes.iter().all(|p| *p == PushClassification::Invariant));
    }

    #[test]
    fn test_force_all_variant_marks_every_non_push0_as_variant() {
        let bc = &[0x5f, 0x60, 0x42, 0x61, 0x00, 0x01, 0x00];

        let auto = analyze_skeleton_group_with_mode(&[bc, bc], ClassifyMode::Auto);
        assert_eq!(auto.num_variant, 0);

        let forced = analyze_skeleton_group_with_mode(&[bc, bc], ClassifyMode::ForceAllVariant);
        assert_eq!(forced.pushes.len(), 2);
        assert_eq!(forced.pushes[0], PushClassification::Variant { table_index: 0 });
        assert_eq!(forced.pushes[1], PushClassification::Variant { table_index: 1 });
        assert_eq!(forced.num_variant, 2);
    }

    #[test]
    fn test_force_all_variant_data_table_roundtrips_values() {
        let bc1 = &[0x60, 0x42, 0x60, 0x01, 0x00];
        let bc2 = &[0x60, 0x42, 0x60, 0x02, 0x00];
        let variance = analyze_skeleton_group_with_mode(&[bc1, bc2], ClassifyMode::ForceAllVariant);
        assert_eq!(variance.num_variant, 2);

        let table = build_data_table(bc1, &variance);
        assert_eq!(table.data.len(), 64);
        assert_eq!(table.data[0], 0x42);
        assert_eq!(table.data[32], 0x01);
    }

    #[test]
    fn test_force_all_variant_preserves_skip_logic() {
        // PUSH1 0x03, JUMP, JUMPDEST, STOP — JUMPDEST sits at PC 3, PUSH1 pushes
        // 3, so the PUSH immediate is a valid static-jump target. Bytecode
        // analysis would flag it SKIP_LOGIC, and ForceAllVariant must leave it
        // Invariant to preserve static-jump folding.
        let bc = &[0x60, 0x03, 0x56, 0x5b, 0x00];
        let variance = analyze_skeleton_group_with_mode(&[bc, bc], ClassifyMode::ForceAllVariant);
        assert_eq!(variance.pushes.len(), 1);
        assert_eq!(variance.pushes[0], PushClassification::Invariant);
        assert_eq!(variance.num_variant, 0);

        // Add a second, non-SKIP_LOGIC PUSH1 — it must still be forced Variant.
        // Layout: PUSH1 0x03, JUMP, JUMPDEST, PUSH1 0x42, STOP
        let bc2 = &[0x60, 0x03, 0x56, 0x5b, 0x60, 0x42, 0x00];
        let v2 = analyze_skeleton_group_with_mode(&[bc2, bc2], ClassifyMode::ForceAllVariant);
        assert_eq!(v2.pushes.len(), 2);
        assert_eq!(v2.pushes[0], PushClassification::Invariant);
        assert_eq!(v2.pushes[1], PushClassification::Variant { table_index: 0 });
        assert_eq!(v2.num_variant, 1);
    }

    #[test]
    fn test_variance_conflicts_static_jumps_detection() {
        // Members whose static-jump PUSH targets differ: PUSH1 <t>, JUMP,
        // JUMPDEST@3, JUMPDEST@4, STOP. Both 3 and 4 are valid JUMPDESTs, so
        // both members fold to static jumps, but Auto classifies the PUSH as
        // Variant — exactly the combination apply_variance asserts on.
        let a: &[u8] = &[0x60, 0x03, 0x56, 0x5b, 0x5b, 0x00];
        let b: &[u8] = &[0x60, 0x04, 0x56, 0x5b, 0x5b, 0x00];
        let variance = analyze_skeleton_group_with_mode(&[a, b], ClassifyMode::Auto);
        assert_eq!(variance.num_variant, 1);
        assert!(variance_conflicts_static_jumps(a, &variance));

        // Same shape but identical targets: PUSH stays Invariant, no conflict.
        let v_same = analyze_skeleton_group_with_mode(&[a, a], ClassifyMode::Auto);
        assert!(!variance_conflicts_static_jumps(a, &v_same));

        // Variant PUSH that does NOT feed a jump: no conflict.
        let c: &[u8] = &[0x60, 0x41, 0x00];
        let d: &[u8] = &[0x60, 0x42, 0x00];
        let v_plain = analyze_skeleton_group_with_mode(&[c, d], ClassifyMode::Auto);
        assert_eq!(v_plain.num_variant, 1);
        assert!(!variance_conflicts_static_jumps(c, &v_plain));
    }

    #[test]
    fn conflict_detected_when_reference_target_is_not_a_jumpdest() {
        // PUSH1 <t>, JUMP, JUMPDEST@3, PUSH1 0, PUSH1 0, RETURN.
        // The reference's target (2) is the JUMP byte itself, so the backend
        // bakes an unconditional InvalidJump; member `b` needs a real jump to
        // JUMPDEST@3. Requiring a VALID target here would miss the conflict and
        // hand `b` an artifact that always halts.
        let a: &[u8] = &[0x60, 0x02, 0x56, 0x5b, 0x60, 0x00, 0x60, 0x00, 0xf3];
        let b: &[u8] = &[0x60, 0x03, 0x56, 0x5b, 0x60, 0x00, 0x60, 0x00, 0xf3];
        assert!(members_conflict_static_jumps(&[a, b]));
        assert!(members_conflict_static_jumps(&[b, a]), "must not depend on member order");
    }

    #[test]
    fn force_all_variant_does_not_hide_a_static_jump_conflict() {
        // ForceAllVariant pushes static-jump PUSHes back to Invariant, which
        // makes `variance_conflicts_static_jumps` answer false for every
        // family; the member-level check must still see the conflict.
        let a: &[u8] = &[0x60, 0x03, 0x56, 0x5b, 0x5b, 0x00];
        let b: &[u8] = &[0x60, 0x04, 0x56, 0x5b, 0x5b, 0x00];
        let forced = analyze_skeleton_group_with_mode(&[a, b], ClassifyMode::ForceAllVariant);
        assert!(!variance_conflicts_static_jumps(a, &forced));
        assert!(members_conflict_static_jumps(&[a, b]));
    }

    /// Real members of EMSE family e0b4b33831a4224e (Base, blocks
    /// 38004930..38014930), exported from the corpus state snapshots by the
    /// runner's `export_family_members`. Returned as EMSE views.
    fn real_family() -> Vec<Vec<u8>> {
        include_str!("../testdata/skel_e0b4b33831a4224e.txt")
            .lines()
            .filter(|l| !l.starts_with('#'))
            .map(|l| {
                let hex = l.split_whitespace().nth(1).expect("fixture line: <hash> <bytecode>");
                let full = alloy_primitives::hex::decode(hex).expect("fixture hex");
                crate::emse::bytecode_view(&full, crate::emse::SkeletonMode::Emse).to_vec()
            })
            .collect()
    }

    fn flags(variance: &SkeletonVariance) -> Vec<bool> {
        variance.pushes.iter().map(|p| matches!(p, PushClassification::Variant { .. })).collect()
    }

    #[test]
    fn explicit_with_auto_mask_matches_auto_on_real_two_member_family() {
        let fam = real_family();
        assert_eq!(fam.len(), 5);
        let pair: [&[u8]; 2] = [&fam[0], &fam[1]];
        let auto = analyze_skeleton_group_with_mode(&pair, ClassifyMode::Auto);
        assert!(auto.num_variant > 0, "fixture pair must differ somewhere");
        let mask = flags(&auto);
        let explicit =
            analyze_skeleton_group_with_mask(&pair, ClassifyMode::Explicit, Some(&mask)).unwrap();
        assert_eq!(explicit.pushes, auto.pushes);
        assert_eq!(explicit.num_variant, auto.num_variant);
        for m in pair {
            assert_eq!(build_data_table(m, &explicit).data, build_data_table(m, &auto).data);
        }

        // Same over the whole family, with the mask given as ordinals.
        let all: Vec<&[u8]> = fam.iter().map(|v| v.as_slice()).collect();
        let auto_all = analyze_skeleton_group_with_mode(&all, ClassifyMode::Auto);
        let ords = variant_ordinals(&auto_all);
        let mask_all = mask_from_ordinals(&ords, auto_all.pushes.len()).unwrap();
        let explicit_all =
            analyze_skeleton_group_with_mask(&all, ClassifyMode::Explicit, Some(&mask_all)).unwrap();
        assert_eq!(explicit_all.pushes, auto_all.pushes);
        for m in &all {
            assert_eq!(build_data_table(m, &explicit_all).data, build_data_table(m, &auto_all).data);
        }
    }

    #[test]
    fn explicit_on_a_single_real_member_gives_the_two_member_layout() {
        let fam = real_family();
        let pair: [&[u8]; 2] = [&fam[0], &fam[1]];
        let auto = analyze_skeleton_group_with_mode(&pair, ClassifyMode::Auto);
        let mask = flags(&auto);
        // The descriptor case: the layout is fixed from the first member alone.
        let single =
            analyze_skeleton_group_with_mask(&pair[..1], ClassifyMode::Explicit, Some(&mask))
                .unwrap();
        assert_eq!(single.pushes, auto.pushes);
        assert_eq!(single.num_variant, auto.num_variant);
        for m in pair {
            assert_eq!(build_data_table(m, &single).data, build_data_table(m, &auto).data);
        }
    }

    #[test]
    fn explicit_mask_marking_a_static_jump_push_fails() {
        let fam = real_family();
        let skip = skip_logic_push_mask(&fam[0]);
        let k = skip.iter().position(|&s| s).expect("fixture has static-jump PUSHes");
        let mut mask = vec![false; skip.len()];
        mask[k] = true;
        assert_eq!(
            analyze_skeleton_group_with_mask(&[&fam[0]], ClassifyMode::Explicit, Some(&mask)),
            Err(ExplicitMaskError::StaticJumpVariant { push_ordinal: k as u32 })
        );

        // Real EIP-1167 clone (Base block 38004930): ordinal 1 is the
        // `PUSH1 0x2b` feeding JUMPI.
        let clone: &[u8] = &hex_literal::hex!(
            "363d3d373d3d3d363d7350fc21f951bc42421815e104d21c5f094da9e70c5af43d82803e903d91602b57fd5bf3"
        );
        assert_eq!(skip_logic_push_mask(clone), vec![false, true]);
        assert_eq!(
            analyze_skeleton_group_with_mask(&[clone], ClassifyMode::Explicit, Some(&[true, true])),
            Err(ExplicitMaskError::StaticJumpVariant { push_ordinal: 1 })
        );
        assert!(
            analyze_skeleton_group_with_mask(&[clone], ClassifyMode::Explicit, Some(&[true, false]))
                .is_ok()
        );
    }

    #[test]
    fn explicit_mask_rejects_members_that_differ_at_invariant_positions() {
        let fam = real_family();
        let pair: [&[u8]; 2] = [&fam[0], &fam[1]];
        let auto = analyze_skeleton_group_with_mode(&pair, ClassifyMode::Auto);
        let first_variant = flags(&auto).iter().position(|&v| v).unwrap();
        let mut mask = flags(&auto);
        mask[first_variant] = false;
        assert_eq!(
            analyze_skeleton_group_with_mask(&pair, ClassifyMode::Explicit, Some(&mask)),
            Err(ExplicitMaskError::MemberDiffersAtInvariant {
                member: 1,
                push_ordinal: first_variant as u32
            })
        );
        assert_eq!(
            analyze_skeleton_group_with_mask(&pair, ClassifyMode::Explicit, Some(&mask[1..])),
            Err(ExplicitMaskError::LengthMismatch {
                mask_len: mask.len() - 1,
                push_count: mask.len()
            })
        );
        assert_eq!(
            mask_from_ordinals(&[3, 2], 10),
            Err(ExplicitMaskError::NonMonotonicOrdinals)
        );
        assert_eq!(
            mask_from_ordinals(&[10], 10),
            Err(ExplicitMaskError::OrdinalOutOfRange { push_ordinal: 10, push_count: 10 })
        );
    }

    #[test]
    fn push_opcode_offsets_index_the_push_ordinals() {
        // PUSH1 1, PUSH0, PUSH2 0x0203, STOP, PUSH1 (truncated)
        let bc = &[0x60, 0x01, 0x5f, 0x61, 0x02, 0x03, 0x00, 0x60];
        assert_eq!(push_opcode_offsets(bc), vec![0, 3, 7]);
        assert_eq!(push_opcode_offsets(bc).len(), extract_push_immediates(bc).len());
    }

    #[test]
    fn test_auto_wrapper_matches_prior_behavior() {
        let bc1 = &[0x60, 0x42, 0x60, 0x01, 0x00];
        let bc2 = &[0x60, 0x42, 0x60, 0x02, 0x00];
        let via_wrapper = analyze_skeleton_group(&[bc1, bc2]);
        let via_mode = analyze_skeleton_group_with_mode(&[bc1, bc2], ClassifyMode::Auto);
        assert_eq!(via_wrapper.num_variant, via_mode.num_variant);
        assert_eq!(via_wrapper.pushes, via_mode.pushes);
    }
}
