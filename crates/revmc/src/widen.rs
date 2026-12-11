//! Online admission of skeleton-family members in arrival order.
//!
//! [`FamilyAdmission`] decides, member by member, what the runtime must do:
//! compile the first member per hash (it founds the family), compile the
//! family artifact (at the second member, or at the first one when a reuse
//! descriptor exists), admit a member with only a data-table build, widen the
//! family when a member differs at a baked position, or send a member whose
//! static-jump PUSH differs to per-hash compilation. The rules are the ones
//! the arrival-order replay (`arrival_replay`) simulates, so the online
//! runtime's family compile sequence can be checked against it.
//!
//! Only admission lives here; compiling, loading, and migrating members to a
//! new artifact version are the caller's job.

use crate::skeleton::{
    ClassifyMode, ExplicitMaskError, ImmDataTable, analyze_skeleton_group_with_mask,
    extract_push_immediates, normalize_push_immediate, skip_logic_push_mask,
};
use crate::skeleton_admission::{
    AdmissionDescriptor, AdmissionError, DescriptorError, DescriptorSource, check_admission,
};

/// Online admission policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OnlinePolicy {
    /// A member that differs at a baked position is rejected to per-hash.
    Conservative,
    /// A member that differs at baked non-jump positions makes them variant
    /// and recompiles the family artifact.
    Widening,
    /// Widening, plus a reuse descriptor (when one exists) compiles the
    /// family artifact at the first member.
    DescriptorReal,
}

impl OnlinePolicy {
    /// Stable tag used in CLI flags and output files.
    pub fn as_str(self) -> &'static str {
        match self {
            OnlinePolicy::Conservative => "conservative",
            OnlinePolicy::Widening => "widening",
            OnlinePolicy::DescriptorReal => "descriptor_real",
        }
    }
}

impl core::str::FromStr for OnlinePolicy {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "conservative" => Ok(OnlinePolicy::Conservative),
            "widening" => Ok(OnlinePolicy::Widening),
            "descriptor_real" => Ok(OnlinePolicy::DescriptorReal),
            other => Err(format!(
                "unknown policy '{other}', expected descriptor_real|widening|conservative"
            )),
        }
    }
}

/// A reuse descriptor known before the family's first member arrives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Seed {
    /// Variant mask over the skeleton's PUSH ordinals.
    pub mask: Vec<bool>,
    /// Where the variant set came from.
    pub source: DescriptorSource,
}

/// What the runtime must do with one arriving member.
#[derive(Debug)]
pub enum MemberOutcome {
    /// No family artifact and no descriptor yet: compile this member per
    /// hash. It founds the family.
    Founder,
    /// Compile the family artifact for `descriptor` (version 0 of the
    /// family); this member runs on it with `table`.
    FamilyCompile {
        /// Layout of the artifact to compile.
        descriptor: AdmissionDescriptor,
        /// This member's table for that layout.
        table: ImmDataTable,
    },
    /// The family formed at its second member, which equals the founder at
    /// every PUSH: no position is a table load, so the founder's per-hash
    /// artifact serves this member and no family artifact is compiled.
    FormedOnFounder {
        /// Version 0 of the family, with no variant position.
        descriptor: AdmissionDescriptor,
    },
    /// The member matches every baked value of the current version.
    Admitted {
        /// The family version that serves the member.
        family_version: u32,
        /// The member's table for that version's layout.
        table: ImmDataTable,
    },
    /// The member differs at baked non-jump positions: they become variant
    /// and the family artifact is recompiled as `descriptor`.
    Recompile {
        /// Layout of the widened artifact (family version + 1).
        descriptor: AdmissionDescriptor,
        /// Ordinals that became variant.
        promoted: Vec<u32>,
        /// This member's table for the widened layout.
        table: ImmDataTable,
    },
    /// Conservative policy: the member differs at baked positions and is
    /// compiled per hash.
    Rejected {
        /// Baked ordinals where the member differs.
        push_ordinals: Vec<u32>,
    },
    /// The member differs at a PUSH feeding a static JUMP/JUMPI and is
    /// compiled per hash.
    JumpFallback {
        /// Static-jump ordinals where the member differs.
        push_ordinals: Vec<u32>,
    },
}

/// Admission failure: a malformed seed or descriptor. Never a recoverable
/// condition; callers abort.
#[derive(Debug)]
pub enum WidenError {
    /// The seed mask cannot be applied to the member.
    Mask(ExplicitMaskError),
    /// A descriptor check failed.
    Admission(AdmissionError),
}

