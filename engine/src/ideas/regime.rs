//! Volatility / efficiency regime classification (section 4.2).

use rust_decimal::Decimal;

use super::{Features, Regime};

/// Classify by the ATR% percentile `P`, then by efficiency and trend strength.
pub fn classify(features: &Features) -> Regime {
    let Some(p) = features.atr_percentile else {
        return Regime::Unknown;
    };
    if p > Decimal::from(88) {
        return Regime::ExhaustionPanic;
    }
    if p < Decimal::from(15) {
        return Regime::Compression;
    }
    if p > Decimal::from(80) {
        return Regime::Transitional;
    }
    let (Some(er), Some(adx)) = (features.er14_1d, features.adx_1d) else {
        return Regime::Transitional;
    };
    if er >= Decimal::new(28, 2) {
        Regime::HealthyTrend
    } else if er < Decimal::new(22, 2) && adx < Decimal::from(18) {
        Regime::ChoppyRange
    } else {
        Regime::Transitional
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal::dec;

    fn features(p: Option<Decimal>, er: Option<Decimal>, adx: Option<Decimal>) -> Features {
        Features {
            atr_percentile: p,
            er14_1d: er,
            adx_1d: adx,
            ..Features::default()
        }
    }

    #[test]
    fn percentile_bands() {
        let f = |p| classify(&features(Some(p), Some(dec!(0.5)), Some(dec!(30))));
        assert_eq!(classify(&features(None, None, None)), Regime::Unknown);
        assert_eq!(f(dec!(88.01)), Regime::ExhaustionPanic);
        assert_eq!(f(dec!(88)), Regime::Transitional);
        assert_eq!(f(dec!(80.01)), Regime::Transitional);
        assert_eq!(f(dec!(80)), Regime::HealthyTrend);
        assert_eq!(f(dec!(15)), Regime::HealthyTrend);
        assert_eq!(f(dec!(14.99)), Regime::Compression);
    }

    #[test]
    fn efficiency_boundaries() {
        let f = |er, adx| classify(&features(Some(dec!(50)), Some(er), Some(adx)));
        assert_eq!(f(dec!(0.28), dec!(10)), Regime::HealthyTrend);
        assert_eq!(f(dec!(0.2799), dec!(10)), Regime::Transitional);
        assert_eq!(f(dec!(0.2199), dec!(17.9)), Regime::ChoppyRange);
        assert_eq!(f(dec!(0.2199), dec!(18)), Regime::Transitional);
        assert_eq!(f(dec!(0.22), dec!(10)), Regime::Transitional);
    }

    #[test]
    fn missing_indicators_are_transitional() {
        assert_eq!(
            classify(&features(Some(dec!(50)), None, Some(dec!(10)))),
            Regime::Transitional
        );
        assert_eq!(
            classify(&features(Some(dec!(50)), Some(dec!(0.1)), None)),
            Regime::Transitional
        );
    }
}
