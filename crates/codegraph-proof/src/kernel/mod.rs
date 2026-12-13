//! Proof kernel: bounded path enumeration and claim checkers.

pub mod claims;

pub use claims::{check_claim, ClaimStatus, Outcome};
