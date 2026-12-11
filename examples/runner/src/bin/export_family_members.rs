//! Export the member bytecodes of one EMSE skeleton family from the corpus,
//! for use as a real-bytecode test fixture.
//!
//! Output: `#` comment lines with provenance, then one line per member
//! (sorted by code hash): `<code hash hex> <full bytecode hex>`.

#[path = "../bin_common.rs"]
#[allow(dead_code)]
mod bin_common;

#[path = "../skelot_common.rs"]
#[allow(dead_code)]
mod skelot_common;

use std::io::Write;
use std::path::Path;

use clap::Parser;
use revmc::emse::{group_skeleton_families, SkeletonMode};

use crate::skelot_common::collect_bytecodes_cached;

#[derive(Parser)]
#[command(name = "export_family_members")]
struct Args {
    #[arg(long)]
    bench_dir: String,
    #[arg(long, default_value_t = 38004930)]
    start_block: u64,
    #[arg(long, default_value_t = 10000)]
    block_count: u64,
    /// Family skeleton hash, 16 lowercase hex digits.
    #[arg(long)]
    skel_hash: String,
    /// Export at most this many members (the first ones by code hash).
    #[arg(long)]
    members: usize,
    #[arg(long)]
    out: String,
}

fn main() {
    let args = Args::parse();
    let want = u64::from_str_radix(&args.skel_hash, 16).expect("--skel-hash is 16 hex digits");
    let contracts =
        collect_bytecodes_cached(Path::new(&args.bench_dir), args.start_block, args.block_count);
    let grouping = group_skeleton_families(&contracts, SkeletonMode::Emse);
    let family = grouping
        .families
        .iter()
        .find(|f| f.skel_hash == want)
        .unwrap_or_else(|| panic!("no family {} in the window", args.skel_hash));
    let mut out = std::fs::File::create(&args.out).expect("create --out");
    writeln!(
        out,
        "# EMSE family {} from {} blocks {}..{} ({} members, first {} exported)",
        args.skel_hash,
        args.bench_dir,
        args.start_block,
        args.start_block + args.block_count,
        family.members.len(),
        args.members.min(family.members.len())
    )
    .unwrap();
    for h in family.members.iter().take(args.members) {
        writeln!(out, "{} {}", hex::encode(h), hex::encode(&contracts[h])).unwrap();
    }
    eprintln!("wrote {}", args.out);
}
