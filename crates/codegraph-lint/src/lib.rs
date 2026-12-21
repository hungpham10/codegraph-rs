//! Lint rules for codegraph-conventional code (the `codegraph lint` family).
//!
//! Consumes the same graph facts as the rest of codegraph (symbols, kinds,
//! call graph) and reports violations against a team policy.

pub mod config;
pub mod coverage;
pub mod engine;
pub mod glob;
pub mod guide;
pub mod index;
pub mod packs;
pub mod policy;
pub mod rhai;
