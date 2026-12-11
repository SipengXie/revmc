//! Chunk-level deduplication of compiled artifact stores. No compilation.
//!
//! For each store (a directory of `.o` files; symlinks are followed) and each
//! average chunk size, splits every file with FastCDC 2020 (min = avg/4,
//! max = avg*4) and, as a control, with fixed-size chunks, then counts the
//! bytes left after keeping one copy of each distinct chunk (SHA-256).
//! Stored bytes add 32 bytes per chunk reference (per-file chunk list) and
//! 32 bytes per distinct chunk (content-addressed index key).
use clap::Parser;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::collections::HashSet;
use std::path::PathBuf;

#[derive(Parser)]
#[command(name = "cdc_dedup")]
struct Args {
    /// Store as LABEL=DIR; repeat for several stores.
    #[arg(long = "store", required = true)]
    stores: Vec<String>,
    /// Average chunk sizes in bytes.
    #[arg(long, value_delimiter = ',', default_value = "512,1024,2048,4096,8192,16384")]
    avg: Vec<u32>,
    #[arg(long)]
    out: PathBuf,
}

const REF_BYTES: u64 = 32;

#[derive(Serialize)]
struct Config {
    method: &'static str,
    avg: u32,
    chunks: u64,
    unique_chunks: u64,
    unique_bytes: u64,
    metadata_bytes: u64,
    stored_bytes: u64,
    stored_over_raw: f64,
}

#[derive(Serialize)]
struct StoreOut {
    label: String,
    dir: String,
    files: usize,
    raw_bytes: u64,
    configs: Vec<Config>,
}

struct Acc {
    seen: HashSet<[u8; 32]>,
    chunks: u64,
    unique_bytes: u64,
}

impl Acc {
    fn add(&mut self, piece: &[u8]) {
        self.chunks += 1;
        if self.seen.insert(Sha256::digest(piece).into()) {
            self.unique_bytes += piece.len() as u64;
        }
    }
}

fn main() {
    let args = Args::parse();
    let mut outs = Vec::new();
    for spec in &args.stores {
        let (label, dir) = spec.split_once('=').expect("--store must be LABEL=DIR");
        let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
            .expect("read store dir")
            .map(|e| e.expect("dir entry").path())
            .filter(|p| p.extension().is_some_and(|x| x == "o"))
            .collect();
        files.sort();
        // [cdc per avg..., fixed per avg...]
        let mut accs: Vec<Acc> = (0..2 * args.avg.len())
            .map(|_| Acc { seen: HashSet::new(), chunks: 0, unique_bytes: 0 })
            .collect();
        let mut raw_bytes = 0u64;
        for (i, f) in files.iter().enumerate() {
            let data = std::fs::read(f).expect("read artifact");
            raw_bytes += data.len() as u64;
            for (j, &avg) in args.avg.iter().enumerate() {
                for c in fastcdc::v2020::FastCDC::new(&data, avg / 4, avg, avg * 4) {
                    accs[j].add(&data[c.offset..c.offset + c.length]);
                }
                for piece in data.chunks(avg as usize) {
                    accs[args.avg.len() + j].add(piece);
                }
            }
            if (i + 1) % 2000 == 0 {
                eprintln!("{label}: {}/{} files", i + 1, files.len());
            }
        }
        let configs = accs
            .iter()
            .enumerate()
            .map(|(j, a)| {
                let unique_chunks = a.seen.len() as u64;
                let metadata_bytes = REF_BYTES * (a.chunks + unique_chunks);
                let stored_bytes = a.unique_bytes + metadata_bytes;
                Config {
                    method: if j < args.avg.len() { "fastcdc2020" } else { "fixed" },
                    avg: args.avg[j % args.avg.len()],
                    chunks: a.chunks,
                    unique_chunks,
                    unique_bytes: a.unique_bytes,
                    metadata_bytes,
                    stored_bytes,
                    stored_over_raw: stored_bytes as f64 / raw_bytes as f64,
                }
            })
            .collect();
        println!("{label}: {} files, {raw_bytes} raw bytes", files.len());
        outs.push(StoreOut { label: label.to_string(), dir: dir.to_string(), files: files.len(), raw_bytes, configs });
    }
    std::fs::write(&args.out, serde_json::to_vec_pretty(&outs).unwrap()).unwrap();
    for s in &outs {
        for c in &s.configs {
            println!(
                "{:<10} {:<11} avg {:>6}  stored {:>14}  ({:.4} of raw)  unique {:>14}  chunks {:>10}",
                s.label, c.method, c.avg, c.stored_bytes, c.stored_over_raw, c.unique_bytes, c.chunks
            );
        }
    }
}
