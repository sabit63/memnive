//! Only counters and flags may cross the Hook diagnostics boundary.
use serde::{Deserialize, Serialize};

#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextMetrics {
    pub(crate) host_limit: usize,
    pub(crate) nudge_reserved: usize,
    pub(crate) persona_budget: usize,
    pub(crate) total_units: usize,
    pub(crate) overflowed: bool,
    pub(crate) search_timed_out: bool,
    pub(crate) full: bool,
    pub(crate) skip_reasons: Vec<SkipReason>,
    pub(crate) sections: Sections,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub(crate) struct Sections {
    pub fixed: Fixed,
    pub notes: Notes,
    pub framing: Framing,
    pub earlier: Quotes,
    pub beliefs: Beliefs,
    pub memories: Quotes,
    pub background: Quotes,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub(crate) struct Fixed {
    pub units: usize,
    pub beliefs: usize,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub(crate) struct Notes {
    pub units: usize,
    pub included: usize,
    pub omitted: usize,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub(crate) struct Framing {
    pub units: usize,
}

#[derive(Debug, Default, Serialize, Deserialize)]
pub(crate) struct Quotes {
    pub units: usize,
    pub included: usize,
    pub omitted: usize,
    pub deduped: usize,
    pub excerpted: usize,
}

#[derive(Debug, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Beliefs {
    pub units: usize,
    pub included: usize,
    pub omitted: usize,
    pub evidence_included: usize,
    pub evidence_excerpted: usize,
}

#[derive(Debug, Clone, Copy, Eq, PartialEq, Ord, PartialOrd, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum SkipReason {
    Overflowed,
    EmptyQuery,
    SearchTimedOut,
    SemanticSearchFailed,
    FollowUpEarlierSuppressed,
    NotesUnchanged,
    FollowUpBeliefsSuppressed,
    NoRelevantSearchHits,
    AllQuotesDeduplicated,
    WorkBoundaryOmitted,
}

impl ContextMetrics {
    pub(crate) fn skip(&mut self, reason: SkipReason) {
        if let Err(index) = self.skip_reasons.binary_search(&reason) {
            self.skip_reasons.insert(index, reason);
        }
    }

    pub(crate) fn mark_search_timed_out(&mut self) {
        self.search_timed_out = true;
        self.skip_reasons
            .retain(|reason| *reason != SkipReason::NoRelevantSearchHits);
        self.skip(SkipReason::SearchTimedOut);
    }
}
