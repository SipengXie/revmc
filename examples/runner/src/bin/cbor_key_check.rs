//! Checks that adding one key/value pair to the Solidity CBOR metadata map of
//! a runtime bytecode leaves its EMSE family unchanged, and reports the
//! runtime code length of every family member (the code-deposit base for the
//! descriptor gas comparison).
//!
//! Input: the arrival_replay JSON (families in replay order, members with
//! code hash and first block, hindsight variant PUSH ordinals). Bytecodes are
//! read from the state snapshot of each member's first block.
//!
//! For the first member of the first `--count` families whose runtime code
//! ends in a solc metadata map (header 0xa1..0xb6, a "solc" text key), the
//! check builds a modified bytecode: map count + 1, the original pairs, then
//! the pair "skelot" -> bytes(8-byte skeleton hash || LEB128 hindsight variant
//! ordinals), and the 2-byte big-endian trailer length updated. It passes when
//! `bytecode_view(.., Emse)` of original and modified are byte-equal and
//! `group_skeleton_families` puts both in one family whose key equals the
//! replay's `skel_hash`. A negative control inserts the same pair (count
//! incremented) without updating the trailer length and expects the two
//! bytecodes to fall into different skeletons.

#[path = "../bin_common.rs"]
#[allow(dead_code)]
mod bin_common;

#[path = "../skelot_common.rs"]
#[allow(dead_code)]
mod skelot_common;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::Path;

use clap::Parser;
use revm::bytecode::Bytecode;
use revm::primitives::{keccak256, B256};
use revmc::emse::{bytecode_view, group_skeleton_families, SkeletonMode};
use serde::Serialize;

use crate::skelot_common::CacheSnapshot;

#[derive(Parser)]
struct Args {
    #[arg(long)]
    bench_dir: String,
    #[arg(long)]
    replay: String,
    #[arg(long)]
    out: String,
    #[arg(long, default_value_t = 20)]
    count: usize,
}

fn leb128(mut v: u64, out: &mut Vec<u8>) {
    loop {
        let b = (v & 0x7f) as u8;
        v >>= 7;
        if v == 0 {
            out.push(b);
            return;
        }
        out.push(b | 0x80);
    }
}

/// CBOR map entry: text key "skelot", byte-string value.
fn skelot_entry(skel_hash: u64, ordinals: &[u64]) -> Vec<u8> {
    let mut payload = skel_hash.to_be_bytes().to_vec();
    for &o in ordinals {
        leb128(o, &mut payload);
    }
    let mut e = vec![0x66];
    e.extend_from_slice(b"skelot");
    match payload.len() {
        n if n < 24 => e.push(0x40 | n as u8),
        n if n < 256 => e.extend_from_slice(&[0x58, n as u8]),
        n => e.extend_from_slice(&[0x59, (n >> 8) as u8, n as u8]),
    }
    e.extend_from_slice(&payload);
    e
}

/// (metadata start, metadata end) when the code ends in a solc metadata map
/// whose count can grow by one without changing the header width.
fn solc_trailer(code: &[u8]) -> Option<(usize, usize)> {
    let n = code.len();
    if n < 2 {
        return None;
    }
    let mlen = u16::from_be_bytes([code[n - 2], code[n - 1]]) as usize;
    if mlen == 0 || n < mlen + 2 {
        return None;
    }
    let start = n - 2 - mlen;
    let meta = &code[start..n - 2];
    let header_ok = (0xa1..=0xb6).contains(&meta[0]);
    let solc_key = meta.windows(5).any(|w| w == b"\x64solc");
    (header_ok && solc_key).then_some((start, n - 2))
}

fn with_entry(code: &[u8], start: usize, end: usize, entry: &[u8], update_len: bool) -> Vec<u8> {
    let mut out = code[..start].to_vec();
    out.push(code[start] + 1);
    out.extend_from_slice(&code[start + 1..end]);
    out.extend_from_slice(entry);
    if update_len {
        let mlen = (end - start + entry.len()) as u16;
        out.extend_from_slice(&mlen.to_be_bytes());
    } else {
        out.extend_from_slice(&code[end..]);
    }
    out
}

fn family_keys(a: &[u8], b: &[u8]) -> (usize, Vec<String>) {
    let ha = keccak256(a);
    let hb = keccak256(b);
    assert_ne!(ha, hb);
    let contracts: HashMap<B256, Vec<u8>> = [(ha, a.to_vec()), (hb, b.to_vec())].into_iter().collect();
    let g = group_skeleton_families(&contracts, SkeletonMode::Emse);
    (g.per_hash.len(), g.families.iter().map(|f| format!("{:016x}", f.skel_hash)).collect())
}

#[derive(Serialize)]
struct CheckRow {
    skel_hash: String,
    family_size: usize,
    code_hash: String,
    first_block: u64,
    code_len: usize,
    metadata_map_header: String,
    entry_bytes: usize,
    modified_len: usize,
    view_equal: bool,
    modified_family_keys: Vec<String>,
    pass: bool,
    negative_view_equal: bool,
    negative_family_keys: Vec<String>,
    negative_per_hash: usize,
    negative_detects: bool,
}

#[derive(Serialize)]
struct Output {
    replay: String,
    checks: Vec<CheckRow>,
    passed: usize,
    negative_detected: usize,
    families_scanned_for_candidates: usize,
    code_lengths: BTreeMap<String, usize>,
}

