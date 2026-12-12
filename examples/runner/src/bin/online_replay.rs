//! Online family admission, end to end on real blocks.
//!
//! Feeds the corpus block by block. At the start of a block, every bytecode
//! seen for the first time (in the block's state snapshot, sorted by code
//! hash, the order `arrival_replay` uses) is admitted under the chosen policy
//! (`revmc::widen::FamilyAdmission`): per-hash compile for a family's first
//! member, a family artifact compile at the second member (or at the first
//! when a reuse descriptor seeds it), a table build for a matching member,
//! a widening recompile for a member that differs at baked positions, and a
//! per-hash compile for a member whose static-jump PUSH differs.
//!
//! Compiles run on background threads. A finished artifact is published at
//! the next block boundary: before block b+1 starts, the driver waits for
//! every compile enqueued so far and loads the results. Until then, a member
//! whose artifact is still compiling runs on the interpreter (counted). A
//! member admitted under an older family version keeps that artifact until
//! its next call after a newer version is published; that call rebuilds its
//! table for the new layout and switches the artifact (lazy migration). An
//! artifact version is unloaded once no member uses it.
//!
//! With `--compile-ms`, a unit is published when its compile would really be
//! finished: measured compile times are played through a queue of
//! `--compile-threads` workers over block time, and the artifact becomes
//! usable at the first block boundary at or after its completion. Without the
//! flag every artifact is usable at the next block boundary.
//!
//! `--split-blocks` makes the first blocks of the range a warm-up: they admit
//! the bytecodes of their state snapshots, so family membership and the
//! widening masks come from the same admission code path, but they do not
//! execute and they compile nothing. At the end of the warm-up the units
//! named by `--hot-set` are compiled (a family only in its final version, so
//! members admitted under an earlier version migrate lazily on their next
//! call), and the remaining blocks are measured from zero counters. A hot
//! family takes new members in the measured phase for the price of a table
//! build, or of a widening recompile. A bytecode first seen in the measured
//! phase outside the hot families is a per-hash unit of its own, compiled or
//! left on the interpreter for good per `--new-bytecode`.
//!
//! `--system per_hash` is the baseline through the same driver: no family is
//! ever formed and every admitted bytecode is a per-hash unit.
//!
//! Every block also runs on the plain interpreter; every transaction result
//! and the block's final state must match byte for byte, or the run aborts.

#[path = "../bin_common.rs"]
#[allow(dead_code)]
mod bin_common;

#[path = "../skelot_common.rs"]
#[allow(dead_code)]
mod skelot_common;

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::mpsc;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use clap::Parser;
use op_revm::transaction::OpTransaction;
use op_revm::{DefaultOp, OpHaltReason};
use revm::context_interface::result::ExecutionResult;
use revm::context_interface::{ContextTr, JournalTr};
use revm::database::EmptyDB;
use revm::handler::{EvmTr, FrameResult, Handler, ItemOrResult};
use revm::primitives::B256;
use revm::state::EvmState;
use revmc::emse::{bytecode_view, skeleton_bytes, tail_can_fall_through, SkeletonMode};
use revmc::skeleton::{push_opcode_offsets, SkeletonVariance};
use revmc::skeleton_admission::{check_admission, AdmissionDescriptor, DescriptorSource};
use revmc::widen::{FamilyAdmission, MemberOutcome, OnlinePolicy, Seed};
use revmc::OptimizationLevel;
use revmc_builtins as _;
use revmc_context::{EvmCompilerFn, RawEvmCompilerFn};
use serde::Serialize;

use bin_common::{build_op_cfg, build_op_tx, BenchError, BenchEvm, BinLoader, NativeHandler, OpCtx};
use skelot_common::{
    compile_per_hash, compile_skeleton_group, hash_bytes, per_hash_paths, should_skip_bytes,
    skeleton_paths,
};

const OPT: OptimizationLevel = OptimizationLevel::Aggressive;

