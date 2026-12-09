// SPDX-License-Identifier: GPL-3.0-only
//! Pixel core: platform-free data contracts and decision logic.
//!
//! Rust port of the Swift `PixelCore` target. Nothing here touches Metal,
//! CoreVideo or the network; GPU and input crates build on these types.

pub mod cadence;
pub mod frame;
pub mod planner;
pub mod provider;
pub mod scene;
pub mod stats;
pub mod stream_clock;
pub mod verdict;

pub use cadence::*;
pub use frame::*;
pub use planner::*;
pub use provider::*;
pub use scene::*;
pub use stats::*;
pub use stream_clock::*;
pub use verdict::*;
