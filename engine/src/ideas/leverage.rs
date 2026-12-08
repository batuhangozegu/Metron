//! Safe futures leverage (section 5): exact liquidation-safe bound, haircut
//! and class ceilings, then the lowest leverage that fits a margin slot.

use rust_decimal::Decimal;

use super::Side;
use crate::market::classify::CoinClass;

/// Section 5.2 output, mirrored by the `LeverageSelection` proto message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Selection {
    /// L*.
    pub recommended: u32,
    pub l_min: u32,
    pub l_safe: u32,
    pub l_liquidation: u32,
    pub l_class: u32,
    /// L_min > L_safe: even L_safe locks more than one slot of margin.
    pub slot_exceeded: bool,
    pub note_en: String,
    pub note_tr: String,
}

/// L_class: core 10, large 5, small 3 (stable 1).
pub fn class_ceiling(class: CoinClass) -> u32 {
    let _ = class;
    todo!("LANE B")
}

/// L_liq(d, side): the largest integer leverage whose estimated isolated
/// liquidation stays more than the buffer beyond a stop at fractional
/// distance `distance` (section 5.1). 0 when even 1x does not qualify.
pub fn liquidation_max(distance: Decimal, side: Side) -> u32 {
    let _ = (distance, side);
    todo!("LANE B")
}

/// L_safe = min(L_class, L_exch, max(1, floor(0.65 * L_liq))).
pub fn safe_max(distance: Decimal, side: Side, class: CoinClass, exchange_max: Option<u32>) -> u32 {
    let _ = (distance, side, class, exchange_max);
    todo!("LANE B")
}

/// Section 5.2 selection for a position of `notional` on an account with
/// `equity` and `max_open_positions` slots.
pub fn select(
    notional: Decimal,
    equity: Decimal,
    max_open_positions: u32,
    distance: Decimal,
    side: Side,
    class: CoinClass,
    exchange_max: Option<u32>,
) -> Selection {
    let _ = (notional, equity, max_open_positions, distance, side, class, exchange_max);
    todo!("LANE B")
}
