use serde::{Deserialize, Serialize};

/// Markdown position in Unicode scalars within the current Worker page.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Position {
    // Accept positions issued before the m1 cursor fields were shortened.
    #[serde(rename = "i", alias = "item")]
    pub item: usize,
    #[serde(rename = "n", alias = "number")]
    pub number: usize,
    #[serde(rename = "o", alias = "offset")]
    pub offset: usize,
}

impl Position {
    pub fn start(number: usize) -> Self {
        Self {
            item: 0,
            number,
            offset: 0,
        }
    }
}

pub(crate) struct Segment {
    pub heading: String,
    pub metadata: String,
    pub body: String,
}

pub(crate) struct Page {
    /// Optional first-page context, omitted if it would prevent pagination.
    pub supplement: String,
    pub heading: String,
    pub segments: Vec<Segment>,
    /// Shown after the last segment in place of a continuation.
    pub closing: String,
    /// One time per segment. Segments that fit on a rendered page are shown in
    /// this order. Empty keeps the segment order.
    pub times: Vec<Option<i64>>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Next {
    Here(Position),
    Worker(Position),
}

#[derive(Debug)]
pub(crate) enum RenderError {
    InvalidPosition,
    Budget { required: usize },
}
