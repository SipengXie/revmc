//! Variant-set files: per label, one explicit variant mask (PUSH ordinals)
//! per skeleton family. Shared by the compile driver, the registry build, and
//! the paired runtime benchmark so all three use the same masks.
//!
//! Schema (`skelot-variant-sets/1`):
//! ```json
//! { "schema": "skelot-variant-sets/1", "skeleton_mode": "emse",
//!   "sets": { "<label>": { "<skel_hash, 16 lowercase hex>": [ordinal, ...] } } }
//! ```
//! Ordinals index `extract_push_immediates(bytecode_view(member, mode))`.

#![allow(dead_code)]

use std::collections::{BTreeMap, HashMap};
use std::path::Path;

use revmc::emse::SkeletonMode;

pub const VARIANT_SETS_SCHEMA: &str = "skelot-variant-sets/1";

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct VariantSetsFile {
    schema: String,
    skeleton_mode: String,
    sets: BTreeMap<String, BTreeMap<String, Vec<u32>>>,
}

/// Parsed and validated variant-set file.
pub struct VariantSets {
    pub path: String,
    pub labels: BTreeMap<String, HashMap<u64, Vec<u32>>>,
}

/// Load `path` and check it against the run's skeleton mode. Any schema
/// violation aborts: a malformed mask would silently change table layouts.
pub fn load_variant_sets(path: &str, skeleton_mode: SkeletonMode) -> VariantSets {
    let raw = std::fs::read(Path::new(path))
        .unwrap_or_else(|e| panic!("read variant-set file {path}: {e}"));
    let file: VariantSetsFile = serde_json::from_slice(&raw)
        .unwrap_or_else(|e| panic!("parse variant-set file {path}: {e}"));
    assert_eq!(
        file.schema, VARIANT_SETS_SCHEMA,
        "{path}: schema {} is not {VARIANT_SETS_SCHEMA}",
        file.schema
    );
    assert_eq!(
        file.skeleton_mode,
        skeleton_mode.as_str(),
        "{path}: masks were derived under skeleton_mode={}, this run uses {}",
        file.skeleton_mode,
        skeleton_mode.as_str()
    );
    assert!(!file.sets.is_empty(), "{path}: no labels");
    let mut labels = BTreeMap::new();
    for (label, families) in file.sets {
        assert!(
            is_valid_label(&label),
            "{path}: label '{label}' must be non-empty [a-z0-9_] (it names a cache directory)"
        );
        let mut masks = HashMap::with_capacity(families.len());
        for (key, ordinals) in families {
            assert!(
                key.len() == 16 && key.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
                "{path}: label {label}: family key '{key}' is not 16 lowercase hex digits"
            );
            assert!(
                ordinals.windows(2).all(|w| w[0] < w[1]),
                "{path}: label {label}: family {key}: ordinals are not strictly increasing"
            );
            masks.insert(u64::from_str_radix(&key, 16).unwrap(), ordinals);
        }
        labels.insert(label, masks);
    }
    VariantSets { path: path.to_string(), labels }
}

impl VariantSets {
    /// The masks of one label; an unknown label aborts.
    pub fn label(&self, label: &str) -> &HashMap<u64, Vec<u32>> {
        self.labels.get(label).unwrap_or_else(|| {
            panic!(
                "{}: no label '{label}' (labels: {:?})",
                self.path,
                self.labels.keys().collect::<Vec<_>>()
            )
        })
    }
}

pub fn is_valid_label(label: &str) -> bool {
    !label.is_empty() && label.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
}

/// Classify-mode fingerprint stored in registries built from a label.
pub fn explicit_classify_tag(label: &str) -> String {
    format!("explicit:{label}")
}

/// Cache subdirectory holding the artifacts compiled from a label's masks.
pub fn label_cache_dir_name(skeleton_mode: SkeletonMode, label: &str) -> String {
    match skeleton_mode {
        SkeletonMode::Current => format!("skelot_{label}"),
        SkeletonMode::Emse => format!("skelot_emse_{label}"),
    }
}

/// Registry file written for a label.
pub fn label_registry_file_name(skeleton_mode: SkeletonMode, label: &str) -> String {
    match skeleton_mode {
        SkeletonMode::Current => format!("skeleton_registry_full_{label}.bin"),
        SkeletonMode::Emse => format!("skeleton_registry_full_emse_{label}.bin"),
    }
}
