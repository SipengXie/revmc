//! Reuse descriptors: the variant PUSH positions of a skeleton family plus the
//! values every member must carry at the remaining (baked) positions.
//!
//! A descriptor is what lets a family artifact be compiled at its first
//! member (compiler immutables, an EIP-1167 clone) and what online widening
//! rewrites when a later member differs at a baked position (see
//! [`crate::widen`]).

use crate::skeleton::{
    ImmDataTable, PushClassification, SkeletonVariance, extract_push_immediates,
    normalize_push_immediate,
};

/// Format tag of [`AdmissionDescriptor`]; [`AdmissionDescriptor::validate`]
/// rejects any other value. Independent of the family's widening count,
/// which is [`AdmissionDescriptor::family_version`].
pub const ADMISSION_DESCRIPTOR_VERSION: u32 = 1;

/// Where a descriptor's variant set came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DescriptorSource {
    /// Compiler-reported immutable positions (solc `immutableReferences`).
    CompilerImmutables,
    /// The implementation-address PUSH20 of an EIP-1167 minimal proxy.
    Eip1167Clone,
    /// Inferred online from members that differed at baked positions.
    Widening,
}

impl DescriptorSource {
    /// Stable tag used in logs and output files.
    pub fn as_str(self) -> &'static str {
        match self {
            DescriptorSource::CompilerImmutables => "compiler_immutables",
            DescriptorSource::Eip1167Clone => "eip1167_clone",
            DescriptorSource::Widening => "widening",
        }
    }
}

/// Variant positions and baked values of one family artifact version.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdmissionDescriptor {
    descriptor_version: u32,
    /// 0 for the first artifact of the family, +1 per widening.
    family_version: u32,
    source: DescriptorSource,
    skeleton_fingerprint: u64,
    variant_positions: Vec<u32>,
    invariant_values: Vec<(u32, [u8; 32])>,
}

impl AdmissionDescriptor {
    /// Descriptor of family version 0: `variance`'s Variant positions become
    /// table loads, every other PUSH is baked to `bytecode`'s value.
    pub fn from_bytecode(
        skeleton_fingerprint: u64,
        bytecode: &[u8],
        variance: &SkeletonVariance,
        source: DescriptorSource,
    ) -> Self {
        let descriptor_version = ADMISSION_DESCRIPTOR_VERSION;
        let pushes = extract_push_immediates(bytecode);
        assert_eq!(
            pushes.len(),
            variance.pushes.len(),
            "variance map doesn't match bytecode PUSH count"
        );

        let mut variant_positions = Vec::new();
        let mut invariant_values = Vec::new();

        for (ordinal, ((declared_len, imm), classification)) in
            pushes.iter().zip(variance.pushes.iter()).enumerate()
        {
            match classification {
                PushClassification::Variant { .. } => variant_positions.push(ordinal as u32),
                PushClassification::Invariant => {
                    invariant_values
                        .push((ordinal as u32, normalize_push_immediate(imm, *declared_len)));
                }
            }
        }

        Self {
            descriptor_version,
            family_version: 0,
            source,
            skeleton_fingerprint,
            variant_positions,
            invariant_values,
        }
    }

    /// The next family version: `promoted` (currently baked positions) become
    /// table loads, everything else is kept. The variant set only grows.
    ///
    /// # Panics
    /// If an ordinal in `promoted` is not a baked position of `self`.
    pub fn widen(&self, promoted: &[u32]) -> Self {
        let mut variant_positions = self.variant_positions.clone();
        for &k in promoted {
            assert!(
                self.invariant_values.iter().any(|(o, _)| *o == k),
                "widening ordinal {k} is not a baked position"
            );
            variant_positions.push(k);
        }
        variant_positions.sort_unstable();
        let invariant_values =
            self.invariant_values.iter().filter(|(o, _)| !promoted.contains(o)).copied().collect();
        Self {
            descriptor_version: self.descriptor_version,
            family_version: self.family_version + 1,
            source: DescriptorSource::Widening,
            skeleton_fingerprint: self.skeleton_fingerprint,
            variant_positions,
            invariant_values,
        }
    }

