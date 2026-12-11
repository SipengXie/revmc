//! Arrival-order replay of family admission policies. No compilation.
//!
//! Walks the corpus block by block, records the block in which each bytecode
//! first appears, groups bytecodes into EMSE families, and replays each
//! family's members in arrival order under five admission policies:
//!
//! - `conservative`: the camera-ready rule. A member that changes a baked
//!   invariant is rejected to per-hash compilation.
//! - `widening`: a non-jump invariant mismatch promotes the position to
//!   variant and recompiles the shared artifact once (immediate trigger).
//!   Existing members rebuild their tables lazily.
//! - `versioned`: as widening, but old members keep the old artifact, so no
//!   table rebuilds.
//! - `all_variant`: every non-jump position is a table load from the start.
//! - `descriptor`: the family's hindsight split is known at the first member
//!   (a reuse descriptor exists), so no member takes the Naive path.
//!
//! Under every policy a member whose static-jump PUSH differs from the
//! family's takes the per-hash path (paper §4, folded control flow).
//!
//! The JSON output also carries, per family, the member addresses seen in the
//! state snapshots and the byte offsets of the hindsight variant PUSHes, which
//! the descriptor-coverage script joins with Sourcify's immutableReferences.

#[path = "../bin_common.rs"]
#[allow(dead_code)]
mod bin_common;

#[path = "../skelot_common.rs"]
#[allow(dead_code)]
mod skelot_common;

use std::collections::HashMap;
use std::path::Path;
use std::time::Instant;

use clap::Parser;
use revm::bytecode::Bytecode;
use revm::primitives::{Address, B256, U256};
use revmc::emse::{bytecode_view, group_skeleton_families, SkeletonMode};
use revmc::skeleton::{
    analyze_skeleton_group_with_mode, extract_push_immediates, skip_logic_push_mask,
    ClassifyMode, PushClassification,
};
use serde::Serialize;

use crate::skelot_common::{should_skip_bytes, CacheSnapshot};

#[derive(Parser)]
#[command(name = "arrival_replay")]
struct Args {
    #[arg(long)]
    bench_dir: String,
    #[arg(long, default_value_t = 38004930)]
    start_block: u64,
    #[arg(long, default_value_t = 10000)]
    block_count: u64,
    /// JSON output path.
    #[arg(long)]
    out: String,
    /// Addresses to keep per code hash (for the coverage join).
    #[arg(long, default_value_t = 3)]
    addresses_per_code: usize,
    /// Real descriptor seeds: JSON {skel_hash: {source, offsets: [PUSH opcode byte offsets]}}
    /// from descriptor_seeds.py (Sourcify immutableReferences + EIP-1167). Families
    /// absent from the file have no descriptor and form at their second member.
    #[arg(long)]
    seed: Option<String>,
}

#[derive(serde::Deserialize)]
struct Seed {
    source: String,
    offsets: Vec<usize>,
}

struct Arrival {
    bytecode: Vec<u8>,
    first_block: u64,
    addresses: Vec<Address>,
}

/// Block-ordered scan: the first block that loads a code hash is its arrival.
fn collect_arrivals(bench_dir: &Path, start: u64, count: u64, addr_cap: usize) -> HashMap<B256, Arrival> {
    let mut all: HashMap<B256, Arrival> = HashMap::new();
    let (mut unreadable, mut undecodable, mut skipped) = (0u64, 0u64, 0u64);
    for bn in start..start + count {
        let path = bench_dir.join(format!("states/{bn}.bin"));
        let Ok(data) = std::fs::read(&path) else {
            unreadable += 1;
            continue;
        };
        let Ok(snapshot): Result<CacheSnapshot, _> = bincode::deserialize(&data) else {
            undecodable += 1;
            continue;
        };
        for (hash, bytecode) in &snapshot.codes {
            let raw: &[u8] = match bytecode {
                Bytecode::LegacyAnalyzed(a) => {
                    let b = a.bytecode();
                    &b[..a.original_len().min(b.len())]
                }
                other => other.original_byte_slice(),
            };
            if should_skip_bytes(raw) {
                skipped += 1;
                continue;
            }
            all.entry(*hash).or_insert_with(|| Arrival {
                bytecode: raw.to_vec(),
                first_block: bn,
                addresses: Vec::new(),
            });
        }
        // Sorted so the capped address list is the same on every run.
        let mut accounts: Vec<_> = snapshot.accounts.iter().collect();
        accounts.sort_unstable_by_key(|(addr, _)| **addr);
        for (addr, acct) in accounts {
            let Some(info) = &acct.info else { continue };
            if let Some(a) = all.get_mut(&info.code_hash) {
                if a.addresses.len() < addr_cap && !a.addresses.contains(addr) {
                    a.addresses.push(*addr);
                }
            }
        }
    }
    eprintln!(
        "scan: {} bytecodes, {unreadable} unreadable + {undecodable} undecodable state files, {skipped} skipped (0xEF/empty)",
        all.len()
    );
    all
}

