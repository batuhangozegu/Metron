//! Order-book maths: spread and the round-trip cost of a 10,000 USDT order.
//! Pure functions over decimal levels; no floats.

use rust_decimal::{Decimal, RoundingStrategy};

/// Size of the reference market order, in the quote asset.
pub const REFERENCE_NOTIONAL: i64 = 10_000;

/// One order-book level: price and quantity in base units.
pub type Level = (Decimal, Decimal);

#[derive(Debug, Clone, PartialEq)]
pub struct Liquidity {
    pub spread_bps: Decimal,
    /// Buy plus sell impact versus mid, in bps. None when the book is too thin.
    pub slippage_10k_bps: Option<Decimal>,
    pub depth_covers_10k: bool,
}

/// Spread and slippage from the best-first `bids` and `asks`. None when a
/// side is empty or the book is crossed/degenerate.
pub fn liquidity(bids: &[Level], asks: &[Level]) -> Option<Liquidity> {
    let best_bid = bids.first()?.0;
    let best_ask = asks.first()?.0;
    let mid = (best_bid + best_ask) / Decimal::TWO;
    if mid <= Decimal::ZERO || best_ask < best_bid {
        return None;
    }
    let bps = Decimal::from(10_000);
    let spread_bps = round2((best_ask - best_bid) / mid * bps);

    let target = Decimal::from(REFERENCE_NOTIONAL);
    let slippage = match (fill_base(asks, target), fill_base(bids, target)) {
        (Some(buy_base), Some(sell_base)) => {
            // Average fill price is the quote spent or received over base moved.
            let buy_avg = target / buy_base;
            let sell_avg = target / sell_base;
            let buy_bps = ((buy_avg - mid) / mid * bps).abs();
            let sell_bps = ((mid - sell_avg) / mid * bps).abs();
            Some(round2(buy_bps + sell_bps))
        }
        _ => None,
    };
    Some(Liquidity {
        spread_bps,
        depth_covers_10k: slippage.is_some(),
        slippage_10k_bps: slippage,
    })
}

/// Base quantity moved when walking `levels` until `quote` has been spent
/// (or received). None when the levels hold less than `quote`.
fn fill_base(levels: &[Level], quote: Decimal) -> Option<Decimal> {
    let mut remaining = quote;
    let mut base = Decimal::ZERO;
    for &(price, qty) in levels {
        let notional = price * qty;
        if notional >= remaining {
            base += remaining / price;
            return Some(base);
        }
        base += qty;
        remaining -= notional;
    }
    None
}

fn round2(value: Decimal) -> Decimal {
    value.round_dp_with_strategy(2, RoundingStrategy::MidpointAwayFromZero)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal::dec;

    fn lv(price: Decimal, qty: Decimal) -> Level {
        (price, qty)
    }

    #[test]
    fn spread_is_relative_to_mid() {
        let bids = [lv(dec!(99), dec!(1000))];
        let asks = [lv(dec!(101), dec!(1000))];
        let l = liquidity(&bids, &asks).unwrap();
        // 2 / 100 * 10000 = 200
        assert_eq!(l.spread_bps, dec!(200));
        assert!(l.depth_covers_10k);
    }

    #[test]
    fn walks_several_levels_exactly() {
        // mid = 100. Asks: 3000 @ 100 (30 qty), then 7000 @ 101 filling the rest.
        let bids = [lv(dec!(99.9), dec!(50)), lv(dec!(99), dec!(1000))];
        let asks = [lv(dec!(100.1), dec!(20)), lv(dec!(101), dec!(1000))];
        let mid = dec!(100);
        let l = liquidity(&bids, &asks).unwrap();
        assert_eq!(l.spread_bps, dec!(20));

        // Buy: level 1 notional 2002 -> 20 base; remaining 7998 @ 101.
        let buy_base = dec!(20) + dec!(7998) / dec!(101);
        let buy_avg = dec!(10000) / buy_base;
        let buy_bps = (buy_avg - mid) / mid * dec!(10000);
        // Sell: level 1 notional 4995 -> 50 base; remaining 5005 @ 99.
        let sell_base = dec!(50) + dec!(5005) / dec!(99);
        let sell_avg = dec!(10000) / sell_base;
        let sell_bps = (mid - sell_avg) / mid * dec!(10000);
        let expected = (buy_bps + sell_bps).round_dp(2);
        assert_eq!(l.slippage_10k_bps, Some(expected));
        assert!(expected > dec!(100) && expected < dec!(200));
    }

    #[test]
    fn single_level_fill_has_only_half_spread_impact() {
        let bids = [lv(dec!(99), dec!(1000))];
        let asks = [lv(dec!(101), dec!(1000))];
        let l = liquidity(&bids, &asks).unwrap();
        // buy 1% above mid, sell ~1% below mid: 100 + 100 bps.
        assert_eq!(l.slippage_10k_bps, Some(dec!(200)));
    }

    #[test]
    fn thin_book_is_uncovered() {
        let bids = [lv(dec!(99), dec!(1000))];
        let asks = [lv(dec!(101), dec!(50))]; // 5050 USDT only
        let l = liquidity(&bids, &asks).unwrap();
        assert!(!l.depth_covers_10k);
        assert_eq!(l.slippage_10k_bps, None);
        assert_eq!(l.spread_bps, dec!(200));
    }

    #[test]
    fn empty_or_crossed_book_has_no_result() {
        assert!(liquidity(&[], &[lv(dec!(1), dec!(1))]).is_none());
        assert!(liquidity(&[lv(dec!(2), dec!(1))], &[lv(dec!(1), dec!(1))]).is_none());
    }
}
