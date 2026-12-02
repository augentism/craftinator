//! Core crafting engine: mod pools, items, currencies, conditions, strategies
//! and exact probability calculation.
//!
//! This crate deliberately has no I/O and no threading so it can be compiled
//! to WASM for a future UI. Parallelism lives in `craft-sim`.

pub mod calc;
pub mod cond;
pub mod currency;
pub mod action;
pub mod display;
pub mod ev;
pub mod plan;
pub mod item;
pub mod pool;
pub mod rng;
pub mod rules;
pub mod strategy;

pub use craft_data::{Affix, Db, Influence};