    /// Format tag ([`ADMISSION_DESCRIPTOR_VERSION`]).
    pub fn descriptor_version(&self) -> u32 {
        self.descriptor_version
    }

    /// Widening count of the family this descriptor belongs to.
    pub fn family_version(&self) -> u32 {
        self.family_version
    }

    /// Origin of the variant set.
    pub fn source(&self) -> DescriptorSource {
        self.source
    }

    /// Skeleton hash of the family.
    pub fn skeleton_fingerprint(&self) -> u64 {
        self.skeleton_fingerprint
    }

    /// Variant PUSH ordinals, ascending; table index = rank in this list.
    pub fn variant_positions(&self) -> &[u32] {
        &self.variant_positions
    }

    /// Baked `(ordinal, 32-byte LE value)` pairs, ascending by ordinal.
    pub fn invariant_values(&self) -> &[(u32, [u8; 32])] {
        &self.invariant_values
    }

    /// Number of PUSH1..PUSH32 positions the descriptor covers.
    pub fn push_count(&self) -> usize {
        self.variant_positions.len() + self.invariant_values.len()
    }

    /// The variance map the family artifact of this version is compiled with.
    pub fn variance(&self) -> SkeletonVariance {
        let mut pushes = vec![PushClassification::Invariant; self.push_count()];
        for (table_index, &k) in self.variant_positions.iter().enumerate() {
            pushes[k as usize] = PushClassification::Variant { table_index: table_index as u32 };
        }
        SkeletonVariance { pushes, num_variant: self.variant_positions.len() as u32 }
    }

    /// Structural checks: format tag, strictly increasing ordinals, the two
    /// ordinal lists disjoint and together covering `0..push_count`.
    pub fn validate(&self) -> Result<(), DescriptorError> {
        if self.descriptor_version != ADMISSION_DESCRIPTOR_VERSION {
            return Err(DescriptorError::UnsupportedVersion(self.descriptor_version));
        }

        if self.variant_positions.windows(2).any(|w| w[0] >= w[1]) {
            return Err(DescriptorError::NonMonotonicOrdinals);
        }
        if self.invariant_values.windows(2).any(|w| w[0].0 >= w[1].0) {
            return Err(DescriptorError::NonMonotonicOrdinals);
        }

        let mut vi = 0usize;
        let mut ii = 0usize;
        while vi < self.variant_positions.len() && ii < self.invariant_values.len() {
            let v = self.variant_positions[vi];
            let i = self.invariant_values[ii].0;
            if v == i {
                return Err(DescriptorError::OverlappingOrdinals { push_ordinal: v });
            }
            if v < i {
                vi += 1;
            } else {
                ii += 1;
            }
        }

        let n = self.push_count() as u32;
        let max_v = self.variant_positions.last().copied();
        let max_i = self.invariant_values.last().map(|(o, _)| *o);
        if let Some(m) = max_v.max(max_i) {
            if m >= n {
                return Err(DescriptorError::OrdinalOutOfRange { push_ordinal: m });
            }
        }

        Ok(())
    }
}

