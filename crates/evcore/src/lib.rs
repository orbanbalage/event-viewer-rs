//! UI-independent event log engine for event-viewer-rs.
//!
//! See `docs/architecture.md` for the design. In short: rows are read lazily, a page at a time, around what the
//! user is looking at, and all reading and formatting happens on worker threads.

pub mod backend;
pub mod customview;
pub mod engine;
pub mod eventxml;
pub mod fake;
pub mod filter;
pub mod index;
pub mod model;
pub mod summary;
pub mod task;

#[cfg(windows)]
pub mod account;
#[cfg(windows)]
pub mod classic;
#[cfg(windows)]
pub mod modern;
#[cfg(windows)]
mod wide;

pub use backend::{Backend, Error, OpenLog, Result};
pub use engine::{Engine, ExportFormat, Notice, Sort, ViewFilter, ViewSpec};
pub use filter::Filter;
pub use model::{Column, Formatted, Level, LogId, LogNode, RowData};