/// EVM semantics: a truncated immediate is zero-extended on the right.
fn push_value(imm: &[u8], declared_len: usize) -> U256 {
    let missing = declared_len.saturating_sub(imm.len());
    U256::from_be_slice(imm) << (8 * missing)
}

/// Byte offset of the opcode byte and declared width, per PUSH1..PUSH32 ordinal.
fn push_offsets(bytecode: &[u8]) -> Vec<(usize, usize)> {
    let mut out = Vec::new();
    let mut i = 0usize;
    while i < bytecode.len() {
        let op = bytecode[i];
        if (0x60..=0x7f).contains(&op) {
            let n = (op - 0x5f) as usize;
            out.push((i, n));
            i += 1 + n;
        } else {
            i += 1;
        }
    }
    out
}

#[derive(Default, Serialize, Clone)]
struct PolicyTotals {
    /// Members compiled on the Naive per-hash path because no family artifact
    /// existed yet (first members).
    first_member_naive: usize,
    /// Members rejected to per-hash because they changed a baked invariant.
    rejected: usize,
    /// Members sent to per-hash because a static-jump target differs.
    jump_fallback: usize,
    /// Family artifacts compiled, including recompiles.
    family_compiles: usize,
    /// Recompiles of an existing family artifact (widening / versioned).
    recompiles: usize,
    /// Members served by a shared artifact with only a table build.
    admitted_by_table: usize,
    /// Member tables rebuilt because the artifact they run changed layout.
    tables_rebuilt: usize,
    /// PUSH positions lowered as table loads at the end of the replay
    /// (compare with the hindsight variant count: the excess is the
    /// superset cost of seeding from a descriptor).
    table_positions: usize,
}

