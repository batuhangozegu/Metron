//! The six hard veto gates (section 4.1). Any veto suppresses the
//! candidate, whatever its score.

use super::{Candidate, Hazard, Veto};

/// Every gate the candidate fails, in gate order. Empty means it may be
/// published if its score clears the threshold.
pub fn evaluate(candidate: &Candidate<'_>, hazards: &[Hazard]) -> Vec<Veto> {
    let _ = (candidate, hazards);
    todo!("LANE B")
}