impl core::fmt::Display for WidenError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            WidenError::Mask(e) => write!(f, "seed mask: {e}"),
            WidenError::Admission(e) => write!(f, "admission: {e:?}"),
        }
    }
}

impl std::error::Error for WidenError {}

impl From<ExplicitMaskError> for WidenError {
    fn from(e: ExplicitMaskError) -> Self {
        WidenError::Mask(e)
    }
}

impl From<AdmissionError> for WidenError {
    fn from(e: AdmissionError) -> Self {
        WidenError::Admission(e)
    }
}

/// Admission state of one skeleton family under an [`OnlinePolicy`].
/// Members are fed as the mode's bytecode view (EMSE: suffix-stripped).
#[derive(Debug)]
pub struct FamilyAdmission {
    fingerprint: u64,
    policy: OnlinePolicy,
    skip: Vec<bool>,
    seed: Option<Seed>,
    founder: Option<Vec<u8>>,
    current: Option<AdmissionDescriptor>,
    members: usize,
}

impl FamilyAdmission {
    /// Start a family whose skeleton is that of `first_view`. `seed` is only
    /// accepted under [`OnlinePolicy::DescriptorReal`].
    ///
    /// # Panics
    /// If a seed is given under another policy.
    pub fn new(
        fingerprint: u64,
        policy: OnlinePolicy,
        first_view: &[u8],
        seed: Option<Seed>,
    ) -> Self {
        assert!(
            seed.is_none() || policy == OnlinePolicy::DescriptorReal,
            "a seed is only used by the descriptor_real policy"
        );
        Self {
            fingerprint,
            policy,
            skip: skip_logic_push_mask(first_view),
            seed,
            founder: None,
            current: None,
            members: 0,
        }
    }

    /// The current family version's descriptor, once the family has formed.
    pub fn current(&self) -> Option<&AdmissionDescriptor> {
        self.current.as_ref()
    }

    /// Members fed so far.
    pub fn members(&self) -> usize {
        self.members
    }

    /// Mask of PUSHes feeding a static JUMP/JUMPI.
    pub fn skip_mask(&self) -> &[bool] {
        &self.skip
    }

    /// Decide what to do with the next member in arrival order.
    pub fn admit(&mut self, view: &[u8]) -> Result<MemberOutcome, WidenError> {
        self.members += 1;
        let fp = self.fingerprint;
        let Some(current) = &self.current else {
            if let Some(seed) = &self.seed {
                // A descriptor exists: compile the family artifact at the first member.
                let variance =
                    analyze_skeleton_group_with_mask(&[view], ClassifyMode::Explicit, Some(&seed.mask))?;
                let descriptor = AdmissionDescriptor::from_bytecode(fp, view, &variance, seed.source);
                let table = check_admission(fp, view, &descriptor)?;
                self.current = Some(descriptor.clone());
                return Ok(MemberOutcome::FamilyCompile { descriptor, table });
            }
            let Some(founder) = &self.founder else {
                self.founder = Some(view.to_vec());
                return Ok(MemberOutcome::Founder);
            };
            let diff = differing_positions(founder, view)?;
            let jumps: Vec<u32> = diff.iter().copied().filter(|&k| self.skip[k as usize]).collect();
            if !jumps.is_empty() {
                return Ok(MemberOutcome::JumpFallback { push_ordinals: jumps });
            }
            let mut mask = vec![false; self.skip.len()];
            for &k in &diff {
                mask[k as usize] = true;
            }
            let founder_view: &[u8] = founder;
            let variance = analyze_skeleton_group_with_mask(
                &[founder_view, view],
                ClassifyMode::Explicit,
                Some(&mask),
            )?;
            let descriptor =
                AdmissionDescriptor::from_bytecode(fp, founder_view, &variance, DescriptorSource::Widening);
            let table = check_admission(fp, view, &descriptor)?;
            self.current = Some(descriptor.clone());
            self.founder = None;
            return Ok(if descriptor.variant_positions().is_empty() {
                MemberOutcome::FormedOnFounder { descriptor }
            } else {
                MemberOutcome::FamilyCompile { descriptor, table }
            });
        };

        let mismatched = baked_mismatches(current, view)?;
        if mismatched.is_empty() {
            let table = check_admission(fp, view, current)?;
            return Ok(MemberOutcome::Admitted { family_version: current.family_version(), table });
        }
        let jumps: Vec<u32> =
            mismatched.iter().copied().filter(|&k| self.skip[k as usize]).collect();
        if !jumps.is_empty() {
            return Ok(MemberOutcome::JumpFallback { push_ordinals: jumps });
        }
        match self.policy {
            OnlinePolicy::Conservative => Ok(MemberOutcome::Rejected { push_ordinals: mismatched }),
            OnlinePolicy::Widening | OnlinePolicy::DescriptorReal => {
                let descriptor = current.widen(&mismatched);
                let table = check_admission(fp, view, &descriptor)?;
                self.current = Some(descriptor.clone());
                Ok(MemberOutcome::Recompile { descriptor, promoted: mismatched, table })
            }
        }
    }
}

