//! Local usage telemetry: [`store`] records events, [`stats`] reports on them.

mod stats;
mod store;
#[cfg(test)]
mod tests;

pub use stats::*;
pub use store::*;
