//! Safe futures leverage (section 5): exact liquidation-safe bound, haircut
//! and class ceilings, then the lowest leverage that fits a margin slot.

use rust_decimal::Decimal;
use rust_decimal::dec;
use rust_decimal::prelude::ToPrimitive;

use super::{Side, decimal_string};
use crate::market::classify::CoinClass;
use crate::risk::{LIQUIDATION_BUFFER_RATE, MAINTENANCE_MARGIN_RATE};

/// Binance USDT-M's highest possible leverage.
const MAX_LEVERAGE: u32 = 125;
/// Share of the account that all open slots together may lock as margin.
const SLOT_BUDGET: Decimal = dec!(0.80);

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
    match class {
        CoinClass::Core => 10,
        CoinClass::Large => 5,
        CoinClass::Small => 3,
        CoinClass::Stable => 1,
    }
}

/// L_liq(d, side): the largest integer leverage whose estimated isolated
/// liquidation stays more than the buffer beyond a stop at fractional
/// distance `distance` (section 5.1). 0 when even 1x does not qualify.
///
/// The condition is `L * k < 1` with, for a long,
/// `k = d + b + m (1 - d - b)` and, for a short, `k = d + b + m (1 + d + b)`.
/// It is the same inequality `risk::calculate` applies in its
/// `liquidation_stop` rule, evaluated with multiplications only.
pub fn liquidation_max(distance: Decimal, side: Side) -> u32 {
    if distance <= Decimal::ZERO {
        return 0;
    }
    let m = MAINTENANCE_MARGIN_RATE;
    let reach = distance + LIQUIDATION_BUFFER_RATE;
    let k = match side {
        Side::Long => reach + m * (Decimal::ONE - reach),
        Side::Short => reach + m * (Decimal::ONE + reach),
    };
    let mut best = 0;
    for l in 1..=MAX_LEVERAGE {
        match Decimal::from(l).checked_mul(k) {
            Some(product) if product < Decimal::ONE => best = l,
            _ => break,
        }
    }
    best
}

