//! `mtf_structural_v1`: the four-factor orthogonal scoring model (section 4.3).

use super::{Candidate, CandidateSignal, SignalModel};

pub struct MtfStructuralV1;

impl SignalModel for MtfStructuralV1 {
    fn id(&self) -> &'static str {
        "mtf_structural_v1"
    }

    fn evaluate(&self, candidate: &Candidate<'_>) -> Option<CandidateSignal> {
        let _ = candidate;
        todo!("LANE C")
    }
}

/// Every model the publisher runs.
pub fn registry() -> Vec<Box<dyn SignalModel>> {
    vec![Box::new(MtfStructuralV1)]
}