/// PUSH ordinals where two bytecodes of the same skeleton carry different values.
fn differing_positions(a: &[u8], b: &[u8]) -> Result<Vec<u32>, WidenError> {
    let pa = extract_push_immediates(a);
    let pb = extract_push_immediates(b);
    if pa.len() != pb.len() {
        return Err(WidenError::Admission(AdmissionError::Descriptor(
            DescriptorError::PushCountMismatch { descriptor: pa.len(), candidate: pb.len() },
        )));
    }
    Ok((0..pa.len())
        .filter(|&k| {
            normalize_push_immediate(pa[k].1, pa[k].0) != normalize_push_immediate(pb[k].1, pb[k].0)
        })
        .map(|k| k as u32)
        .collect())
}

/// Baked ordinals of `descriptor` where `view` carries another value.
fn baked_mismatches(descriptor: &AdmissionDescriptor, view: &[u8]) -> Result<Vec<u32>, WidenError> {
    descriptor.validate().map_err(AdmissionError::Descriptor)?;
    let pushes = extract_push_immediates(view);
    if pushes.len() != descriptor.push_count() {
        return Err(WidenError::Admission(AdmissionError::Descriptor(
            DescriptorError::PushCountMismatch {
                descriptor: descriptor.push_count(),
                candidate: pushes.len(),
            },
        )));
    }
    Ok(descriptor
        .invariant_values()
        .iter()
        .filter(|(k, expected)| {
            let (n, imm) = pushes[*k as usize];
            normalize_push_immediate(imm, n) != *expected
        })
        .map(|(k, _)| *k)
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::skeleton::{analyze_skeleton_group, build_data_table, variant_ordinals};

    // PUSH1 a, PUSH1 b, PUSH1 c, STOP: no static jumps.
    fn plain(a: u8, b: u8, c: u8) -> Vec<u8> {
        vec![0x60, a, 0x60, b, 0x60, c, 0x00]
    }

    // PUSH1 t, JUMP, JUMPDEST@3, JUMPDEST@4, PUSH1 v, STOP: ordinal 0 feeds a jump.
    fn jumpy(t: u8, v: u8) -> Vec<u8> {
        vec![0x60, t, 0x56, 0x5b, 0x5b, 0x60, v, 0x00]
    }

    fn outcome_name(o: &MemberOutcome) -> &'static str {
        match o {
            MemberOutcome::Founder => "founder",
            MemberOutcome::FamilyCompile { .. } => "family_compile",
            MemberOutcome::FormedOnFounder { .. } => "formed_on_founder",
            MemberOutcome::Admitted { .. } => "admitted",
            MemberOutcome::Recompile { .. } => "recompile",
            MemberOutcome::Rejected { .. } => "rejected",
            MemberOutcome::JumpFallback { .. } => "jump_fallback",
        }
    }

    /// Real members of EMSE family e0b4b33831a4224e (see skeleton.rs tests).
    fn real_family() -> Vec<Vec<u8>> {
        include_str!("../testdata/skel_e0b4b33831a4224e.txt")
            .lines()
            .filter(|l| !l.starts_with('#'))
            .map(|l| {
                let full = alloy_primitives::hex::decode(l.split_whitespace().nth(1).unwrap()).unwrap();
                crate::emse::bytecode_view(&full, crate::emse::SkeletonMode::Emse).to_vec()
            })
            .collect()
    }

    #[test]
    fn widening_over_a_real_family_ends_at_the_batch_classification() {
        let fam = real_family();
        let mut adm = FamilyAdmission::new(0xe0b4, OnlinePolicy::Widening, &fam[0], None);
        let mut versions = 0u32;
        for (m, view) in fam.iter().enumerate() {
            match adm.admit(view).unwrap() {
                MemberOutcome::Founder => assert_eq!(m, 0),
                MemberOutcome::FamilyCompile { descriptor, table }
                | MemberOutcome::Recompile { descriptor, table, .. } => {
                    assert_eq!(descriptor.family_version(), versions);
                    versions += 1;
                    assert_eq!(table.data, build_data_table(view, &descriptor.variance()).data);
                }
                MemberOutcome::Admitted { table, .. } => {
                    let d = adm.current().unwrap();
                    assert_eq!(table.data, build_data_table(view, &d.variance()).data);
                }
                o => panic!("member {m}: unexpected {}", outcome_name(&o)),
            }
        }
        let refs: Vec<&[u8]> = fam.iter().map(|v| v.as_slice()).collect();
        assert_eq!(
            adm.current().unwrap().variant_positions(),
            variant_ordinals(&analyze_skeleton_group(&refs)).as_slice()
        );
    }

    #[test]
    fn real_static_jump_divergence_falls_back_to_per_hash() {
        // The one Base family (0ec92b5d1a2b3c7b, blocks 38004930..38014930)
        // whose members differ at a PUSH feeding a static jump. Arrival
        // order from arrival_replay: 0e1168d0.. (block 38005243),
        // f6ac0a06.. (38006967), 01da7045.. (38010481). arrival_replay's
        // widening policy compiles the family at member 1 with ordinals
        // [383, 385, 753, 755] and sends member 2 to per-hash.
        let fixture = include_str!("../testdata/skel_0ec92b5d1a2b3c7b.txt");
        let member = |prefix: &str| -> Vec<u8> {
            let line = fixture.lines().find(|l| l.starts_with(prefix)).unwrap();
            let full = alloy_primitives::hex::decode(line.split_whitespace().nth(1).unwrap()).unwrap();
            crate::emse::bytecode_view(&full, crate::emse::SkeletonMode::Emse).to_vec()
        };
        let arrivals = [member("0e1168d0"), member("f6ac0a06"), member("01da7045")];
        let mut fam = FamilyAdmission::new(0x0ec9, OnlinePolicy::Widening, &arrivals[0], None);
        assert!(matches!(fam.admit(&arrivals[0]).unwrap(), MemberOutcome::Founder));
        match fam.admit(&arrivals[1]).unwrap() {
            MemberOutcome::FamilyCompile { descriptor, .. } => {
                assert_eq!(descriptor.variant_positions(), &[383, 385, 753, 755])
            }
            o => panic!("member 1: unexpected {}", outcome_name(&o)),
        }
        match fam.admit(&arrivals[2]).unwrap() {
            MemberOutcome::JumpFallback { push_ordinals } => {
                assert!(!push_ordinals.is_empty());
                assert!(push_ordinals.iter().all(|&k| fam.skip_mask()[k as usize]));
            }
            o => panic!("member 2: unexpected {}", outcome_name(&o)),
        }
        assert_eq!(fam.current().unwrap().family_version(), 0, "a fallback must not widen");
    }

    #[test]
    fn widening_sequence_grows_the_variant_set_and_bumps_the_version() {
        let m = [plain(1, 2, 3), plain(1, 9, 3), plain(1, 8, 3), plain(5, 7, 3)];
        let mut fam = FamilyAdmission::new(7, OnlinePolicy::Widening, &m[0], None);
        assert!(matches!(fam.admit(&m[0]).unwrap(), MemberOutcome::Founder));
        match fam.admit(&m[1]).unwrap() {
            MemberOutcome::FamilyCompile { descriptor, table } => {
                assert_eq!(descriptor.variant_positions(), &[1]);
                assert_eq!(descriptor.family_version(), 0);
                assert_eq!(descriptor.source(), DescriptorSource::Widening);
                assert_eq!(table.data, build_data_table(&m[1], &descriptor.variance()).data);
            }
            o => panic!("unexpected {}", outcome_name(&o)),
        }
        assert!(matches!(
            fam.admit(&m[2]).unwrap(),
            MemberOutcome::Admitted { family_version: 0, .. }
        ));
        match fam.admit(&m[3]).unwrap() {
            MemberOutcome::Recompile { descriptor, promoted, table } => {
                assert_eq!(promoted, vec![0]);
                assert_eq!(descriptor.variant_positions(), &[0, 1]);
                assert_eq!(descriptor.family_version(), 1);
                assert_eq!(table.data, build_data_table(&m[3], &descriptor.variance()).data);
            }
            o => panic!("unexpected {}", outcome_name(&o)),
        }
        // The final set equals the batch classification over all members.
        let refs: Vec<&[u8]> = m.iter().map(|v| v.as_slice()).collect();
        assert_eq!(
            fam.current().unwrap().variant_positions(),
            variant_ordinals(&analyze_skeleton_group(&refs)).as_slice()
        );
    }

    #[test]
    fn conservative_rejects_where_widening_recompiles() {
        let m = [plain(1, 2, 3), plain(1, 9, 3), plain(5, 9, 3)];
        let mut fam = FamilyAdmission::new(7, OnlinePolicy::Conservative, &m[0], None);
        fam.admit(&m[0]).unwrap();
        fam.admit(&m[1]).unwrap();
        match fam.admit(&m[2]).unwrap() {
            MemberOutcome::Rejected { push_ordinals } => assert_eq!(push_ordinals, vec![0]),
            o => panic!("unexpected {}", outcome_name(&o)),
        }
        assert_eq!(fam.current().unwrap().family_version(), 0);
    }

    #[test]
    fn second_member_equal_to_founder_forms_without_a_family_compile() {
        let a = plain(1, 2, 3);
        let mut fam = FamilyAdmission::new(7, OnlinePolicy::Widening, &a, None);
        fam.admit(&a).unwrap();
        match fam.admit(&a).unwrap() {
            MemberOutcome::FormedOnFounder { descriptor } => {
                assert!(descriptor.variant_positions().is_empty())
            }
            o => panic!("unexpected {}", outcome_name(&o)),
        }
        // The next differing member widens version 0 into version 1.
        match fam.admit(&plain(1, 4, 3)).unwrap() {
            MemberOutcome::Recompile { descriptor, .. } => {
                assert_eq!(descriptor.family_version(), 1);
                assert_eq!(descriptor.variant_positions(), &[1]);
            }
            o => panic!("unexpected {}", outcome_name(&o)),
        }
    }

    #[test]
    fn static_jump_divergence_falls_back_at_formation_and_after() {
        let mut fam = FamilyAdmission::new(7, OnlinePolicy::Widening, &jumpy(3, 1), None);
        fam.admit(&jumpy(3, 1)).unwrap();
        match fam.admit(&jumpy(4, 1)).unwrap() {
            MemberOutcome::JumpFallback { push_ordinals } => assert_eq!(push_ordinals, vec![0]),
            o => panic!("unexpected {}", outcome_name(&o)),
        }
        assert!(fam.current().is_none(), "a jump fallback must not form the family");
        assert!(matches!(fam.admit(&jumpy(3, 2)).unwrap(), MemberOutcome::FamilyCompile { .. }));
        match fam.admit(&jumpy(4, 2)).unwrap() {
            MemberOutcome::JumpFallback { push_ordinals } => assert_eq!(push_ordinals, vec![0]),
            o => panic!("unexpected {}", outcome_name(&o)),
        }
    }

    #[test]
    fn seed_compiles_at_the_first_member_and_rejects_a_static_jump_mask() {
        let a = jumpy(3, 1);
        let seed = Seed { mask: vec![false, true], source: DescriptorSource::CompilerImmutables };
        let mut fam = FamilyAdmission::new(7, OnlinePolicy::DescriptorReal, &a, Some(seed));
        match fam.admit(&a).unwrap() {
            MemberOutcome::FamilyCompile { descriptor, .. } => {
                assert_eq!(descriptor.variant_positions(), &[1]);
                assert_eq!(descriptor.source(), DescriptorSource::CompilerImmutables);
            }
            o => panic!("unexpected {}", outcome_name(&o)),
        }
        assert!(matches!(fam.admit(&jumpy(3, 9)).unwrap(), MemberOutcome::Admitted { .. }));

        let bad = Seed { mask: vec![true, false], source: DescriptorSource::CompilerImmutables };
        let mut fam = FamilyAdmission::new(7, OnlinePolicy::DescriptorReal, &a, Some(bad));
        assert!(matches!(
            fam.admit(&a),
            Err(WidenError::Mask(ExplicitMaskError::StaticJumpVariant { push_ordinal: 0 }))
        ));
    }
}