/// L_safe = min(L_class, L_exch, max(1, floor(0.65 * L_liq))).
pub fn safe_max(distance: Decimal, side: Side, class: CoinClass, exchange_max: Option<u32>) -> u32 {
    let haircut = (liquidation_max(distance, side) * 65 / 100).max(1);
    class_ceiling(class)
        .min(exchange_max.unwrap_or(MAX_LEVERAGE))
        .min(haircut)
        .max(1)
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
    let l_liquidation = liquidation_max(distance, side);
    let l_class = class_ceiling(class);
    let l_safe = safe_max(distance, side, class, exchange_max);
    let n = max_open_positions.max(1);
    let slots = Decimal::from(n);
    let slot_percent = SLOT_BUDGET * Decimal::ONE_HUNDRED / slots;

    let (l_min, mut slot_exceeded) = if equity <= Decimal::ZERO {
        (l_safe, true)
    } else if notional <= Decimal::ZERO {
        (1, false)
    } else {
        // L_min = ceil(notional / (m_slot * equity)), m_slot = 0.80 / N.
        let needed = notional
            .checked_mul(slots)
            .and_then(|x| x.checked_div(SLOT_BUDGET * equity))
            .map(|x| x.ceil())
            .and_then(|x| x.to_u32());
        (needed.unwrap_or(u32::MAX).max(1), false)
    };

    let recommended = if l_min <= l_safe {
        l_min
    } else {
        slot_exceeded = true;
        l_safe
    };

    let slot_text = decimal_string(slot_percent.round_dp(2));
    let (note_en, note_tr) = if slot_exceeded {
        (
            format!(
                "Even at the safe maximum of {l_safe}x the margin exceeds one of {n} slots \
                 ({slot_text}% of equity). Reduce the quantity rather than raise leverage."
            ),
            format!(
                "Güvenli üst sınır olan {l_safe}x kaldıraçta bile marjin {n} slottan birini \
                 (özsermayenin %{slot_text} kadarı) aşıyor. Kaldıracı artırmak yerine miktarı azaltın."
            ),
        )
    } else {
        (
            format!(
                "{recommended}x is the lowest leverage that keeps margin within one of {n} slots \
                 ({slot_text}% of equity)."
            ),
            format!(
                "{recommended}x, marjini {n} slottan birinin (özsermayenin %{slot_text} kadarı) \
                 içinde tutan en düşük kaldıraçtır."
            ),
        )
    };

    Selection {
        recommended,
        l_min,
        l_safe,
        l_liquidation,
        l_class,
        slot_exceeded,
        note_en,
        note_tr,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::risk::{
        AccountMarket, Activity, Input, Market, Profile, QUANTITY_STEP, Status, calculate,
    };

    #[test]
    fn worked_example_short_core() {
        let s = select(
            dec!(4000),
            dec!(10000),
            5,
            dec!(0.0375),
            Side::Short,
            CoinClass::Core,
            None,
        );
        assert_eq!(s.l_liquidation, 18);
        assert_eq!(s.l_class, 10);
        assert_eq!(s.l_safe, 10);
        assert_eq!(s.l_min, 3);
        assert_eq!(s.recommended, 3);
        assert!(!s.slot_exceeded);
        assert!(s.note_en.contains("lowest leverage"));
        assert!(s.note_en.contains("16% of equity"));
        assert!(s.note_tr.contains("en düşük"));
    }

    #[test]
    fn long_example() {
        // k = 0.0475 + 0.005 * 0.9525 = 0.0522625; 19 * k = 0.993 < 1, 20 * k > 1.
        assert_eq!(liquidation_max(dec!(0.0375), Side::Long), 19);
        // 0.65 * 19 = 12.35 -> 12; the large-cap ceiling of 5 wins.
        let s = select(
            dec!(1000),
            dec!(10000),
            5,
            dec!(0.0375),
            Side::Long,
            CoinClass::Large,
            None,
        );
        assert_eq!(
            (s.l_liquidation, s.l_safe, s.l_min, s.recommended),
            (19, 5, 1, 1)
        );
    }

    #[test]
    fn exchange_cap_and_haircut() {
        assert_eq!(
            safe_max(dec!(0.0375), Side::Short, CoinClass::Core, Some(4)),
            4
        );
        // d = 0.2: k = 0.21 + 0.005 * 1.21 = 0.21605, L_liq = 4, floor(2.6) = 2.
        assert_eq!(liquidation_max(dec!(0.2), Side::Short), 4);
        assert_eq!(safe_max(dec!(0.2), Side::Short, CoinClass::Core, None), 2);
    }

    #[test]
    fn degenerate_distances() {
        assert_eq!(liquidation_max(Decimal::ZERO, Side::Long), 0);
        assert_eq!(liquidation_max(dec!(-0.01), Side::Short), 0);
        // 1x fails: k >= 1.
        assert_eq!(liquidation_max(dec!(1), Side::Long), 0);
        assert_eq!(safe_max(dec!(1), Side::Long, CoinClass::Core, None), 1);
        assert_eq!(class_ceiling(CoinClass::Stable), 1);
        assert_eq!(class_ceiling(CoinClass::Small), 3);
    }

    #[test]
    fn slot_exceeded_prefers_safe_leverage() {
        // 5x equity of notional over 5 slots needs 5 * 5 / 0.8 = 32x.
        let s = select(
            dec!(50000),
            dec!(10000),
            5,
            dec!(0.0375),
            Side::Long,
            CoinClass::Core,
            None,
        );
        assert_eq!(s.l_min, 32);
        assert_eq!(s.recommended, s.l_safe);
        assert!(s.slot_exceeded);
        assert!(s.note_en.contains("Reduce the quantity"));
        assert!(s.note_tr.contains("miktarı azaltın"));
    }

    #[test]
    fn non_positive_equity_and_zero_slots() {
        let s = select(
            dec!(100),
            Decimal::ZERO,
            5,
            dec!(0.02),
            Side::Long,
            CoinClass::Core,
            None,
        );
        assert!(s.slot_exceeded);
        assert_eq!(s.recommended, s.l_safe);
        // Zero slots behave as one: 0.8 of equity, so 1000 / 800 -> 2x.
        let s = select(
            dec!(1000),
            dec!(1000),
            0,
            dec!(0.02),
            Side::Long,
            CoinClass::Core,
            None,
        );
        assert_eq!(s.l_min, 2);
    }

    fn liquidation_status(side: Side, distance: Decimal, leverage: u32) -> Status {
        let entry = dec!(100);
        let stop = match side {
            Side::Long => entry * (Decimal::ONE - distance),
            Side::Short => entry * (Decimal::ONE + distance),
        };
        let input = Input {
            account_market: AccountMarket::Futures,
            leverage: Some(leverage),
            current_class_holding: Decimal::ZERO,
            activity: Activity::default(),
            symbol: "BTCUSDT".into(),
            side,
            entry,
            manual_stop: Some(stop),
            equity: dec!(10000),
            profile: Profile::default(),
        };
        let market = Market {
            class: CoinClass::Core,
            atr: dec!(1),
            quantity_step: QUANTITY_STEP,
        };
        let output = calculate(&input, market).expect("risk calculation");
        output
            .checks
            .iter()
            .find(|c| c.rule_id == "liquidation_stop")
            .expect("liquidation_stop check")
            .status
    }

    #[test]
    fn agrees_with_the_risk_engine() {
        for distance in [
            dec!(0.005),
            dec!(0.01),
            dec!(0.02),
            dec!(0.0375),
            dec!(0.08),
            dec!(0.2),
        ] {
            for side in [Side::Long, Side::Short] {
                let l = liquidation_max(distance, side);
                assert!(l >= 1, "{distance} {side:?}");
                assert_eq!(
                    liquidation_status(side, distance, l),
                    Status::Pass,
                    "L_liq must pass: d={distance} {side:?} L={l}"
                );
                if l < MAX_LEVERAGE {
                    assert_ne!(
                        liquidation_status(side, distance, l + 1),
                        Status::Pass,
                        "L_liq+1 must not pass: d={distance} {side:?} L={}",
                        l + 1
                    );
                }
            }
        }
    }
}
