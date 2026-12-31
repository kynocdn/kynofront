//! Admin UI — shared App state types.
//!
//! Re-exports `App` from `kyno_core`. Both front (the real owner) and
//! admin (a consumer via Arc<App>) use the identical type.

pub use kyno_core::App;