/// Admit `candidate` (the mode's bytecode view) under `descriptor`: every
/// baked position must carry the baked value. Returns the candidate's data
/// table for the descriptor's layout.
pub fn check_admission(
    skeleton_fingerprint: u64,
    candidate: &[u8],
    descriptor: &AdmissionDescriptor,
) -> Result<ImmDataTable, AdmissionError> {
    descriptor.validate().map_err(AdmissionError::Descriptor)?;

    if skeleton_fingerprint != descriptor.skeleton_fingerprint {
        return Err(AdmissionError::Mismatch(
            AdmissionMismatch::SkeletonFingerprintMismatch,
        ));
    }

    let pushes = extract_push_immediates(candidate);
    if pushes.len() != descriptor.push_count() {
        return Err(AdmissionError::Descriptor(DescriptorError::PushCountMismatch {
            descriptor: descriptor.push_count(),
            candidate: pushes.len(),
        }));
    }

    for &(ordinal, expected) in &descriptor.invariant_values {
        let (declared_len, imm) = pushes[ordinal as usize];
        let actual = normalize_push_immediate(imm, declared_len);
        if actual != expected {
            return Err(AdmissionError::Mismatch(AdmissionMismatch::InvariantMismatch {
                push_ordinal: ordinal,
                expected,
                actual,
            }));
        }
    }

    let mut data = vec![0u8; descriptor.variant_positions.len() * 32];
    for (table_index, &ordinal) in descriptor.variant_positions.iter().enumerate() {
        let (declared_len, imm) = pushes[ordinal as usize];
        let value = normalize_push_immediate(imm, declared_len);
        let offset = table_index * 32;
        data[offset..offset + 32].copy_from_slice(&value);
    }

    Ok(ImmDataTable { data })
}

/// A candidate that does not fit a descriptor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AdmissionMismatch {
    /// The candidate belongs to another skeleton.
    SkeletonFingerprintMismatch,
    /// The candidate's value at a baked position differs (the first one).
    InvariantMismatch {
        /// The baked PUSH ordinal.
        push_ordinal: u32,
        /// Baked 32-byte LE value.
        expected: [u8; 32],
        /// Candidate's 32-byte LE value.
        actual: [u8; 32],
    },
}

/// A structurally invalid descriptor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DescriptorError {
    /// `descriptor_version` is not [`ADMISSION_DESCRIPTOR_VERSION`].
    UnsupportedVersion(u32),
    /// An ordinal is both variant and baked.
    OverlappingOrdinals {
        /// The ordinal listed twice.
        push_ordinal: u32,
    },
    /// Ordinals are not strictly increasing.
    NonMonotonicOrdinals,
    /// An ordinal lies outside `0..push_count`.
    OrdinalOutOfRange {
        /// The offending ordinal.
        push_ordinal: u32,
    },
    /// The candidate has a different number of PUSHes than the descriptor covers.
    PushCountMismatch {
        /// PUSHes covered by the descriptor.
        descriptor: usize,
        /// PUSHes in the candidate.
        candidate: usize,
    },
}