#[derive(Parser)]
#[command(name = "online_replay")]
struct Args {
    #[arg(long)]
    bench_dir: String,
    #[arg(long, default_value_t = 38004930)]
    start_block: u64,
    #[arg(long, default_value_t = 10000)]
    block_count: u64,
    #[arg(long)]
    skeleton_mode: SkeletonMode,
    /// descriptor_real | widening | conservative
    #[arg(long)]
    policy: OnlinePolicy,
    /// Reuse-descriptor seeds (descriptor_real only): JSON
    /// `{skel_hash: {source: solc|clone, offsets: [PUSH opcode byte offsets in the EMSE view]}}`.
    #[arg(long)]
    seed: Option<String>,
    #[arg(long, default_value_t = 1)]
    compile_threads: usize,
    /// Artifact cache: `per_hash/` (keyed by code hash; existing artifacts
    /// are reused) and `skelot_<mode>_online_<policy>/` (keyed by family and
    /// version, reused only when the stored layout matches).
    #[arg(long)]
    cache_dir: String,
    #[arg(long)]
    out: String,
    /// Trace one transaction (`<block>:<tx index>`) of the online pass: every
    /// frame's code hash, route, gas limit and exit gas, plus pc, opcode and
    /// gas left of each instruction run on the interpreter.
    #[arg(long)]
    trace_tx: Option<String>,
    /// Diagnostic: always run these code hashes on the interpreter
    /// (comma-separated, 0x-prefixed), to bisect a divergence.
    #[arg(long, value_delimiter = ',')]
    force_interpreter: Vec<B256>,
    /// Warm start: the first N blocks of the range only admit bytecodes, then
    /// the `--hot-set` units are compiled and the rest of the range is
    /// measured. 0 = no warm-up, the whole range is measured.
    #[arg(long, default_value_t = 0)]
    split_blocks: u64,
    /// Units to compile at the end of the warm-up: JSON
    /// `{"families": ["<skeleton hash, 16 hex digits>"], "solos":
    /// ["0x<code hash>"]}`. Required with `--split-blocks`.
    #[arg(long)]
    hot_set: Option<String>,
    /// Measured phase, bytecode seen for the first time outside the hot
    /// families: compile it per hash, or leave it on the interpreter.
    #[arg(long, value_enum, default_value_t = NewBytecode::Compile)]
    new_bytecode: NewBytecode,
    /// skelot = skeleton families; per_hash = baseline, every bytecode is its
    /// own unit.
    #[arg(long, value_enum, default_value_t = System::Skelot)]
    system: System,
    /// Measured compile times that decide when an artifact becomes usable:
    /// JSON `{"per_hash": {"0x<code hash>": <ms>}, "family":
    /// {"<skeleton hash>": <ms>}}`. Without it an artifact is usable at the
    /// next block boundary.
    #[arg(long)]
    compile_ms: Option<String>,
    /// Frames per (block, code hash, route) of the measured phase, TSV.
    #[arg(long)]
    routes_out: Option<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
enum NewBytecode {
    Compile,
    Interpreter,
}

impl NewBytecode {
    fn as_str(self) -> &'static str {
        match self {
            NewBytecode::Compile => "compile",
            NewBytecode::Interpreter => "interpreter",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
enum System {
    Skelot,
    #[value(name = "per_hash")]
    PerHash,
}

impl System {
    fn as_str(self) -> &'static str {
        match self {
            System::Skelot => "skelot",
            System::PerHash => "per_hash",
        }
    }
}

#[derive(serde::Deserialize)]
struct SeedJson {
    source: String,
    offsets: Vec<usize>,
}

#[derive(serde::Deserialize)]
struct HotSetJson {
    #[serde(default)]
    families: Vec<String>,
    #[serde(default)]
    solos: Vec<B256>,
}

/// The hot set as identities: skeleton hashes and code hashes.
struct HotSet {
    families: Vec<u64>,
    solos: Vec<B256>,
}

#[derive(serde::Deserialize)]
struct CompileMsJson {
    #[serde(default)]
    per_hash: HashMap<String, f64>,
    #[serde(default)]
    family: HashMap<String, f64>,
}

/// Base block time, the step of the modelled publication clock.
const BLOCK_MS: f64 = 2000.0;

// ── Artifacts and the compile pool ─────────────────────────────────────────

struct Loaded {
    f: EvmCompilerFn,
    _lib: libloading::Library,
}

fn load_artifact(lib: &Path, symbol: &str) -> Rc<Loaded> {
    let library = unsafe { libloading::Library::new(lib) }
        .unwrap_or_else(|e| panic!("dlopen {}: {e}", lib.display()));
    let raw = unsafe { library.get::<RawEvmCompilerFn>(symbol.as_bytes()) }
        .map(|s| *s)
        .unwrap_or_else(|e| panic!("dlsym {symbol} in {}: {e}", lib.display()));
    Rc::new(Loaded { f: EvmCompilerFn::new(raw), _lib: library })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Unit {
    PerHash(B256),
    Family(u64, u32),
}

/// Stored next to a family artifact: the inputs that determine it. A cached
/// artifact is reused only when these match exactly.
#[derive(Serialize, serde::Deserialize, PartialEq, Eq, Debug)]
struct FamilyArtifactMeta {
    skel_hash: String,
    family_version: u32,
    representative: String,
    variant_ordinals: Vec<u32>,
    skeleton_mode: String,
}

enum Job {
    PerHash { hash: B256, bytes: Vec<u8>, symbol: String, obj: PathBuf, lib: PathBuf },
    Family {
        skel: u64,
        version: u32,
        rep_view: Vec<u8>,
        variance: SkeletonVariance,
        meta: FamilyArtifactMeta,
        symbol: String,
        obj: PathBuf,
        lib: PathBuf,
    },
}

struct Done {
    unit: Unit,
    lib: PathBuf,
    symbol: String,
    ms: f64,
    cache_hit: bool,
}

fn run_job(job: Job) -> Done {
    match job {
        Job::PerHash { hash, bytes, symbol, obj, lib } => {
            let t0 = Instant::now();
            let cache_hit = lib.exists();
            if !cache_hit {
                compile_per_hash(&bytes, &symbol, &obj, &lib, OPT)
                    .unwrap_or_else(|e| panic!("per-hash compile 0x{}: {e}", hex::encode(hash)));
            }
            Done { unit: Unit::PerHash(hash), lib, symbol, ms: t0.elapsed().as_secs_f64() * 1e3, cache_hit }
        }
        Job::Family { skel, version, rep_view, variance, meta, symbol, obj, lib } => {
            let t0 = Instant::now();
            let meta_path = lib.with_extension("json");
            let cache_hit = lib.exists();
            if cache_hit {
                let stored: FamilyArtifactMeta = serde_json::from_slice(
                    &std::fs::read(&meta_path)
                        .unwrap_or_else(|e| panic!("{} has no layout file {}: {e}", lib.display(), meta_path.display())),
                )
                .expect("parse family artifact layout file");
                assert!(
                    stored == meta,
                    "{} was compiled for another layout ({stored:?}, wanted {meta:?}); use a fresh --cache-dir",
                    lib.display()
                );
            } else {
                // Layout file first: a library on disk always has one.
                std::fs::write(&meta_path, serde_json::to_vec_pretty(&meta).unwrap())
                    .expect("write family artifact layout file");
                compile_skeleton_group(&rep_view, &variance, &symbol, &obj, &lib, OPT)
                    .unwrap_or_else(|e| panic!("family compile {skel:016x} v{version}: {e}"));
            }
            Done { unit: Unit::Family(skel, version), lib, symbol, ms: t0.elapsed().as_secs_f64() * 1e3, cache_hit }
        }
    }
}

struct CompilePool {
    jobs: Option<mpsc::Sender<Job>>,
    done: mpsc::Receiver<Done>,
    workers: Vec<std::thread::JoinHandle<()>>,
    pending: usize,
}

impl CompilePool {
    fn new(threads: usize) -> Self {
        assert!(threads >= 1, "--compile-threads must be at least 1");
        let (job_tx, job_rx) = mpsc::channel::<Job>();
        let (done_tx, done_rx) = mpsc::channel::<Done>();
        let job_rx = Arc::new(Mutex::new(job_rx));
        let workers = (0..threads)
            .map(|_| {
                let rx = Arc::clone(&job_rx);
                let tx = done_tx.clone();
                std::thread::spawn(move || loop {
                    let job = rx.lock().unwrap().recv();
                    let Ok(job) = job else { return };
                    tx.send(run_job(job)).expect("result channel closed");
                })
            })
            .collect();
        Self { jobs: Some(job_tx), done: done_rx, workers, pending: 0 }
    }

    fn submit(&mut self, job: Job) {
        self.pending += 1;
        self.jobs.as_ref().unwrap().send(job).expect("compile workers exited");
    }

    /// Block until every submitted job has finished. A worker that panicked
    /// (failed compile) closes its sender; the recv error aborts the run.
    fn drain(&mut self) -> Vec<Done> {
        let mut out = Vec::with_capacity(self.pending);
        while self.pending > 0 {
            out.push(self.done.recv().expect("a compile worker died; see its panic above"));
            self.pending -= 1;
        }
        out
    }

    fn shutdown(mut self) {
        drop(self.jobs.take());
        for w in self.workers.drain(..) {
            w.join().expect("compile worker panicked");
        }
    }
}

// ── Online state ───────────────────────────────────────────────────────────

#[derive(Clone)]
enum Slot {
    Pending,
    Ready(Rc<Loaded>),
    Retired,
}

enum VersionArtifact {
    /// A family artifact compiled for this version's layout.
    Compiled(Slot),
    /// No table loads: the founder's per-hash artifact serves the version.
    OnFounder(B256),
}

struct VersionState {
    descriptor: AdmissionDescriptor,
    artifact: VersionArtifact,
    users: usize,
}

struct FamilyState {
    skeleton: Vec<u8>,
    g1_rejected: bool,
    admission: Option<FamilyAdmission>,
    /// First member: its values are the baked values of every version.
    representative: Option<B256>,
    founder: Option<B256>,
    versions: Vec<VersionState>,
}

struct CodeState {
    view: Vec<u8>,
    family: u64,
    member_index: Option<usize>,
    per_hash: Option<Slot>,
    /// Family version the member was admitted under; `None` = per-hash only.
    required_version: Option<u32>,
    /// Version currently serving the member.
    serving_version: Option<u32>,
    /// Table and the version layout it was built for.
    table: Option<(u32, Rc<[u8]>)>,
}

#[derive(Serialize, Clone)]
struct Event {
    block: u64,
    kind: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    family: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    code_hash: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    member_index: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    family_version: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    variant_ordinals: Option<Vec<u32>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    compile_ms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cache_hit: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    frames: Option<u64>,
}

impl Event {
    fn new(block: u64, kind: &'static str) -> Self {
        Event {
            block,
            kind,
            family: None,
            code_hash: None,
            member_index: None,
            family_version: None,
            variant_ordinals: None,
            detail: None,
            compile_ms: None,
            cache_hit: None,
            frames: None,
        }
    }
}

#[derive(Serialize, Clone)]
struct CompileEventOut {
    block: u64,
    family: String,
    at_member: usize,
    family_version: u32,
    variant_ordinals: Vec<u32>,
}

#[derive(Default, Serialize)]
struct FrameCounts {
    /// Frames on a compiled family artifact (with a data table).
    family_native: u64,
    /// Frames of a family member served by the founder's per-hash artifact
    /// (a family version without table loads).
    family_on_founder_native: u64,
    per_hash_native: u64,
    /// Interpreter frames while the member's family artifact compiles.
    interpreter_while_family_compiling: u64,
    /// Interpreter frames while the code's own per-hash artifact compiles.
    interpreter_while_per_hash_compiling: u64,
    interpreter_not_compiled: u64,
    interpreter_create_or_empty: u64,
}

#[derive(Default, Serialize)]
struct SeedStats {
    seeded_families: usize,
    offsets_used: usize,
    offsets_not_a_push: usize,
    offsets_on_static_jump: usize,
}

struct Runtime {
    mode: SkeletonMode,
    policy: OnlinePolicy,
    system: System,
    new_bytecode: NewBytecode,
    seeds: HashMap<String, SeedJson>,
    per_hash_dir: PathBuf,
    family_dir: PathBuf,
    families: HashMap<u64, FamilyState>,
    codes: HashMap<B256, CodeState>,
    pool: CompilePool,
    start_block: u64,
    block: u64,
    /// The range opens with a warm-up (`--split-blocks`).
    warm_start: bool,
    /// Warm-up phase: admit, do not execute, do not compile.
    warming: bool,
    /// Read by `submit_per_hash` and `submit_family`: when false the unit is
    /// recorded as never usable and no job is enqueued. Set per admission
    /// from the warm-up flag, `--new-bytecode` and hot-family membership.
    allow_compiles: bool,
    /// Per-hash compiles are separate: under `--new-bytecode interpreter` a
    /// member of a hot family that the policy sends per-hash (a rejection or
    /// a static-jump fallback) stays on the interpreter too, so the per-hash
    /// baseline, which compiles nothing new in that regime, is not undercut.
    allow_per_hash: bool,
    /// Skeleton hashes of the hot set, empty without `--hot-set`.
    hot_families: std::collections::HashSet<u64>,
    /// Full bytecode of the codes admitted in the warm-up, so the hot set can
    /// be compiled at the end of it. Dropped once the warm-up is over.
    warm_bytes: HashMap<B256, Vec<u8>>,
    /// `--compile-ms`: measured compile times keyed as in the input file.
    compile_ms: Option<CompileMsJson>,
    /// `--compile-ms`: when each modelled compile worker is next free, in ms
    /// of block time from the first block of the range.
    workers_free: Vec<f64>,
    /// `--compile-ms`: first block a unit may be used in.
    ready_block: HashMap<Unit, u64>,
    /// `--routes-out`: frames per block, code hash and route.
    routes: Option<BTreeMap<(u64, B256, &'static str), u64>>,
    events: Vec<Event>,
    compile_events: Vec<CompileEventOut>,
    frames: FrameCounts,
    seed_stats: SeedStats,
    /// Interpreter frames per code this block while its artifact compiles.
    compiling_frames: BTreeMap<(B256, String), u64>,
    tx_hit_compiling: bool,
    tx_hit_family_compiling: bool,
    txs_with_interpreter_while_compiling: u64,
    txs_with_interpreter_while_family_compiling: u64,
    tracing: bool,
    force_interpreter: std::collections::HashSet<B256>,
}

impl Runtime {
    fn describe(&self, hash: B256) -> String {
        let Some(code) = self.codes.get(&hash) else { return "not admitted".into() };
        format!(
            "family {:016x} member {:?} required v{:?} serving v{:?} table v{:?} per_hash {}",
            code.family,
            code.member_index,
            code.required_version,
            code.serving_version,
            code.table.as_ref().map(|(v, _)| *v),
            match &code.per_hash {
                Some(Slot::Ready(_)) => "ready",
                Some(Slot::Pending) => "pending",
                Some(Slot::Retired) => "retired",
                None => "none",
            }
        )
    }

    fn event(&mut self, kind: &'static str, fill: impl FnOnce(&mut Event)) {
        let mut e = Event::new(self.block, kind);
        fill(&mut e);
        self.events.push(e);
    }

    /// State of a unit whose compile was just decided: pending when it was
    /// enqueued, retired when the phase compiles nothing (never usable).
    fn fresh_slot(&self) -> Slot {
        if self.allow_compiles {
            Slot::Pending
        } else {
            Slot::Retired
        }
    }

    /// `--compile-ms`: play this compile through the modelled worker queue and
    /// record the block it becomes usable in.
    fn schedule(&mut self, unit: Unit) {
        let Some(table) = &self.compile_ms else { return };
        let (key, ms) = match unit {
            Unit::PerHash(h) => {
                let k = format!("{h:#x}");
                (format!("per_hash:{k}"), table.per_hash.get(&k).copied())
            }
            Unit::Family(s, _) => {
                let k = format!("{s:016x}");
                (format!("family:{k}"), table.family.get(&k).copied())
            }
        };
        let ms = ms.unwrap_or_else(|| panic!("--compile-ms has no entry for {key}"));
        let block_start = (self.block - self.start_block) as f64 * BLOCK_MS;
        let w = (0..self.workers_free.len())
            .min_by(|&a, &b| self.workers_free[a].total_cmp(&self.workers_free[b]))
            .expect("no modelled compile worker");
        let finish = block_start.max(self.workers_free[w]) + ms;
        self.workers_free[w] = finish;
        let blocks = (((finish - block_start) / BLOCK_MS).ceil() as u64).max(1);
        self.ready_block.insert(unit, self.block + blocks);
    }

    fn record_route(&mut self, hash: B256, route: &'static str) {
        if let Some(routes) = &mut self.routes {
            *routes.entry((self.block, hash, route)).or_default() += 1;
        }
    }

    fn submit_per_hash(&mut self, hash: B256, bytes: &[u8], detail: &str) {
        if !self.allow_per_hash {
            self.codes.get_mut(&hash).unwrap().per_hash = Some(Slot::Retired);
            return;
        }
        let a = per_hash_paths(&self.per_hash_dir, &hash, OPT);
        self.pool.submit(Job::PerHash {
            hash,
            bytes: bytes.to_vec(),
            symbol: a.symbol,
            obj: a.object,
            lib: a.library,
        });
        self.codes.get_mut(&hash).unwrap().per_hash = Some(Slot::Pending);
        self.schedule(Unit::PerHash(hash));
        let fam = self.codes[&hash].family;
        let idx = self.codes[&hash].member_index;
        self.event("per_hash_compile", |e| {
            e.code_hash = Some(format!("{hash:#x}"));
            e.family = Some(format!("{fam:016x}"));
            e.member_index = idx;
            e.detail = Some(detail.to_string());
        });
    }

    fn submit_family(&mut self, skel: u64, descriptor: &AdmissionDescriptor, at_member: usize) {
        if !self.allow_compiles {
            return;
        }
        let fam = &self.families[&skel];
        let rep = fam.representative.expect("family without representative");
        let version = descriptor.family_version();
        let a = skeleton_paths(&self.family_dir, skel, OPT, Some(&format!("v{version}")));
        let ordinals = descriptor.variant_positions().to_vec();
        self.pool.submit(Job::Family {
            skel,
            version,
            rep_view: self.codes[&rep].view.clone(),
            variance: descriptor.variance(),
            meta: FamilyArtifactMeta {
                skel_hash: format!("{skel:016x}"),
                family_version: version,
                representative: format!("{rep:#x}"),
                variant_ordinals: ordinals.clone(),
                skeleton_mode: self.mode.as_str().to_string(),
            },
            symbol: a.symbol,
            obj: a.object,
            lib: a.library,
        });
        self.schedule(Unit::Family(skel, version));
        let kind = if version == 0 { "family_compile" } else { "recompile" };
        let source = descriptor.source().as_str();
        self.event(kind, |e| {
            e.family = Some(format!("{skel:016x}"));
            e.member_index = Some(at_member);
            e.family_version = Some(version);
            e.variant_ordinals = Some(ordinals.clone());
            e.detail = Some(source.to_string());
        });
        self.compile_events.push(CompileEventOut {
            block: self.block,
            family: format!("{skel:016x}"),
            at_member,
            family_version: version,
            variant_ordinals: ordinals,
        });
    }

    fn seed_for(&mut self, skel: u64, view: &[u8], skip: &[bool]) -> Option<Seed> {
        if self.policy != OnlinePolicy::DescriptorReal {
            return None;
        }
        let sd = self.seeds.get(&format!("{skel:016x}"))?;
        let source = match sd.source.as_str() {
            "solc" => DescriptorSource::CompilerImmutables,
            "clone" => DescriptorSource::Eip1167Clone,
            other => panic!("seed {skel:016x}: unknown source '{other}'"),
        };
        // Same reading of the seed as arrival_replay: an offset that is not a
        // PUSH opcode, or a PUSH feeding a static jump, is not a table load.
        let offsets = push_opcode_offsets(view);
        let mut mask = vec![false; offsets.len()];
        for &o in &sd.offsets {
            match offsets.binary_search(&o) {
                Ok(k) if skip[k] => self.seed_stats.offsets_on_static_jump += 1,
                Ok(k) => {
                    mask[k] = true;
                    self.seed_stats.offsets_used += 1;
                }
                Err(_) => self.seed_stats.offsets_not_a_push += 1,
            }
        }
        self.seed_stats.seeded_families += 1;
        Some(Seed { mask, source })
    }

    /// Admit one newly seen bytecode.
    fn admit(&mut self, hash: B256, full: &[u8]) {
        let view = bytecode_view(full, self.mode).to_vec();
        let skel_bytes = skeleton_bytes(full, self.mode);
        let skel = hash_bytes(&skel_bytes);
        let hot_member = self.hot_families.contains(&skel);
        // The warm-up compiles nothing, and in the measured phase
        // `--new-bytecode interpreter` compiles nothing outside the hot
        // families. `finish_warm_up` turns compiles back on for the hot set.
        self.allow_compiles =
            !self.warming && (self.new_bytecode == NewBytecode::Compile || hot_member);
        self.allow_per_hash = !self.warming && self.new_bytecode == NewBytecode::Compile;
        if self.warming {
            self.warm_bytes.insert(hash, full.to_vec());
        }
        // Outside the hot families a measured-phase bytecode is its own
        // per-hash unit: the family it would join has no artifact, so joining
        // one would leave it on the interpreter whatever `--new-bytecode`
        // says.
        let per_hash_only =
            self.system == System::PerHash || (self.warm_start && !self.warming && !hot_member);
        if per_hash_only {
            self.codes.insert(hash, CodeState {
                view,
                family: skel,
                member_index: None,
                per_hash: None,
                required_version: None,
                serving_version: None,
                table: None,
            });
            let detail =
                if self.system == System::PerHash { "per_hash_system" } else { "outside_hot_set" };
            self.submit_per_hash(hash, full, detail);
            return;
        }
        let new_family = !self.families.contains_key(&skel);
        if new_family {
            let g1 = self.mode == SkeletonMode::Emse && tail_can_fall_through(&skel_bytes);
            self.families.insert(skel, FamilyState {
                skeleton: skel_bytes,
                g1_rejected: g1,
                admission: None,
                representative: None,
                founder: None,
                versions: Vec::new(),
            });
        } else {
            assert!(
                self.families[&skel].skeleton == skel_bytes,
                "skeleton hash collision on {skel:016x}; the online runtime does not split colliding buckets"
            );
        }
        self.codes.insert(hash, CodeState {
            view: view.clone(),
            family: skel,
            member_index: None,
            per_hash: None,
            required_version: None,
            serving_version: None,
            table: None,
        });

        if self.families[&skel].g1_rejected {
            self.submit_per_hash(hash, full, "g1_rejected");
            return;
        }
        if self.families[&skel].admission.is_none() {
            let skip = revmc::skeleton::skip_logic_push_mask(&view);
            let seed = self.seed_for(skel, &view, &skip);
            let fa = FamilyAdmission::new(skel, self.policy, &view, seed);
            self.families.get_mut(&skel).unwrap().admission = Some(fa);
        }
        let fam = self.families.get_mut(&skel).unwrap();
        let admission = fam.admission.as_mut().unwrap();
        let member_index = admission.members();
        let outcome = admission
            .admit(&view)
            .unwrap_or_else(|e| panic!("family {skel:016x} member {hash:#x}: {e}"));
        if fam.representative.is_none()
            && !matches!(outcome, MemberOutcome::JumpFallback { .. })
        {
            fam.representative = Some(hash);
        }
        self.codes.get_mut(&hash).unwrap().member_index = Some(member_index);

        match outcome {
            MemberOutcome::Founder => {
                self.families.get_mut(&skel).unwrap().founder = Some(hash);
                self.submit_per_hash(hash, full, "founder");
            }
            MemberOutcome::FamilyCompile { descriptor, table } => {
                let version = descriptor.family_version();
                let slot = self.fresh_slot();
                let fam = self.families.get_mut(&skel).unwrap();
                fam.versions.push(VersionState {
                    descriptor: descriptor.clone(),
                    artifact: VersionArtifact::Compiled(slot),
                    users: 0,
                });
                // A family formed at its second member serves the founder too.
                if let Some(f) = fam.founder {
                    self.codes.get_mut(&f).unwrap().required_version = Some(version);
                }
                self.submit_family(skel, &descriptor, member_index);
                self.admitted(hash, version, table.data);
            }
            MemberOutcome::FormedOnFounder { descriptor } => {
                let fam = self.families.get_mut(&skel).unwrap();
                let founder = fam.founder.expect("formed without a founder");
                fam.versions.push(VersionState {
                    descriptor,
                    artifact: VersionArtifact::OnFounder(founder),
                    users: 0,
                });
                self.codes.get_mut(&founder).unwrap().required_version = Some(0);
                self.event("formed_on_founder", |e| {
                    e.family = Some(format!("{skel:016x}"));
                    e.member_index = Some(member_index);
                    e.family_version = Some(0);
                    e.code_hash = Some(format!("{founder:#x}"));
                });
                self.admitted(hash, 0, Vec::new());
            }
            MemberOutcome::Admitted { family_version, table } => {
                self.admitted(hash, family_version, table.data);
            }
            MemberOutcome::Recompile { descriptor, promoted: _, table } => {
                let version = descriptor.family_version();
                let slot = self.fresh_slot();
                self.families.get_mut(&skel).unwrap().versions.push(VersionState {
                    descriptor: descriptor.clone(),
                    artifact: VersionArtifact::Compiled(slot),
                    users: 0,
                });
                self.submit_family(skel, &descriptor, member_index);
                self.admitted(hash, version, table.data);
            }
            MemberOutcome::Rejected { push_ordinals } => {
                self.event("rejected", |e| {
                    e.family = Some(format!("{skel:016x}"));
                    e.member_index = Some(member_index);
                    e.variant_ordinals = Some(push_ordinals);
                });
                self.submit_per_hash(hash, full, "rejected");
            }
            MemberOutcome::JumpFallback { push_ordinals } => {
                self.event("jump_fallback", |e| {
                    e.family = Some(format!("{skel:016x}"));
                    e.member_index = Some(member_index);
                    e.code_hash = Some(format!("{hash:#x}"));
                    e.variant_ordinals = Some(push_ordinals);
                });
                self.submit_per_hash(hash, full, "jump_fallback");
            }
        }
    }

    fn admitted(&mut self, hash: B256, version: u32, table: Vec<u8>) {
        let code = self.codes.get_mut(&hash).unwrap();
        code.required_version = Some(version);
        code.table = Some((version, Rc::from(table)));
        let (fam, idx) = (code.family, code.member_index);
        self.event("table_build", |e| {
            e.family = Some(format!("{fam:016x}"));
            e.member_index = idx;
            e.family_version = Some(version);
            e.code_hash = Some(format!("{hash:#x}"));
        });
    }

    /// `--compile-ms` only: an artifact is loaded at a block boundary but is
    /// not usable before its modelled compile would have finished.
    fn published(&self, unit: Unit) -> bool {
        self.ready_block.get(&unit).is_none_or(|&b| b <= self.block)
    }

    fn per_hash_artifact(&self, hash: B256) -> Option<Rc<Loaded>> {
        match &self.codes[&hash].per_hash {
            Some(Slot::Ready(a)) if self.published(Unit::PerHash(hash)) => Some(Rc::clone(a)),
            _ => None,
        }
    }

    /// The unit will become usable later: still compiling, or compiled and
    /// waiting for its modelled completion. A retired unit never will.
    fn per_hash_waiting(&self, hash: B256) -> bool {
        match &self.codes[&hash].per_hash {
            Some(Slot::Pending) => true,
            Some(Slot::Ready(_)) => !self.published(Unit::PerHash(hash)),
            Some(Slot::Retired) | None => false,
        }
    }

    fn version_artifact(&self, skel: u64, v: u32) -> Option<Rc<Loaded>> {
        match &self.families[&skel].versions[v as usize].artifact {
            VersionArtifact::Compiled(Slot::Ready(a)) if self.published(Unit::Family(skel, v)) => {
                Some(Rc::clone(a))
            }
            VersionArtifact::Compiled(_) => None,
            VersionArtifact::OnFounder(f) => self.per_hash_artifact(*f),
        }
    }

    fn version_waiting(&self, skel: u64, v: u32) -> bool {
        match &self.families[&skel].versions[v as usize].artifact {
            VersionArtifact::Compiled(Slot::Pending) => true,
            VersionArtifact::Compiled(Slot::Ready(_)) => !self.published(Unit::Family(skel, v)),
            VersionArtifact::Compiled(Slot::Retired) => false,
            VersionArtifact::OnFounder(f) => self.per_hash_waiting(*f),
        }
    }

    /// Route for a frame of `hash` starting now. Migration happens here, so
    /// only at the start of a frame, never mid-frame.
    fn resolve(&mut self, hash: B256) -> Route {
        if self.force_interpreter.contains(&hash) {
            self.frames.interpreter_not_compiled += 1;
            self.record_route(hash, "interpreter");
            return Route::Interpreter;
        }
        let Some(code) = self.codes.get(&hash) else {
            self.frames.interpreter_not_compiled += 1;
            self.record_route(hash, "interpreter");
            return Route::Interpreter;
        };
        // The newest family version the member could run on, if it is still
        // compiling: that is what the member waits for.
        let mut pending_family: Option<u32> = None;
        if let Some(req) = code.required_version {
            let skel = code.family;
            let versions = self.families[&skel].versions.len() as u32;
            let newest_ready =
                (req..versions).rev().find_map(|v| self.version_artifact(skel, v).map(|a| (v, a)));
            if let Some((v, artifact)) = newest_ready {
                let on_founder = matches!(
                    self.families[&skel].versions[v as usize].artifact,
                    VersionArtifact::OnFounder(_)
                );
                let table = self.switch_to(hash, v);
                if on_founder {
                    self.frames.family_on_founder_native += 1;
                    self.record_route(hash, "family_on_founder_native");
                } else {
                    self.frames.family_native += 1;
                    self.record_route(hash, "family_native");
                }
                return Route::Native { artifact, table };
            }
            if (req..versions).any(|v| self.version_waiting(skel, v)) {
                pending_family = Some(versions - 1);
            }
        }
        if let Some(a) = self.per_hash_artifact(hash) {
            self.frames.per_hash_native += 1;
            self.record_route(hash, "per_hash_native");
            return Route::Native { artifact: a, table: None };
        }
        self.record_route(hash, "interpreter");
        let waiting_for = match pending_family {
            Some(v) => {
                self.frames.interpreter_while_family_compiling += 1;
                self.tx_hit_family_compiling = true;
                format!("family v{v}")
            }
            None if self.per_hash_waiting(hash) => {
                self.frames.interpreter_while_per_hash_compiling += 1;
                "per_hash".to_string()
            }
            // No unit of this code will ever be usable: it was admitted in a
            // phase that compiles nothing.
            None => {
                self.frames.interpreter_not_compiled += 1;
                return Route::Interpreter;
            }
        };
        *self.compiling_frames.entry((hash, waiting_for)).or_default() += 1;
        self.tx_hit_compiling = true;
        Route::Interpreter
    }

    /// Serve `hash` from family version `v`; rebuild its table when it was
    /// built for another layout.
    fn switch_to(&mut self, hash: B256, v: u32) -> Option<Rc<[u8]>> {
        let code = &self.codes[&hash];
        let skel = code.family;
        let fam = &self.families[&skel];
        let on_founder = matches!(fam.versions[v as usize].artifact, VersionArtifact::OnFounder(_));
        if code.serving_version == Some(v) {
            return if on_founder { None } else { code.table.as_ref().map(|(_, t)| Rc::clone(t)) };
        }
        let previous = code.serving_version;
        let had_per_hash = matches!(code.per_hash, Some(Slot::Ready(_)));
        let table_matches = code.table.as_ref().is_some_and(|(tv, _)| *tv == v);
        let rebuilt = if on_founder || table_matches {
            None
        } else {
            let t = check_admission(skel, &code.view, &fam.versions[v as usize].descriptor)
                .unwrap_or_else(|e| panic!("migrating {hash:#x} to {skel:016x} v{v}: {e:?}"));
            Some(Rc::<[u8]>::from(t.data))
        };
        let fam = self.families.get_mut(&skel).unwrap();
        if let Some(p) = previous {
            fam.versions[p as usize].users -= 1;
        }
        fam.versions[v as usize].users += 1;
        let code = self.codes.get_mut(&hash).unwrap();
        code.serving_version = Some(v);
        if let Some(t) = rebuilt {
            code.table = Some((v, t));
            let idx = code.member_index;
            let from = match previous {
                Some(p) => format!("v{p}"),
                None if had_per_hash => "per_hash".to_string(),
                None => "interpreter".to_string(),
            };
            self.event("migration", |e| {
                e.family = Some(format!("{skel:016x}"));
                e.code_hash = Some(format!("{hash:#x}"));
                e.member_index = idx;
                e.family_version = Some(v);
                e.detail = Some(format!("from {from}"));
            });
        }
        let code = &self.codes[&hash];
        if on_founder { None } else { code.table.as_ref().map(|(_, t)| Rc::clone(t)) }
    }

    /// Block boundary: wait for every compile, publish, and unload family
    /// versions no member uses any more.
    fn end_block(&mut self) {
        for ((hash, waiting_for), frames) in std::mem::take(&mut self.compiling_frames) {
            let code = &self.codes[&hash];
            let (fam, idx) = (code.family, code.member_index);
            self.event("interpreter_while_compiling", |e| {
                e.family = Some(format!("{fam:016x}"));
                e.code_hash = Some(format!("{hash:#x}"));
                e.member_index = idx;
                e.frames = Some(frames);
                e.detail = Some(format!("waiting for {waiting_for}"));
            });
        }
        let mut done = self.pool.drain();
        done.sort_by_key(|d| match d.unit {
            Unit::PerHash(h) => (0u8, h, 0u64, 0u32),
            Unit::Family(s, v) => (1u8, B256::ZERO, s, v),
        });
        for d in done {
            let loaded = load_artifact(&d.lib, &d.symbol);
            match d.unit {
                Unit::PerHash(h) => {
                    self.codes.get_mut(&h).unwrap().per_hash = Some(Slot::Ready(loaded));
                    self.event("artifact_ready", |e| {
                        e.code_hash = Some(format!("{h:#x}"));
                        e.compile_ms = Some(d.ms);
                        e.cache_hit = Some(d.cache_hit);
                    });
                }
                Unit::Family(s, v) => {
                    self.families.get_mut(&s).unwrap().versions[v as usize].artifact =
                        VersionArtifact::Compiled(Slot::Ready(loaded));
                    self.event("artifact_ready", |e| {
                        e.family = Some(format!("{s:016x}"));
                        e.family_version = Some(v);
                        e.compile_ms = Some(d.ms);
                        e.cache_hit = Some(d.cache_hit);
                    });
                }
            }
        }
        let mut retired = Vec::new();
        let ready_block = &self.ready_block;
        let block = self.block;
        for (skel, fam) in self.families.iter_mut() {
            // A version still to come keeps the older ones loaded: under
            // `--compile-ms` that includes a compiled version whose modelled
            // completion has not been reached.
            let waiting = |v: usize, vs: &VersionState| match &vs.artifact {
                VersionArtifact::Compiled(Slot::Pending) => true,
                VersionArtifact::Compiled(Slot::Ready(_)) => ready_block
                    .get(&Unit::Family(*skel, v as u32))
                    .is_some_and(|&b| b > block),
                _ => false,
            };
            let newest_ready =
                (0..fam.versions.len()).rev().find(|&v| !waiting(v, &fam.versions[v]));
            let Some(newest) = newest_ready else { continue };
            for (v, vs) in fam.versions.iter_mut().enumerate().take(newest) {
                if vs.users == 0 {
                    if let VersionArtifact::Compiled(slot @ Slot::Ready(_)) = &mut vs.artifact {
                        *slot = Slot::Retired;
                        retired.push((*skel, v as u32));
                    }
                }
            }
        }
        retired.sort();
        for (s, v) in retired {
            self.event("artifact_retired", |e| {
                e.family = Some(format!("{s:016x}"));
                e.family_version = Some(v);
            });
        }
    }

    /// End of the warm-up, before the first measured block: compile the hot
    /// set, load it, and start the measured phase from zero. A hot family is
    /// compiled only in its final version, the one its later members were
    /// admitted under; an earlier member migrates to it on its next call.
    /// Returns the number of units compiled.
    fn finish_warm_up(&mut self, hot: &HotSet) -> usize {
        assert!(self.warming, "the warm-up is already over");
        self.warming = false;
        self.allow_compiles = true;
        self.allow_per_hash = true;
        // The hot set is precompiled before the measured phase, so it carries
        // no publication delay: the modelled clock starts without it.
        let modelled = self.compile_ms.take();
        let mut units = 0usize;
        let mut per_hash_done: std::collections::HashSet<B256> = std::collections::HashSet::new();
        for &skel in &hot.families {
            let fam = self.families.get(&skel).unwrap_or_else(|| {
                panic!("hot-set family {skel:016x} was not seen in the warm-up blocks")
            });
            assert!(
                !fam.versions.is_empty(),
                "hot-set family {skel:016x} formed no version in the warm-up blocks"
            );
            let v = fam.versions.len() - 1;
            let members = fam.admission.as_ref().map_or(0, |a| a.members());
            match fam.versions[v].artifact {
                VersionArtifact::OnFounder(founder) => {
                    if per_hash_done.insert(founder) {
                        let bytes = self.warm_bytes[&founder].clone();
                        self.submit_per_hash(founder, &bytes, "hot_set");
                        units += 1;
                    }
                }
                VersionArtifact::Compiled(_) => {
                    let descriptor = fam.versions[v].descriptor.clone();
                    self.families.get_mut(&skel).unwrap().versions[v].artifact =
                        VersionArtifact::Compiled(Slot::Pending);
                    self.submit_family(skel, &descriptor, members);
                    units += 1;
                }
            }
        }
        for &hash in &hot.solos {
            assert!(
                self.codes.contains_key(&hash),
                "hot-set code {hash:#x} was not seen in the warm-up blocks"
            );
            if !per_hash_done.insert(hash) {
                continue;
            }
            let bytes = self.warm_bytes[&hash].clone();
            self.submit_per_hash(hash, &bytes, "hot_set");
            units += 1;
        }
        self.end_block();
        self.compile_ms = modelled;
        self.warm_bytes = HashMap::new();
        self.events.clear();
        self.compile_events.clear();
        self.frames = FrameCounts::default();
        self.compiling_frames.clear();
        self.tx_hit_compiling = false;
        self.tx_hit_family_compiling = false;
        self.txs_with_interpreter_while_compiling = 0;
        self.txs_with_interpreter_while_family_compiling = 0;
        units
    }
}

// ── Execution ──────────────────────────────────────────────────────────────

#[derive(Clone)]
enum Route {
    Interpreter,
    Native { artifact: Rc<Loaded>, table: Option<Rc<[u8]>> },
}

struct OnlineHandler<'a> {
    rt: &'a mut Runtime,
    /// Route of every live frame, by depth, fixed at the frame's first
    /// segment: a compiled frame resumes through its own artifact's
    /// `resume_at`, so switching artifacts (or interpreter <-> native) in the
    /// middle of a frame would corrupt it.
    routes: Vec<Option<(Option<B256>, Route)>>,
}

impl Handler for OnlineHandler<'_> {
    type Evm = BenchEvm;
    type Error = BenchError;
    type HaltReason = OpHaltReason;

    fn run_exec_loop(
        &mut self,
        evm: &mut Self::Evm,
        first_frame_input: revm::interpreter::interpreter_action::FrameInit,
    ) -> Result<FrameResult, Self::Error> {
        if self.rt.tracing {
            trace_frame_init(&first_frame_input);
        }
        let res = evm.frame_init(first_frame_input)?;
        if let ItemOrResult::Result(frame_result) = res {
            if self.rt.tracing {
                trace_frame_result(&frame_result);
            }
            return Ok(frame_result);
        }
        loop {
            let call_or_result = self.run_frame(evm)?;
            let result = match call_or_result {
                ItemOrResult::Item(init) => {
                    if self.rt.tracing {
                        trace_frame_init(&init);
                    }
                    match evm.frame_init(init)? {
                        ItemOrResult::Item(_) => continue,
                        ItemOrResult::Result(result) => result,
                    }
                }
                ItemOrResult::Result(result) => result,
            };
            if self.rt.tracing {
                trace_frame_result(&result);
            }
            if let Some(result) = evm.frame_return_result(result)? {
                return Ok(result);
            }
        }
    }
}

/// `--trace-tx`: one line per frame entry (depth, target, gas limit) and
/// exit (result, gas spent and left), to align a divergence with a
/// mainnet call trace.
fn trace_frame_init(init: &revm::interpreter::interpreter_action::FrameInit) {
    use revm::interpreter::interpreter_action::{CallInput, FrameInput};
    match &init.frame_input {
        FrameInput::Call(c) => {
            let input = match &c.input {
                CallInput::Bytes(b) => format!("0x{}", hex::encode(&b[..b.len().min(4)])),
                CallInput::SharedBuffer(r) => format!("shared {} B", r.len()),
            };
            eprintln!(
                "  frame> depth {} {:?} to {} gas_limit {} input {input}",
                init.depth, c.scheme, c.target_address, c.gas_limit
            );
        }
        FrameInput::Create(c) => {
            eprintln!("  frame> depth {} create gas_limit {}", init.depth, c.gas_limit)
        }
        FrameInput::Empty => eprintln!("  frame> depth {} empty", init.depth),
    }
}

/// `--trace-tx`, interpreter frames: run step by step and print pc, opcode
/// and gas left before each instruction (geth `structLogs` order).
fn trace_interpreter_frame(
    evm: &mut BenchEvm,
    depth: usize,
) -> Result<ItemOrResult<revm::interpreter::interpreter_action::FrameInit, FrameResult>, BenchError> {
    use revm::handler::instructions::InstructionProvider;
    use revm::interpreter::interpreter_types::{Jumps, LoopControl};
    let (ctx, frame_stack, instructions) = (&mut evm.0.ctx, &mut evm.0.frame_stack, &mut evm.0.instruction);
    let frame = frame_stack.get();
    let table = instructions.instruction_table();
    while frame.interpreter.bytecode.is_not_end() {
        eprintln!(
            "  step depth {depth} pc {} op {:#04x} gas {}",
            frame.interpreter.bytecode.pc(),
            frame.interpreter.bytecode.opcode(),
            frame.interpreter.gas.remaining()
        );
        frame.interpreter.step(table, ctx);
    }
    let action = frame.interpreter.take_next_action();
    let result = frame.process_next_action::<_, BenchError>(ctx, action).inspect(|i| {
        if i.is_result() {
            frame.set_finished(true);
        }
    })?;
    Ok(result)
}

fn trace_frame_result(result: &FrameResult) {
    let r = match result {
        FrameResult::Call(o) => &o.result,
        FrameResult::Create(o) => &o.result,
    };
    eprintln!(
        "  frame< {:?} spent {} remaining {} refunded {} output {} B",
        r.result,
        r.gas.spent(),
        r.gas.remaining(),
        r.gas.refunded(),
        r.output.len()
    );
}

impl OnlineHandler<'_> {
    fn run_frame(
        &mut self,
        evm: &mut BenchEvm,
    ) -> Result<ItemOrResult<revm::interpreter::interpreter_action::FrameInit, FrameResult>, BenchError>
    {
        let depth = evm.0.frame_stack.index().map_or(0, |i| i + 1);
        assert!(depth > 0, "no frame to run");
        self.routes.truncate(depth);
        self.routes.resize(depth, None);
        let (ctx, frame_stack) = (&mut evm.0.ctx, &mut evm.0.frame_stack);
        let frame = frame_stack.get();
        let lookup = bin_common::should_lookup_jit(
            frame.data.is_create(),
            frame.interpreter.input.bytecode_address,
            frame.interpreter.bytecode.is_empty(),
        );
        let hash = lookup.then(|| frame.interpreter.bytecode.get_or_calculate_hash());
        let slot = &mut self.routes[depth - 1];
        let route = match slot {
            Some((pinned_hash, route)) => {
                assert_eq!(*pinned_hash, hash, "frame at depth {depth} changed code between segments");
                route.clone()
            }
            None => {
                let route = match hash {
                    Some(h) => self.rt.resolve(h),
                    None => {
                        self.rt.frames.interpreter_create_or_empty += 1;
                        Route::Interpreter
                    }
                };
                if self.rt.tracing {
                    let kind = match &route {
                        Route::Interpreter => "interpreter".to_string(),
                        Route::Native { table: Some(t), .. } => format!("native, table {} B", t.len()),
                        Route::Native { table: None, .. } => "native, no table".to_string(),
                    };
                    let what = hash.map_or("create/empty".to_string(), |h| format!("{h:#x} {}", self.rt.describe(h)));
                    eprintln!("  trace depth {depth}: {kind}: {what}");
                }
                *slot = Some((hash, route.clone()));
                route
            }
        };
        match route {
            Route::Interpreter => {
                drop((ctx, frame_stack));
                if self.rt.tracing {
                    return trace_interpreter_frame(evm, depth);
                }
                Ok(evm.frame_run()?)
            }
            Route::Native { artifact, table } => {
                let action = unsafe {
                    match &table {
                        Some(t) => artifact.f.call_with_interpreter_data(&mut frame.interpreter, ctx, t.as_ptr()),
                        None => artifact.f.call_with_interpreter(&mut frame.interpreter, ctx),
                    }
                };
                let result = frame.process_next_action::<_, BenchError>(ctx, action).inspect(|i| {
                    if i.is_result() {
                        frame.set_finished(true);
                    }
                })?;
                Ok(result)
            }
        }
    }
}

type TxOutcome = Result<ExecutionResult<OpHaltReason>, String>;

/// Print, field by field, how two final block states differ (first 10 accounts).
fn report_state_diff(block: u64, a: &EvmState, b: &EvmState) {
    eprintln!("STATE MISMATCH block {block}: {} vs {} accounts", a.len(), b.len());
    let mut addrs: Vec<_> = a.keys().chain(b.keys()).copied().collect();
    addrs.sort();
    addrs.dedup();
    let mut shown = 0;
    for addr in addrs {
        let (x, y) = (a.get(&addr), b.get(&addr));
        if x == y {
            continue;
        }
        shown += 1;
        if shown > 10 {
            eprintln!("  ...");
            break;
        }
        let (Some(x), Some(y)) = (x, y) else {
            eprintln!("  {addr}: present only in {}", if x.is_some() { "interpreter" } else { "online" });
            continue;
        };
        eprintln!("  {addr}:");
        if x.info != y.info {
            eprintln!("    info interpreter {:?}\n    info online      {:?}", x.info, y.info);
        }
        if x.status != y.status {
            eprintln!("    status interpreter {:?} online {:?}", x.status, y.status);
        }
        if x.transaction_id != y.transaction_id {
            eprintln!("    transaction_id interpreter {} online {}", x.transaction_id, y.transaction_id);
        }
        let mut keys: Vec<_> = x.storage.keys().chain(y.storage.keys()).copied().collect();
        keys.sort();
        keys.dedup();
        for k in keys {
            let (sx, sy) = (x.storage.get(&k), y.storage.get(&k));
            if sx != sy {
                eprintln!("    slot {k:#x}: interpreter {sx:?}\n    {:>w$}   online {sy:?}", "", w = 6);
            }
        }
    }
}

/// Run every non-deposit transaction of the block on a fresh EVM over the
/// block's pre-state (BinLoader has applied the deposits) and return the
/// per-transaction results (None for deposits) plus the block's final state.
fn run_block(
    loader: &BinLoader,
    mut run_tx: impl FnMut(&mut BenchEvm) -> TxOutcome,
) -> (Vec<Option<TxOutcome>>, EvmState) {
    let chain_id = Some(loader.chain_id());
    let cfg = build_op_cfg(chain_id);
    let mut evm: BenchEvm = op_revm::OpEvm::new(
        OpCtx::<EmptyDB>::op()
            .with_cfg(cfg)
            .with_block(loader.block_env()).with_db(loader.build_cache_db())
            .with_tx(OpTransaction::builder().build_fill()),
        (),
    );
    let mut results = Vec::with_capacity(loader.tx_count());
    for tx_bin in loader.raw_txs() {
        if tx_bin.tx_type == 0x7e {
            results.push(None);
            continue;
        }
        evm.0.ctx.tx = build_op_tx(tx_bin);
        results.push(Some(run_tx(&mut evm)));
    }
    let state = evm.ctx().journal_mut().finalize();
    (results, state)
}

/// Warm-start counters, present only in a `--split-blocks` run.
#[derive(Serialize)]
struct WarmStart {
    warm_up_blocks: u64,
    warm_up_bytecodes: usize,
    hot_families: usize,
    hot_solos: usize,
    precompiled_units: usize,
}

#[derive(Default, Serialize)]
struct Totals {
    #[serde(flatten, skip_serializing_if = "Option::is_none")]
    warm_start: Option<WarmStart>,
    blocks_executed: u64,
    blocks_missing: u64,
    txs_compared: u64,
    tx_mismatches: u64,
    state_mismatches: u64,
    txs_with_interpreter_while_compiling: u64,
    txs_with_interpreter_while_family_compiling: u64,
    bytecodes_admitted: usize,
    bytecodes_skipped: usize,
    events: BTreeMap<String, u64>,
    frames: FrameCounts,
}

#[derive(Serialize)]
struct Output {
    bench_dir: String,
    start_block: u64,
    block_count: u64,
    skeleton_mode: String,
    policy: String,
    seed: Option<String>,
    compile_threads: usize,
    cache_dir: String,
    split_blocks: u64,
    hot_set: Option<String>,
    new_bytecode: &'static str,
    system: &'static str,
    compile_ms: Option<String>,
    publish_rule: &'static str,
    totals: Totals,
    seeds: SeedStats,
    compile_events: Vec<CompileEventOut>,
    events: Vec<Event>,
}

fn main() {
    let args = Args::parse();
    let t0 = Instant::now();
    let seeds: HashMap<String, SeedJson> = match (&args.seed, args.policy) {
        (Some(p), OnlinePolicy::DescriptorReal) => serde_json::from_slice(
            &std::fs::read(p).unwrap_or_else(|e| panic!("read seed file {p}: {e}")),
        )
        .unwrap_or_else(|e| panic!("parse seed file {p}: {e}")),
        (None, OnlinePolicy::DescriptorReal) => panic!("--policy descriptor_real needs --seed"),
        (Some(_), other) => panic!("--seed is only used by descriptor_real, not {}", other.as_str()),
        (None, _) => HashMap::new(),
    };
    let hot: Option<HotSet> = match (&args.hot_set, args.split_blocks) {
        (Some(p), n) if n > 0 => {
            let j: HotSetJson = serde_json::from_slice(
                &std::fs::read(p).unwrap_or_else(|e| panic!("read hot set {p}: {e}")),
            )
            .unwrap_or_else(|e| panic!("parse hot set {p}: {e}"));
            let mut families: Vec<u64> = j
                .families
                .iter()
                .map(|s| {
                    u64::from_str_radix(s, 16)
                        .unwrap_or_else(|e| panic!("hot set family '{s}': {e}"))
                })
                .collect();
            families.sort_unstable();
            let mut solos = j.solos;
            solos.sort_unstable();
            assert!(
                args.system != System::PerHash || families.is_empty(),
                "--system per_hash needs a hot set without families, got {} of them",
                families.len()
            );
            Some(HotSet { families, solos })
        }
        (None, n) if n > 0 => panic!("--split-blocks needs --hot-set"),
        (Some(_), _) => panic!("--hot-set is only used with --split-blocks"),
        (None, _) => None,
    };
    assert!(
        args.split_blocks < args.block_count,
        "--split-blocks {} leaves no measured block in a range of {}",
        args.split_blocks,
        args.block_count
    );
    let compile_ms: Option<CompileMsJson> = args.compile_ms.as_ref().map(|p| {
        serde_json::from_slice(
            &std::fs::read(p).unwrap_or_else(|e| panic!("read compile times {p}: {e}")),
        )
        .unwrap_or_else(|e| panic!("parse compile times {p}: {e}"))
    });
    let cache_dir = PathBuf::from(&args.cache_dir);
    let per_hash_dir = cache_dir.join("per_hash");
    let family_dir = cache_dir.join(format!(
        "skelot_{}_online_{}",
        args.skeleton_mode.as_str(),
        args.policy.as_str()
    ));
    std::fs::create_dir_all(&per_hash_dir).expect("create per_hash cache dir");
    std::fs::create_dir_all(&family_dir).expect("create family cache dir");

    let mut rt = Runtime {
        mode: args.skeleton_mode,
        policy: args.policy,
        system: args.system,
        new_bytecode: args.new_bytecode,
        seeds,
        per_hash_dir,
        family_dir,
        families: HashMap::new(),
        codes: HashMap::new(),
        pool: CompilePool::new(args.compile_threads),
        start_block: args.start_block,
        block: args.start_block,
        warm_start: args.split_blocks > 0,
        warming: args.split_blocks > 0,
        allow_compiles: args.split_blocks == 0,
        allow_per_hash: args.split_blocks == 0,
        hot_families: hot.as_ref().map_or_else(Default::default, |h| {
            h.families.iter().copied().collect()
        }),
        warm_bytes: HashMap::new(),
        compile_ms,
        workers_free: vec![0.0; args.compile_threads],
        ready_block: HashMap::new(),
        routes: args.routes_out.as_ref().map(|_| BTreeMap::new()),
        events: Vec::new(),
        compile_events: Vec::new(),
        frames: FrameCounts::default(),
        seed_stats: SeedStats::default(),
        compiling_frames: BTreeMap::new(),
        tx_hit_compiling: false,
        tx_hit_family_compiling: false,
        txs_with_interpreter_while_compiling: 0,
        txs_with_interpreter_while_family_compiling: 0,
        tracing: false,
        force_interpreter: args.force_interpreter.iter().copied().collect(),
    };
    let trace_at: Option<(u64, usize)> = args.trace_tx.as_deref().map(|t| {
        let (b, i) = t.split_once(':').expect("--trace-tx is <block>:<tx index>");
        (b.parse().expect("trace block"), i.parse().expect("trace tx index"))
    });
    let mut totals = Totals::default();
    let mut skipped_codes: std::collections::HashSet<B256> = std::collections::HashSet::new();
    let bench_dir = Path::new(&args.bench_dir);

    let first_measured = args.start_block + args.split_blocks;
    let mut warm_up_blocks = 0u64;
    let mut warm_up_bytecodes = 0usize;
    let mut precompiled_units = 0usize;

    for bn in args.start_block..args.start_block + args.block_count {
        rt.block = bn;
        if rt.warming && bn == first_measured {
            precompiled_units = rt.finish_warm_up(hot.as_ref().unwrap());
        }
        let state_path = bench_dir.join(format!("states/{bn}.bin"));
        if !state_path.exists() {
            // arrival_replay skips absent snapshots the same way.
            totals.blocks_missing += 1;
            continue;
        }
        let loader = BinLoader::new(bench_dir, bn).unwrap_or_else(|e| panic!("block {bn}: {e}"));

        let mut new_codes: Vec<(B256, Vec<u8>)> = Vec::new();
        for (hash, bytecode) in loader.code_values() {
            if rt.codes.contains_key(hash) {
                continue;
            }
            let raw = bytecode.original_byte_slice();
            if should_skip_bytes(raw) {
                if skipped_codes.insert(*hash) {
                    totals.bytecodes_skipped += 1;
                }
                continue;
            }
            new_codes.push((*hash, raw.to_vec()));
        }
        new_codes.sort_by_key(|(h, _)| *h);
        for (hash, raw) in &new_codes {
            rt.admit(*hash, raw);
        }
        if rt.warming {
            warm_up_blocks += 1;
            warm_up_bytecodes += new_codes.len();
            continue;
        }
        totals.bytecodes_admitted += new_codes.len();

        let (interp, interp_state) = run_block(&loader, |evm| {
            let mut h = NativeHandler;
            h.run(evm).map_err(|e| format!("{e:?}"))
        });
        let mut tx_index = 0usize;
        let (online, online_state) = run_block(&loader, |evm| {
            rt.tx_hit_compiling = false;
            rt.tx_hit_family_compiling = false;
            // run_block passes only non-deposit transactions, so count
            // positions from the tx list.
            while loader.raw_txs()[tx_index].tx_type == 0x7e {
                tx_index += 1;
            }
            rt.tracing = trace_at == Some((bn, tx_index));
            if rt.tracing {
                eprintln!("trace block {bn} tx {tx_index}");
            }
            tx_index += 1;
            let mut h = OnlineHandler { rt: &mut rt, routes: Vec::new() };
            let r = h.run(evm).map_err(|e| format!("{e:?}"));
            assert!(
                h.routes.len() <= 1,
                "frame routes left over after the transaction: {}",
                h.routes.len()
            );
            if rt.tx_hit_compiling {
                rt.txs_with_interpreter_while_compiling += 1;
            }
            if rt.tx_hit_family_compiling {
                rt.txs_with_interpreter_while_family_compiling += 1;
            }
            r
        });
        for (i, (a, b)) in interp.iter().zip(online.iter()).enumerate() {
            if a.is_some() {
                totals.txs_compared += 1;
            }
            if a != b {
                totals.tx_mismatches += 1;
                eprintln!("MISMATCH block {bn} tx {i}\n  interpreter: {a:?}\n  online:      {b:?}");
            }
        }
        if interp_state != online_state {
            totals.state_mismatches += 1;
            report_state_diff(bn, &interp_state, &online_state);
        }
        assert!(
            totals.tx_mismatches == 0 && totals.state_mismatches == 0,
            "online execution diverged from the interpreter at block {bn}; aborting"
        );
        totals.blocks_executed += 1;
        rt.end_block();
        if (bn - args.start_block + 1) % 100 == 0 {
            eprintln!(
                "[block {bn}] {} codes, {} families, {} events, {:.1}s",
                rt.codes.len(),
                rt.families.len(),
                rt.events.len(),
                t0.elapsed().as_secs_f64()
            );
        }
    }

    totals.txs_with_interpreter_while_compiling = rt.txs_with_interpreter_while_compiling;
    totals.txs_with_interpreter_while_family_compiling = rt.txs_with_interpreter_while_family_compiling;
    for e in &rt.events {
        *totals.events.entry(e.kind.to_string()).or_default() += 1;
    }
    if let Some(h) = &hot {
        totals.warm_start = Some(WarmStart {
            warm_up_blocks,
            warm_up_bytecodes,
            hot_families: h.families.len(),
            hot_solos: h.solos.len(),
            precompiled_units,
        });
    }
    let Runtime { events, compile_events, frames, seed_stats, pool, routes, .. } = rt;
    pool.shutdown();
    totals.frames = frames;
    if let Some(path) = &args.routes_out {
        let mut tsv = String::from("block\tcode_hash\troute\tframes\n");
        for ((block, hash, route), frames) in routes.expect("--routes-out without a route map") {
            tsv.push_str(&format!("{block}\t{hash:#x}\t{route}\t{frames}\n"));
        }
        std::fs::write(path, tsv).unwrap_or_else(|e| panic!("write --routes-out {path}: {e}"));
    }
    let out = Output {
        bench_dir: args.bench_dir.clone(),
        start_block: args.start_block,
        block_count: args.block_count,
        skeleton_mode: args.skeleton_mode.as_str().to_string(),
        policy: args.policy.as_str().to_string(),
        seed: args.seed.clone(),
        compile_threads: args.compile_threads,
        cache_dir: args.cache_dir.clone(),
        split_blocks: args.split_blocks,
        hot_set: args.hot_set.clone(),
        new_bytecode: args.new_bytecode.as_str(),
        system: args.system.as_str(),
        compile_ms: args.compile_ms.clone(),
        publish_rule: if args.compile_ms.is_some() { "completion_time" } else { "block_boundary" },
        totals,
        seeds: seed_stats,
        compile_events,
        events,
    };
    if let Some(parent) = Path::new(&args.out).parent() {
        std::fs::create_dir_all(parent).unwrap_or_else(|e| panic!("create_dir_all {:?}: {e}", parent));
    }
    std::fs::write(&args.out, serde_json::to_vec_pretty(&out).unwrap()).expect("write --out");
    println!(
        "blocks {} (missing {})  txs compared {}  mismatches {}  events {:?}",
        out.totals.blocks_executed,
        out.totals.blocks_missing,
        out.totals.txs_compared,
        out.totals.tx_mismatches,
        out.totals.events
    );
    println!("frames {}", serde_json::to_string(&out.totals.frames).unwrap());
    println!("seeds {}", serde_json::to_string(&out.seeds).unwrap());
    eprintln!("done in {:.1}s", t0.elapsed().as_secs_f64());
}
