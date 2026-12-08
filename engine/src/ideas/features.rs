//! Turns a [`SymbolContext`] into [`Features`], and BTC's context into the
//! run-wide [`Backdrop`].

use super::{Backdrop, Features, SymbolContext};

/// Indicator snapshot for one pair. None when the pair has no closed daily
/// or hourly candle at all; individual indicators are None when their
/// history is too short. `backdrop` supplies BTC's return for `rs_btc`.
pub fn compute(ctx: &SymbolContext, backdrop: &Backdrop) -> Option<Features> {
    let _ = (ctx, backdrop);
    todo!("LANE A")
}

/// BTC regime for gate 2 and relative strength, from BTCUSDT's context.
pub fn backdrop(btc: &SymbolContext) -> Backdrop {
    let _ = btc;
    todo!("LANE A")
}