fn main() {
    let args = Args::parse();
    let replay: serde_json::Value = serde_json::from_slice(&std::fs::read(&args.replay).expect("read replay")).expect("parse replay");
    let fams = replay["families_detail"].as_array().expect("families_detail");

    let mut by_block: BTreeMap<u64, HashSet<B256>> = BTreeMap::new();
    for f in fams {
        for m in f["members"].as_array().unwrap() {
            let h: B256 = m["code_hash"].as_str().unwrap().parse().unwrap();
            by_block.entry(m["first_block"].as_u64().unwrap()).or_default().insert(h);
        }
    }
    let wanted_first: HashSet<B256> =
        fams.iter().map(|f| f["members"][0]["code_hash"].as_str().unwrap().parse().unwrap()).collect();

    let mut lengths: BTreeMap<String, usize> = BTreeMap::new();
    let mut first_codes: HashMap<B256, Vec<u8>> = HashMap::new();
    for (bn, hashes) in &by_block {
        let path = Path::new(&args.bench_dir).join(format!("states/{bn}.bin"));
        let data = std::fs::read(&path).unwrap_or_else(|e| panic!("read {}: {e}", path.display()));
        let snap: CacheSnapshot = bincode::deserialize(&data).unwrap_or_else(|e| panic!("decode {}: {e}", path.display()));
        for h in hashes {
            let bc = snap.codes.get(h).unwrap_or_else(|| panic!("{h:#x} missing from block {bn}"));
            // Same raw view as arrival_replay: the original (unpadded) runtime code.
            let raw: &[u8] = match bc {
                Bytecode::LegacyAnalyzed(a) => {
                    let b = a.bytecode();
                    &b[..a.original_len().min(b.len())]
                }
                other => other.original_byte_slice(),
            };
            assert_eq!(keccak256(raw), *h, "code hash mismatch for {h:#x}");
            lengths.insert(format!("{h:#x}"), raw.len());
            if wanted_first.contains(h) {
                first_codes.insert(*h, raw.to_vec());
            }
        }
    }
    eprintln!("read {} state files, {} member lengths", by_block.len(), lengths.len());

    let mut checks = Vec::new();
    let mut scanned = 0usize;
    for f in fams {
        if checks.len() == args.count {
            break;
        }
        scanned += 1;
        let m0 = &f["members"][0];
        let h: B256 = m0["code_hash"].as_str().unwrap().parse().unwrap();
        let code = &first_codes[&h];
        let Some((start, end)) = solc_trailer(code) else { continue };
        let skel_hex = f["skel_hash"].as_str().unwrap().to_string();
        let skel = u64::from_str_radix(&skel_hex, 16).unwrap();
        let ords: Vec<u64> = f["variant_pushes"].as_array().unwrap().iter().map(|v| v["ordinal"].as_u64().unwrap()).collect();
        let entry = skelot_entry(skel, &ords);
        let modified = with_entry(code, start, end, &entry, true);
        let negative = with_entry(code, start, end, &entry, false);
        let view_equal = bytecode_view(code, SkeletonMode::Emse) == bytecode_view(&modified, SkeletonMode::Emse);
        let (_, keys) = family_keys(code, &modified);
        let pass = view_equal && keys == vec![skel_hex.clone()];
        let negative_view_equal = bytecode_view(code, SkeletonMode::Emse) == bytecode_view(&negative, SkeletonMode::Emse);
        let (neg_ph, neg_keys) = family_keys(code, &negative);
        checks.push(CheckRow {
            skel_hash: skel_hex,
            family_size: f["size"].as_u64().unwrap() as usize,
            code_hash: format!("{h:#x}"),
            first_block: m0["first_block"].as_u64().unwrap(),
            code_len: code.len(),
            metadata_map_header: format!("{:#04x}", code[start]),
            entry_bytes: entry.len(),
            modified_len: modified.len(),
            view_equal,
            modified_family_keys: keys,
            pass,
            negative_view_equal,
            negative_detects: !negative_view_equal && neg_keys.is_empty(),
            negative_family_keys: neg_keys,
            negative_per_hash: neg_ph,
        });
    }
    assert_eq!(checks.len(), args.count, "not enough solc members");
    let passed = checks.iter().filter(|c| c.pass).count();
    let negative_detected = checks.iter().filter(|c| c.negative_detects).count();
    for c in &checks {
        println!(
            "{} size {:5} len {:6} hdr {} +{:3} B  view_equal {}  family {:?}  pass {}  | negative: view_equal {} families {:?} -> detected {}",
            c.skel_hash, c.family_size, c.code_len, c.metadata_map_header, c.entry_bytes, c.view_equal,
            c.modified_family_keys, c.pass, c.negative_view_equal, c.negative_family_keys, c.negative_detects
        );
    }
    println!("passed {passed}/{}; negative control detected {negative_detected}/{}; candidate families scanned {scanned}", checks.len(), checks.len());
    let out = Output { replay: args.replay.clone(), checks, passed, negative_detected, families_scanned_for_candidates: scanned, code_lengths: lengths };
    std::fs::write(&args.out, serde_json::to_vec_pretty(&out).unwrap()).unwrap();
}
