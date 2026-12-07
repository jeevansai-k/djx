//! DJX core: offline DJ playlist & transition mixer engine.
//!
//! Decoding, analysis, harmonic sequencing, real-time dual-deck mixing, persistence and offline
//! export all live here; the Flutter app is a thin UI over [`api`].

pub mod analyzer;
#[cfg(target_os = "android")]
mod android;
pub mod api;
pub mod audio_engine;
pub mod db;
pub mod decoder;
pub mod dsp_graph;
pub mod exporter;
mod frb_generated;
pub mod metadata;
pub mod mix;
pub mod phrase;
pub mod smart_reorder;