/// Why [`check_admission`] refused a candidate.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AdmissionError {
    /// The descriptor itself is invalid.
    Descriptor(DescriptorError),
    /// The candidate does not fit the descriptor.
    Mismatch(AdmissionMismatch),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::skeleton::{analyze_skeleton_group, build_data_table};

    #[test]
    fn test_build_descriptor_records_variant_positions_and_invariants() {
        let a = &[0x60, 0x11, 0x60, 0x01, 0x60, 0xaa, 0x00];
        let b = &[0x60, 0x11, 0x60, 0x02, 0x60, 0xaa, 0x00];
        let variance = analyze_skeleton_group(&[a, b]);

        let descriptor = AdmissionDescriptor::from_bytecode(0xdead_beef, a, &variance, DescriptorSource::Widening);

        assert_eq!(descriptor.descriptor_version, 1);
        assert_eq!(descriptor.skeleton_fingerprint, 0xdead_beef);
        assert_eq!(descriptor.variant_positions, vec![1]);
        assert_eq!(descriptor.invariant_values.len(), 2);
        assert_eq!(
            descriptor.invariant_values[0],
            (0, [
                0x11, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            ])
        );
        assert_ne!(
            descriptor.invariant_values[0].1,
            [
                0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                0x00, 0x00, 0x00, 0x00, 0x00, 0x11,
            ]
        );
        assert_eq!(
            descriptor.invariant_values[1],
            (2, [
                0xaa, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            ])
        );
    }

    #[test]
    fn test_check_admission_accepts_matching_candidate_and_builds_table() {
        let a = &[0x60, 0x11, 0x60, 0x01, 0x60, 0xaa, 0x00];
        let b = &[0x60, 0x11, 0x60, 0x02, 0x60, 0xaa, 0x00];
        let variance = analyze_skeleton_group(&[a, b]);
        let descriptor = AdmissionDescriptor::from_bytecode(0xbeef, a, &variance, DescriptorSource::Widening);

        let table = check_admission(0xbeef, b, &descriptor).unwrap();
        let expected = build_data_table(b, &variance);

        assert_eq!(table.data, expected.data);
    }

    #[test]
    fn test_check_admission_returns_empty_table_for_all_invariant_family() {
        let a = &[0x60, 0x11, 0x60, 0xaa, 0x00];
        let variance = analyze_skeleton_group(&[a]);
        let descriptor = AdmissionDescriptor::from_bytecode(0x99, a, &variance, DescriptorSource::Widening);

        let table = check_admission(0x99, a, &descriptor).unwrap();
        assert!(table.data.is_empty());
    }

    #[test]
    fn test_check_admission_rejects_invariant_mismatch() {
        let a = &[0x60, 0x11, 0x60, 0x01, 0x60, 0xaa, 0x00];
        let b = &[0x60, 0x22, 0x60, 0x02, 0x60, 0xaa, 0x00];
        let variance =
            analyze_skeleton_group(&[a, &[0x60, 0x11, 0x60, 0x02, 0x60, 0xaa, 0x00]]);
        let descriptor = AdmissionDescriptor::from_bytecode(0xbeef, a, &variance, DescriptorSource::Widening);

        assert!(matches!(
            check_admission(0xbeef, b, &descriptor),
            Err(AdmissionError::Mismatch(AdmissionMismatch::InvariantMismatch {
                push_ordinal: 0,
                ..
            }))
        ));
    }

    #[test]
    fn test_check_admission_rejects_skeleton_fingerprint_mismatch() {
        let a = &[0x60, 0x11, 0x60, 0x01, 0x00];
        let variance = analyze_skeleton_group(&[a]);
        let descriptor = AdmissionDescriptor::from_bytecode(7, a, &variance, DescriptorSource::Widening);

        assert!(matches!(
            check_admission(8, a, &descriptor),
            Err(AdmissionError::Mismatch(
                AdmissionMismatch::SkeletonFingerprintMismatch
            ))
        ));
    }

    #[test]
    fn test_check_admission_accepts_all_variant_family() {
        let a = &[0x60, 0x01, 0x60, 0x02, 0x00];
        let b = &[0x60, 0x03, 0x60, 0x04, 0x00];
        let variance = analyze_skeleton_group(&[a, b]);
        let descriptor = AdmissionDescriptor::from_bytecode(5, a, &variance, DescriptorSource::Widening);

        let table = check_admission(5, b, &descriptor).unwrap();
        assert_eq!(table.data.len(), 64);
    }

    #[test]
    fn test_check_admission_matches_truncated_immediate_behavior() {
        let a = &[0x61, 0x12, 0x00];
        let variance = analyze_skeleton_group(&[a]);
        let descriptor = AdmissionDescriptor::from_bytecode(3, a, &variance, DescriptorSource::Widening);

        let table = check_admission(3, a, &descriptor).unwrap();
        assert!(table.data.is_empty());
    }

    #[test]
    fn test_validate_descriptor_rejects_overlapping_ordinals() {
        let descriptor = AdmissionDescriptor {
            descriptor_version: 1,
            family_version: 0,
            source: DescriptorSource::Widening,
            skeleton_fingerprint: 7,
            variant_positions: vec![1],
            invariant_values: vec![(1, [0u8; 32])],
        };

        assert_eq!(
            descriptor.validate(),
            Err(DescriptorError::OverlappingOrdinals { push_ordinal: 1 })
        );
    }

    #[test]
    fn test_validate_descriptor_rejects_non_monotonic_variant_positions() {
        let descriptor = AdmissionDescriptor {
            descriptor_version: 1,
            family_version: 0,
            source: DescriptorSource::Widening,
            skeleton_fingerprint: 7,
            variant_positions: vec![2, 1],
            invariant_values: vec![],
        };

        assert_eq!(
            descriptor.validate(),
            Err(DescriptorError::NonMonotonicOrdinals)
        );
    }

    #[test]
    fn test_validate_descriptor_rejects_unsupported_version() {
        let descriptor = AdmissionDescriptor {
            descriptor_version: ADMISSION_DESCRIPTOR_VERSION + 1,
            family_version: 0,
            source: DescriptorSource::Widening,
            skeleton_fingerprint: 7,
            variant_positions: vec![],
            invariant_values: vec![],
        };

        assert_eq!(
            descriptor.validate(),
            Err(DescriptorError::UnsupportedVersion(ADMISSION_DESCRIPTOR_VERSION + 1))
        );
    }

    /// Real EIP-1167 minimal proxy bytecodes from Base Mainnet block 38004930.
    /// All 10 share skeleton bf4abe9c82c9be73 (45 bytes, 1 variant PUSH20 = the
    /// delegate address, 1 invariant PUSH1 = 0x2b).
    #[test]
    fn test_admission_with_real_eip1167_proxies() {
        let proxies: [&[u8]; 10] = [
            &hex_literal::hex!("363d3d373d3d3d363d7350fc21f951bc42421815e104d21c5f094da9e70c5af43d82803e903d91602b57fd5bf3"),
            &hex_literal::hex!("363d3d373d3d3d363d738f41018a8a6e64043d842ae73fffae015a1113495af43d82803e903d91602b57fd5bf3"),
            &hex_literal::hex!("363d3d373d3d3d363d737cad62748ddf516cf85bc2c05c14786d84cf861c5af43d82803e903d91602b57fd5bf3"),
            &hex_literal::hex!("363d3d373d3d3d363d73ec8e5342b19977b4ef8892e02d8daecfa13158315af43d82803e903d91602b57fd5bf3"),
            &hex_literal::hex!("363d3d373d3d3d363d7388cc4e08c7608723f3e44e17ac669fb43b6a83135af43d82803e903d91602b57fd5bf3"),
            &hex_literal::hex!("363d3d373d3d3d363d73942e97a4c6fdc38b4cd1c0298d37d81fdd8e5a165af43d82803e903d91602b57fd5bf3"),
            &hex_literal::hex!("363d3d373d3d3d363d73c80c882c4d8b46700a04a15e7492f6d075b7e8035af43d82803e903d91602b57fd5bf3"),
            &hex_literal::hex!("363d3d373d3d3d363d73d3c6092eaa200edb6830180f20d1cfaab53fe99a5af43d82803e903d91602b57fd5bf3"),
            &hex_literal::hex!("363d3d373d3d3d363d73e26dc80e2b6a08a5d23487e57c3e13a7dfc85f5af43d82803e903d91602b57fd5bf3"),
            &hex_literal::hex!("363d3d373d3d3d363d7310ee18f2789bbf68a2d2c41df5b7c60b08dedd5af43d82803e903d91602b57fd5bf3"),
        ];

        let refs: Vec<&[u8]> = proxies.iter().map(|p| *p).collect();
        let variance = analyze_skeleton_group(&refs);

        let anchor = proxies[0];
        let descriptor = AdmissionDescriptor::from_bytecode(0xbf4abe9c, anchor, &variance, DescriptorSource::Eip1167Clone);

        for (i, candidate) in proxies.iter().enumerate() {
            let table = check_admission(0xbf4abe9c, candidate, &descriptor)
                .unwrap_or_else(|e| panic!("member {} rejected: {:?}", i, e));
            let expected = build_data_table(candidate, &variance);
            assert_eq!(
                table.data, expected.data,
                "data table mismatch for member {}",
                i
            );
        }
    }
}