impl PolicyTotals {
    fn add(&mut self, o: &PolicyTotals) {
        self.first_member_naive += o.first_member_naive;
        self.rejected += o.rejected;
        self.jump_fallback += o.jump_fallback;
        self.family_compiles += o.family_compiles;
        self.recompiles += o.recompiles;
        self.admitted_by_table += o.admitted_by_table;
        self.tables_rebuilt += o.tables_rebuilt;
        self.table_positions += o.table_positions;
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Policy {
    Conservative,
    Widening,
    Versioned,
    AllVariant,
    /// Hindsight split known at the first member: an upper bound.
    DescriptorOracle,
    /// Real descriptor (solc immutables / EIP-1167) at the first member when
    /// one exists, widening on everything else.
    DescriptorReal,
    /// Real descriptor at the first member when one exists, conservative
    /// rejection on everything else (no widening): isolates the descriptor's
    /// share of DescriptorReal.
    DescriptorOnly,
}

const POLICIES: [(Policy, &str); 7] = [
    (Policy::Conservative, "conservative"),
    (Policy::Widening, "widening"),
    (Policy::Versioned, "versioned"),
    (Policy::AllVariant, "all_variant"),
    (Policy::DescriptorOracle, "descriptor_oracle"),
    (Policy::DescriptorReal, "descriptor_real"),
    (Policy::DescriptorOnly, "descriptor_only"),
];

/// One compile of a family artifact: the member (arrival index) whose
/// admission triggered it and the PUSH ordinals lowered as table loads.
#[derive(Serialize, Clone)]
struct CompileEvent {
    at_member: usize,
    variant_ordinals: Vec<usize>,
}

/// Variant masks a policy compiles for one family; the explicit-mask compile
/// path builds artifacts from exactly these ordinal lists.
#[derive(Serialize, Clone)]
struct PolicyVariantSets {
    final_variant_ordinals: Vec<usize>,
    compile_events: Vec<CompileEvent>,
}

struct FamilyReplay {
    totals: PolicyTotals,
    /// Member indices (arrival order) at which a recompile fired.
    recompile_at: Vec<usize>,
    /// Variant positions at the end of the replay.
    final_variants: usize,
    sets: PolicyVariantSets,
}

fn variant_ordinals(baked: &[Option<U256>]) -> Vec<usize> {
    baked.iter().enumerate().filter(|(_, b)| b.is_none()).map(|(k, _)| k).collect()
}

/// Replay one family. `vals[m][k]` is member m's value at PUSH ordinal k;
/// `skip[k]` marks a PUSH consumed by an adjacent static JUMP/JUMPI;
/// `hindsight` is the batch classification over all members.
fn replay_family(
    policy: Policy,
    vals: &[Vec<U256>],
    skip: &[bool],
    hindsight: &[bool],
    seed: Option<&[bool]>,
) -> FamilyReplay {
    let n_push = skip.len();
    let mut t = PolicyTotals::default();
    let mut recompile_at = Vec::new();
    // baked[k] = Some(v): compiled as constant v; None: table load.
    let mut baked: Vec<Option<U256>> = Vec::new();
    let mut formed = false;
    let mut founder: Option<usize> = None;
    let mut admitted_members = 0usize; // members currently served by the shared artifact
    let mut compile_events = Vec::new();

    for (m, v) in vals.iter().enumerate() {
        if !formed {
            let seeded: Option<&[bool]> = match policy {
                Policy::DescriptorOracle => Some(hindsight),
                Policy::DescriptorReal | Policy::DescriptorOnly => seed,
                _ => None,
            };
            match (seeded, founder) {
                (Some(split), None) => {
                    // A descriptor exists: compile the family artifact at the first member.
                    baked = (0..n_push)
                        .map(|k| if split[k] && !skip[k] { None } else { Some(v[k]) })
                        .collect();
                    formed = true;
                    t.family_compiles += 1;
                    compile_events.push(CompileEvent { at_member: m, variant_ordinals: variant_ordinals(&baked) });
                    admitted_members = 1;
                    t.admitted_by_table += 1;
                    continue;
                }
                (_, None) => {
                    founder = Some(m);
                    t.first_member_naive += 1;
                    continue;
                }
                (_, Some(f)) => {
                    let fv = &vals[f];
                    // A static-jump divergence from the founder: per-hash path.
                    if (0..n_push).any(|k| skip[k] && fv[k] != v[k]) {
                        t.jump_fallback += 1;
                        continue;
                    }
                    baked = (0..n_push)
                        .map(|k| match policy {
                            Policy::AllVariant => if skip[k] { Some(v[k]) } else { None },
                            _ => if fv[k] == v[k] { Some(v[k]) } else { None },
                        })
                        .collect();
                    formed = true;
                    // If the second member matches the founder at every PUSH, the
                    // founder's per-hash artifact already serves both (all constants
                    // baked; CODESIZE/CODECOPY are runtime-indirect). Only a split
                    // with at least one table load needs a new artifact.
                    if baked.iter().any(|b| b.is_none()) {
                        t.family_compiles += 1;
                        compile_events.push(CompileEvent { at_member: m, variant_ordinals: variant_ordinals(&baked) });
                    }
                    // Founder and second member both run the shared artifact.
                    admitted_members = 2;
                    t.admitted_by_table += 1;
                    continue;
                }
            }
        }

        let mismatched: Vec<usize> =
            (0..n_push).filter(|&k| matches!(baked[k], Some(b) if b != v[k])).collect();
        if mismatched.iter().any(|&k| skip[k]) {
            t.jump_fallback += 1;
            continue;
        }
        if mismatched.is_empty() {
            t.admitted_by_table += 1;
            admitted_members += 1;
            continue;
        }
        match policy {
            Policy::Conservative | Policy::AllVariant | Policy::DescriptorOracle | Policy::DescriptorOnly => {
                // AllVariant and the oracle only bake jump targets (handled
                // above) or hindsight-invariant positions, which never
                // mismatch; a mismatch here is a conservative rejection.
                t.rejected += 1;
            }
            Policy::Widening | Policy::Versioned | Policy::DescriptorReal => {
                for &k in &mismatched {
                    baked[k] = None;
                }
                t.recompiles += 1;
                t.family_compiles += 1;
                compile_events.push(CompileEvent { at_member: m, variant_ordinals: variant_ordinals(&baked) });
                recompile_at.push(m);
                if policy != Policy::Versioned {
                    t.tables_rebuilt += admitted_members;
                }
                t.admitted_by_table += 1;
                admitted_members += 1;
            }
        }
    }
    let final_variant_ordinals = if formed { variant_ordinals(&baked) } else { Vec::new() };
    let final_variants = final_variant_ordinals.len();
    t.table_positions = final_variants;
    FamilyReplay {
        totals: t,
        recompile_at,
        final_variants,
        sets: PolicyVariantSets { final_variant_ordinals, compile_events },
    }
}

#[derive(Serialize)]
struct MemberOut {
    code_hash: String,
    first_block: u64,
    addresses: Vec<String>,
}

#[derive(Serialize)]
struct VariantPush {
    ordinal: usize,
    byte_offset: usize,
    width: usize,
}

#[derive(Serialize)]
struct FamilyOut {
    skel_hash: String,
    size: usize,
    push_count: usize,
    hindsight_variants: usize,
    jump_target_pushes: usize,
    /// Hindsight variant positions that feed a static jump (family-splitting).
    jump_variants: usize,
    /// EIP-1167 minimal proxy: 45 bytes, one PUSH20 (the implementation).
    eip1167: bool,
    widening_recompile_at: Vec<usize>,
    widening_final_variants: usize,
    per_policy: HashMap<String, PolicyTotals>,
    /// Per policy: final variant ordinals and every compile's ordinals.
    variant_sets: std::collections::BTreeMap<String, PolicyVariantSets>,
    variant_pushes: Vec<VariantPush>,
    members: Vec<MemberOut>,
}

#[derive(Serialize)]
struct Output {
    bench_dir: String,
    start_block: u64,
    block_count: u64,
    bytecodes: usize,
    families: usize,
    family_members: usize,
    per_hash_singletons_and_g1: usize,
    hindsight_variant_positions: usize,
    seeded_families: usize,
    totals: HashMap<String, PolicyTotals>,
    /// Families by number of widening recompiles: index = recompiles.
    widening_recompile_histogram: Vec<usize>,
    families_detail: Vec<FamilyOut>,
}

fn main() {
    let args = Args::parse();
    let t0 = Instant::now();
    let arrivals = collect_arrivals(
        Path::new(&args.bench_dir),
        args.start_block,
        args.block_count,
        args.addresses_per_code,
    );
    eprintln!("scan done in {:.1}s", t0.elapsed().as_secs_f64());

    let contracts: HashMap<B256, Vec<u8>> =
        arrivals.iter().map(|(h, a)| (*h, a.bytecode.clone())).collect();
    let grouping = group_skeleton_families(&contracts, SkeletonMode::Emse);
    eprintln!(
        "grouping: {} families, {} per-hash, g1 rejected {} skeletons / {} members",
        grouping.families.len(),
        grouping.per_hash.len(),
        grouping.stats.g1_rejected_skeletons,
        grouping.stats.g1_rejected_members
    );

    let seeds: HashMap<String, Seed> = match &args.seed {
        Some(p) => serde_json::from_slice(&std::fs::read(p).expect("read seed file")).expect("parse seed file"),
        None => HashMap::new(),
    };
    let mut seeded_families = 0usize;
    let mut hindsight_total = 0usize;
    let mut totals: HashMap<String, PolicyTotals> =
        POLICIES.iter().map(|(_, n)| (n.to_string(), PolicyTotals::default())).collect();
    let mut hist: Vec<usize> = Vec::new();
    let mut details = Vec::new();
    let mut family_members = 0usize;

    for fam in &grouping.families {
        let mut members: Vec<B256> = fam.members.clone();
        members.sort_by_key(|h| (arrivals[h].first_block, *h));
        family_members += members.len();
        // Analyse the suffix-stripped view: PUSH ordinals must not count bytes in the metadata trailer.
        let bytes: Vec<&[u8]> = members.iter().map(|h| bytecode_view(&arrivals[h].bytecode, SkeletonMode::Emse)).collect();
        let hindsight_var = analyze_skeleton_group_with_mode(&bytes, ClassifyMode::Auto);
        let hindsight: Vec<bool> = hindsight_var
            .pushes
            .iter()
            .map(|p| matches!(p, PushClassification::Variant { .. }))
            .collect();
        let skip = skip_logic_push_mask(bytes[0]);
        assert_eq!(skip.len(), hindsight.len());
        let vals: Vec<Vec<U256>> = bytes
            .iter()
            .map(|b| extract_push_immediates(b).iter().map(|(n, imm)| push_value(imm, *n)).collect())
            .collect();
        let offsets = push_offsets(bytes[0]);
        assert_eq!(offsets.len(), skip.len());
        hindsight_total += hindsight.iter().filter(|&&v| v).count();
        let skel_key = format!("{:016x}", fam.skel_hash);
        let seed_mask: Option<Vec<bool>> = seeds.get(&skel_key).map(|sd| {
            seeded_families += 1;
            let set: std::collections::HashSet<usize> = sd.offsets.iter().copied().collect();
            let _ = &sd.source;
            offsets.iter().map(|(o, _)| set.contains(o)).collect()
        });

        let mut per_policy = HashMap::new();
        let mut variant_sets = std::collections::BTreeMap::new();
        let mut widening_at = Vec::new();
        let mut widening_final = 0;
        for (p, name) in POLICIES {
            let r = replay_family(p, &vals, &skip, &hindsight, seed_mask.as_deref());
            totals.get_mut(name).unwrap().add(&r.totals);
            if p == Policy::Widening {
                widening_at = r.recompile_at.clone();
                widening_final = r.final_variants;
                let n = r.recompile_at.len();
                if hist.len() <= n {
                    hist.resize(n + 1, 0);
                }
                hist[n] += 1;
            }
            per_policy.insert(name.to_string(), r.totals);
            variant_sets.insert(name.to_string(), r.sets);
        }

        let variant_pushes: Vec<VariantPush> = (0..skip.len())
            .filter(|&k| hindsight[k])
            .map(|k| VariantPush { ordinal: k, byte_offset: offsets[k].0, width: offsets[k].1 })
            .collect();
        details.push(FamilyOut {
            skel_hash: skel_key.clone(),
            size: members.len(),
            push_count: skip.len(),
            hindsight_variants: hindsight.iter().filter(|&&v| v).count(),
            jump_target_pushes: skip.iter().filter(|&&s| s).count(),
            jump_variants: (0..skip.len()).filter(|&k| skip[k] && hindsight[k]).count(),
            eip1167: bytes[0].len() == 45
                && bytes[0].starts_with(&[0x36, 0x3d, 0x3d, 0x37, 0x3d, 0x3d, 0x3d, 0x36, 0x3d, 0x73])
                && bytes[0][30..] == [0x5a, 0xf4, 0x3d, 0x82, 0x80, 0x3e, 0x90, 0x3d, 0x91, 0x60, 0x2b, 0x57, 0xfd, 0x5b, 0xf3],
            widening_recompile_at: widening_at,
            widening_final_variants: widening_final,
            per_policy,
            variant_sets,
            variant_pushes,
            members: members
                .iter()
                .map(|h| MemberOut {
                    code_hash: format!("{h:#x}"),
                    first_block: arrivals[h].first_block,
                    addresses: arrivals[h].addresses.iter().map(|a| format!("{a:#x}")).collect(),
                })
                .collect(),
        });
    }

    let out = Output {
        bench_dir: args.bench_dir.clone(),
        start_block: args.start_block,
        block_count: args.block_count,
        bytecodes: arrivals.len(),
        families: grouping.families.len(),
        family_members,
        per_hash_singletons_and_g1: grouping.per_hash.len(),
        hindsight_variant_positions: hindsight_total,
        seeded_families,
        totals: totals.clone(),
        widening_recompile_histogram: hist.clone(),
        families_detail: details,
    };
    std::fs::write(&args.out, serde_json::to_vec_pretty(&out).unwrap()).unwrap();

    println!(
        "families {}  members {}  per-hash {}  hindsight variant positions {}  seeded families {}",
        out.families, out.family_members, out.per_hash_singletons_and_g1, hindsight_total, seeded_families
    );
    println!("{:<18} {:>9} {:>9} {:>9} {:>9} {:>9} {:>9} {:>9} {:>9}", "policy", "naive1st", "rejected", "jumpfb", "famcomp", "recomp", "admitted", "tblrebld", "tblpos");
    for (_, name) in POLICIES {
        let t = &totals[name];
        println!(
            "{:<18} {:>9} {:>9} {:>9} {:>9} {:>9} {:>9} {:>9} {:>9}",
            name, t.first_member_naive, t.rejected, t.jump_fallback, t.family_compiles, t.recompiles, t.admitted_by_table, t.tables_rebuilt, t.table_positions
        );
    }
    println!("widening recompiles per family (count by #recompiles): {:?}", hist);
    eprintln!("done in {:.1}s", t0.elapsed().as_secs_f64());
}
