//! Looking into the analysis cache a test repository's builds wrote.

// Each test crate includes this file and uses a part of it.
#![allow(dead_code)]

use std::fs;
use std::path::PathBuf;

use anyhow::{Context, Result, ensure};
use semdiff_core::graph::Graph;

use crate::harness::TestRepo;

pub fn cache_files(case: &TestRepo) -> Result<Vec<PathBuf>> {
    let directory = case.repo.commondir().join("semdiff").join("analysis");
    let files = fs::read_dir(&directory)
        .with_context(|| format!("no {}", directory.display()))?
        .map(|entry| Ok(entry?.path()))
        .collect::<Result<Vec<_>>>()?;
    ensure!(!files.is_empty(), "no analysis cache file");
    Ok(files)
}

/// Renames `name` to as many `x`s in every cache file (the format is
/// binary), to see later whether the cache or the source answered.
pub fn tamper(case: &TestRepo, name: &str) -> Result<()> {
    let mut found = false;
    for path in cache_files(case)? {
        let mut bytes = fs::read(&path)?;
        for start in 0..bytes.len().saturating_sub(name.len()) {
            if bytes.get(start..start + name.len()) == Some(name.as_bytes()) {
                bytes[start..start + name.len()].fill(b'x');
                found = true;
            }
        }
        fs::write(path, bytes)?;
    }
    ensure!(found, "{name} in cache");
    Ok(())
}

pub fn names(graph: &Graph, file: &str) -> Vec<String> {
    graph
        .file_entities(file)
        .iter()
        .map(|node| node.name.clone())
        .collect()
}
