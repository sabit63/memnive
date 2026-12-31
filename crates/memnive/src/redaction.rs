// Mask credentials and cards with valid issuer prefixes and Luhn checks first.
// Scan the remaining text by part so adjacent names survive. Paths and named
// values can expose short keys by their nonword segments. Standalone tokens
// need stronger evidence: long hex keys (including prefixed ones) or high
// entropy outside ordinary words. Preserve complete markers on later passes.

use regex::Regex;
use serde::Serialize;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write;
use std::ops::Range;
use std::sync::LazyLock;

/// Describes a secret's position and category in the original text.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct RedactionRange {
    /// Inclusive start offset in UTF-16 code units.
    pub start: usize,
    /// Exclusive end offset in UTF-16 code units.
    pub end: usize,
    /// Category used in the replacement marker.
    #[serde(rename = "type")]
    pub kind: &'static str,
}

/// Contains masked text and metadata about the original secret occurrences.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct RedactionResult {
    /// Text after replacing secrets with fingerprinted markers.
    pub value: String,
    /// Original secret spans ordered by their starting offsets.
    pub ranges: Vec<RedactionRange>,
    /// Number of replaced occurrences in each category.
    pub counts: BTreeMap<&'static str, usize>,
}

struct Match<'a> {
    start: usize,
    end: usize,
    kind: &'static str,
    value: &'a str,
}

// Whitespace recognized by the redaction patterns.
const SPACE: &str = r"\x09-\x0d\x20\u{00a0}\u{1680}\u{2000}-\u{200a}\u{2028}\u{2029}\u{202f}\u{205f}\u{3000}\u{feff}";
const SENSITIVE_KEYS: &[&str] = &[
    "password",
    "passwd",
    "secret",
    "token",
    "apikey",
    "authorization",
    "cookie",
    "privatekey",
    "accesskey",
    "clientsecret",
];
static PEM: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"-----BEGIN (?:[A-Z0-9]+ )*PRIVATE KEY-----[\s\S]*?-----END (?:[A-Z0-9]+ )*PRIVATE KEY-----")
        .expect("the built-in PEM pattern is a valid regex")
});
fn authorization_pattern(scheme: &str) -> Regex {
    Regex::new(&format!(
        r"(?:^|[^A-Za-z0-9_\u{{017f}}\u{{212a}}])((?i:Authorization)[ \t]*:[{SPACE}]*(?i:{scheme})[{SPACE}]+([^{SPACE},;]+))"
    ))
    .expect("the built-in authorization pattern and whitespace class form a valid regex")
}

static BEARER: LazyLock<Regex> = LazyLock::new(|| authorization_pattern("Bearer"));
static BASIC: LazyLock<Regex> = LazyLock::new(|| authorization_pattern("Basic"));
static URL_PASSWORD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"\b[A-Za-z][A-Za-z0-9+.\-]*://[^\s/@?#:"]*:([^\s/@?#"]+)@"#)
        .expect("the built-in URL password pattern is a valid regex")
});
static QUOTED_FIELD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?:\\?"([A-Za-z0-9_.-]+)\\?"[ \t\r\n]*|'([A-Za-z0-9_.-]+)'[ \t]*|\b([A-Za-z0-9_.-]+)[ \t]*)(?:=>|[:=])"#)
        .expect("the built-in field pattern is a valid regex")
});
// Treat word-internal apostrophes and doubled single quotes as part of a literal.
static QUOTED_VALUE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"^(?:"((?:\\[^\r\n]|[^"\\\r\n])*)"|'((?:''|\\[^\r\n]|[^'\\\r\n]|'[\p{L}\p{N}])*)'(?:$|[^\p{L}\p{N}]))"#)
        .expect("the built-in quoted field value pattern is a valid regex")
});
// Inside escaped JSON, a literal backslash becomes four backslashes, and a
// literal quote becomes three backslashes and a quote. Both belong to the value.
static ESCAPED_QUOTED_VALUE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"^\\"((?:[^"\\\r\n]|\\{4}|\\{3}"|\\{1,2}[^"\\\r\n])*)\\""#)
        .expect("the built-in escaped field value pattern is a valid regex")
});
// Japanese prose may follow the closing quote directly: `password='x'を設定した`.
// Used only when the value above finds no closing quote, so `'a'秘密'b'` stays whole.
static QUOTED_PROSE_VALUE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"^'((?:''|\\[^\r\n]|[^'\\\r\n]|'[[\p{L}--\p{Han}--\p{Hiragana}--\p{Katakana}]\p{N}])*)'[\p{Han}\p{Hiragana}\p{Katakana}]"#)
        .expect("the built-in quoted prose value pattern is a valid regex")
});
static BARE_FIELD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?m)^[ \t]*(?:(?:export[ \t]+)?([A-Za-z_][A-Za-z0-9_]*)=|([A-Za-z0-9_.-]+):[ \t]+)([^\s"']\S*)(?:[ \t]+#[^\r\n]*)?[ \t]*\r?$"#)
        .expect("the built-in single-line assignment pattern is a valid regex")
});
static API: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(
        r"(?:^|[^A-Za-z0-9_])((?:sk-|glpat-|ghp_|github_pat_|xox[bpar]-)[^{SPACE},;]{{13,}})"
    ))
    .expect("the built-in API token pattern and whitespace class form a valid regex")
});
static AWS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?:^|[^A-Za-z0-9_])((?:AKIA|ASIA)[A-Z0-9]{16})(?:$|[^A-Za-z0-9_])")
        .expect("the built-in AWS access key pattern is a valid regex")
});
static CARD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"[0-9]{4}(?:[ -][0-9]{4}){3}|[0-9]{4}[ -][0-9]{6}[ -][0-9]{5}|[0-9]{15,16}")
        .expect("the built-in card candidate pattern is a valid regex")
});
// A label or path gives enough context to catch short, 16-character access keys.
const MIN_CONTEXT_LENGTH: usize = 16;
// Without context, require 32 characters (128 bits in hex) to avoid ordinary names.
const MIN_ENTROPY_LENGTH: usize = 32;
const MAX_ENTROPY_LENGTH: usize = 4096;
static TOKEN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(&format!(r"[A-Za-z0-9+/=_.-]{{{MIN_CONTEXT_LENGTH},}}"))
        .expect("the built-in high-entropy candidate pattern is a valid regex")
});
static MARKER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\[REDACTED:(?:pem_private_key|bearer_token|basic_auth|url_password|api_token|aws_access_key|card_number|high_entropy|structured):(?:[0-9a-f]{64}|[0-9a-f]{32})\]")
        .expect("the built-in redaction marker pattern is a valid regex")
});
// These identifiers are public only as complete tokens.
static PUBLIC_IDENTIFIER: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"directory-[0-9a-f]{40}|[mcte]_[0-9A-Fa-f]{32}(?:_[0-9]+)?|[0-9A-Fa-f]{8}(?:-[0-9A-Fa-f]{4}){3}-[0-9A-Fa-f]{12}")
        .expect("the built-in public identifier pattern is a valid regex")
});

/// Replaces detected secrets while preserving complete redaction markers.
/// HMAC is supplied by the host; Core never reads credentials or performs I/O.
///
/// # Panics
/// Panics only if a built-in pattern breaks its capture invariants, which is a bug.
pub fn redact_text(value: &str, hmac: impl Fn(&[u8]) -> [u8; 32]) -> RedactionResult {
    apply(value, secret_matches(value).into_values().collect(), hmac)
}

pub(crate) fn contains_secret(value: &str) -> bool {
    !secret_matches(value).is_empty()
}

fn secret_matches(value: &str) -> BTreeMap<usize, Match<'_>> {
    let mut matches = BTreeMap::new();
    let protected = MARKER
        .find_iter(value)
        .map(|m| (m.start(), m.end()))
        .collect::<Vec<_>>();
    add_field_matches(&mut matches, value, &protected);
    for (pattern, kind, whole_index, matched_index) in [
        (&*PEM, "pem_private_key", 0, 0),
        (&*URL_PASSWORD, "url_password", 0, 1),
        (&*BEARER, "bearer_token", 1, 2),
        (&*BASIC, "basic_auth", 1, 2),
        (&*API, "api_token", 1, 1),
        (&*AWS, "aws_access_key", 1, 1),
    ] {
        let mut cursor = 0;
        while let Some(captures) = pattern.captures_at(value, cursor) {
            let whole = captures
                .get(whole_index)
                .expect("each built-in pattern requires its whole-match capture");
            let matched = captures
                .get(matched_index)
                .expect("each built-in pattern requires its secret capture");
            // Leave the suffix boundary for the next match (Rust has no lookaround).
            cursor = whole.end();
            add_match(
                &mut matches,
                value,
                matched.start(),
                matched.end(),
                kind,
                &protected,
            );
        }
    }
    add_card_matches(&mut matches, value, &protected);
    // Explicit secrets and complete public identifiers are excluded from entropy scanning.
    let bytes = value.as_bytes();
    let mut skipped: Vec<Range<usize>> = matches.values().map(|m| m.start..m.end).collect();
    skipped.extend(
        PUBLIC_IDENTIFIER
            .find_iter(value)
            .filter(|id| {
                !(bytes[..id.start()].last().is_some_and(is_identifier_byte)
                    || bytes.get(id.end()).is_some_and(is_identifier_byte))
            })
            .map(|id| id.range()),
    );
    skipped.sort_by_key(|range| range.start);
    let mut start = 0;
    for range in skipped {
        if range.start > start {
            add_entropy_matches(&mut matches, value, start..range.start, &protected);
        }
        start = start.max(range.end);
    }
    add_entropy_matches(&mut matches, value, start..value.len(), &protected);
    matches
}

fn is_identifier_byte(byte: &u8) -> bool {
    byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-')
}

fn add_card_matches<'a>(
    matches: &mut BTreeMap<usize, Match<'a>>,
    value: &'a str,
    protected: &[(usize, usize)],
) {
    let bytes = value.as_bytes();
    let mut cursor = 0;
    while let Some(card) = CARD.find_at(value, cursor) {
        let before = &bytes[..card.start()];
        let standalone = !before.last().is_some_and(u8::is_ascii_alphanumeric)
            && !bytes.get(card.end()).is_some_and(u8::is_ascii_alphanumeric)
            && !matches!(before, [.., b'0'..=b'9', b'.']);
        if standalone && is_card_number(card.as_str()) {
            add_match(
                matches,
                value,
                card.start(),
                card.end(),
                "card_number",
                protected,
            );
            cursor = card.end();
        } else {
            // Another number, such as a year, may come directly before the card.
            let digits = bytes[card.start()..]
                .iter()
                .take_while(|byte| byte.is_ascii_digit());
            cursor = card.start() + digits.count();
        }
    }
}

fn is_card_number(candidate: &str) -> bool {
    let digits = candidate
        .bytes()
        .filter(u8::is_ascii_digit)
        .map(|b| u32::from(b - b'0'));
    let prefix = digits.clone().take(4).fold(0, |n, digit| n * 10 + digit);
    let known_issuer = match digits.clone().count() {
        15 => matches!(prefix / 100, 34 | 37),
        16 => {
            matches!(prefix, 4000..=4999 | 5100..=5599 | 2221..=2720 | 6011 | 6500..=6599 | 3528..=3589)
        }
        _ => false,
    };
    known_issuer && passes_luhn(digits.rev())
}

fn passes_luhn(reversed_digits: impl Iterator<Item = u32>) -> bool {
    let sum: u32 = reversed_digits
        .enumerate()
        .map(|(index, digit)| {
            if index % 2 == 0 {
                digit
            } else {
                let doubled = digit * 2;
                doubled / 10 + doubled % 10
            }
        })
        .sum();
    sum.is_multiple_of(10)
}

#[derive(Clone, Copy)]
enum Context {
    Standalone,
    Named,
    Path,
}

// Check dotted parts separately so neighbors cannot hide a key or erase a path.
// '=' labels the value after it unless no letter or digit follows, as in base64
// padding. Split '/' only in likely paths, since base64 contains it too.
fn add_entropy_matches<'a>(
    matches: &mut BTreeMap<usize, Match<'a>>,
    value: &'a str,
    scan: Range<usize>,
    protected: &[(usize, usize)],
) {
    for token in TOKEN.find_iter(&value[scan.clone()]) {
        let text = token.as_str();
        let separators = text
            .trim_end_matches(|c: char| !c.is_ascii_alphanumeric())
            .match_indices('=')
            .map(|(i, _)| i);
        let mut offset = 0;
        for end in separators.chain(std::iter::once(text.len())) {
            let start = scan.start + token.start() + offset;
            let piece = &text[offset..end];
            check_piece(matches, value, start, piece, offset != 0, protected);
            offset = end + 1;
        }
    }
}

fn check_piece<'a>(
    matches: &mut BTreeMap<usize, Match<'a>>,
    value: &'a str,
    mut start: usize,
    piece: &str,
    named: bool,
    protected: &[(usize, usize)],
) {
    let path = resembles_path(piece);
    let context = if path {
        Context::Path
    } else if named {
        Context::Named
    } else {
        Context::Standalone
    };
    for part in piece.split(|c| c == '.' || (path && c == '/')) {
        // Tokens are ASCII. Split first so a key can cross a chunk boundary.
        for offset in (0..part.len()).step_by(MAX_ENTROPY_LENGTH) {
            let end = (offset + MAX_ENTROPY_LENGTH).min(part.len());
            if is_secret(&part[offset..end], context) {
                add_match(
                    matches,
                    value,
                    start + offset,
                    start + end,
                    "high_entropy",
                    protected,
                );
            }
        }
        start += part.len() + 1;
    }
}

// Ordinary filenames can contain up to 255 bytes, including separators.
const MAX_WORDLIKE_COMPONENT_LENGTH: usize = 255;
// Timestamps and unsigned 64-bit IDs fit in 20 decimal digits.
const MAX_NUMERIC_WORD_LENGTH: usize = 20;
// Cargo registry paths commonly include a 64-bit hash printed as 16 hex digits.
const PATH_HASH_LENGTH: usize = 16;

fn is_context_word(segment: &str) -> bool {
    is_word_segment(segment)
        || (segment.len() <= MAX_NUMERIC_WORD_LENGTH && segment.bytes().all(|b| b.is_ascii_digit()))
        || segment.bytes().all(|b| b.is_ascii_lowercase())
}

// Base64 often yields parts such as `VaeKfnuqwy`, which pass as camel case.
fn is_plain_word(segment: &str) -> bool {
    !segment
        .bytes()
        .skip(1)
        .any(|byte| byte.is_ascii_uppercase())
}

fn resembles_path(text: &str) -> bool {
    if !text.contains('/') {
        return false;
    }
    let mut names = 0;
    let mut others = 0;
    for component in text.split('/').filter(|s| !s.is_empty()) {
        let mut words = component.split('.').flat_map(word_segments);
        if !words.clone().all(is_context_word) {
            others += 1;
        } else if (3..=MAX_WORDLIKE_COMPONENT_LENGTH).contains(&component.len())
            && words.all(is_plain_word)
        {
            names += 1;
        }
    }
    // Require two names and a strict majority to avoid splitting base64 by chance.
    names >= 2 && names > others
}

fn is_secret(chunk: &str, context: Context) -> bool {
    match context {
        Context::Standalone => is_entropy_secret(chunk),
        // A long key can split into parts that each look like a word.
        Context::Named => unusual_length(chunk) >= MIN_CONTEXT_LENGTH || is_entropy_secret(chunk),
        Context::Path => unusual_length(chunk) >= MIN_CONTEXT_LENGTH && !has_only_path_hash(chunk),
    }
}

fn unusual_segments(chunk: &str) -> impl Iterator<Item = &str> {
    word_segments(chunk).filter(|segment| !is_context_word(segment))
}

fn unusual_length(chunk: &str) -> usize {
    unusual_segments(chunk).map(str::len).sum()
}

fn has_only_path_hash(chunk: &str) -> bool {
    let mut segments = unusual_segments(chunk);
    segments.next().is_some_and(|segment| {
        segment.len() == PATH_HASH_LENGTH
            && segment
                .bytes()
                .all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
    }) && segments.next().is_none()
}

fn is_entropy_secret(candidate: &str) -> bool {
    candidate.len() >= MIN_ENTROPY_LENGTH
        && (candidate.bytes().all(|byte| byte.is_ascii_hexdigit())
            || word_segments(candidate).any(has_hex_suffix)
            || (!is_wordlike(candidate) && entropy(candidate) >= 4.0))
}

// A prefix such as SK can hide a hex key below the entropy threshold.
// Requiring a letter and a digit leaves long signed decimals alone.
fn has_hex_suffix(segment: &str) -> bool {
    let prefix = segment.trim_end_matches(|c: char| c.is_ascii_hexdigit());
    let suffix = &segment[prefix.len()..];
    suffix.len() >= MIN_ENTROPY_LENGTH
        && suffix.bytes().any(|byte| byte.is_ascii_digit())
        && suffix.bytes().any(|byte| byte.is_ascii_alphabetic())
}

fn word_segments(value: &str) -> impl Iterator<Item = &str> + Clone {
    value
        .split(['/', '_', '-', '=', '+'])
        .filter(|part| !part.is_empty())
}

fn is_wordlike(candidate: &str) -> bool {
    if candidate
        .split('/')
        .any(|component| component.len() > MAX_WORDLIKE_COMPONENT_LENGTH)
    {
        return false;
    }
    let mut words = word_segments(candidate);
    let Some(first) = words.next() else {
        return false;
    };
    (words.clone().next().is_some() || first.bytes().any(|byte| byte.is_ascii_uppercase()))
        && is_word_segment(first)
        && words.all(is_word_segment)
}

fn is_word_segment(segment: &str) -> bool {
    let letters = segment.trim_end_matches(|c: char| c.is_ascii_digit());
    if letters.is_empty() {
        return segment.len() <= 6;
    }
    if segment.len() - letters.len() > 4 || !letters.bytes().all(|byte| byte.is_ascii_alphabetic())
    {
        return false;
    }

    let bytes = letters.as_bytes();
    let mut start = 0;
    let mut humps = 0;
    let mut short_humps = 0;
    for end in 1..=bytes.len() {
        // Split before a capital after lowercase, or before the last capital in an acronym.
        let boundary = end == bytes.len()
            || (bytes[end].is_ascii_uppercase()
                && (bytes[end - 1].is_ascii_lowercase()
                    || bytes.get(end + 1).is_some_and(u8::is_ascii_lowercase)));
        if !boundary {
            continue;
        }
        let hump = &bytes[start..end];
        if hump.len() > 20
            || (hump.len() >= 5 && !hump.iter().any(|byte| b"aeiouyAEIOUY".contains(byte)))
        {
            return false;
        }
        humps += 1;
        short_humps += usize::from(hump.len() <= 2);
        start = end;
    }
    // Random mixed-case letters typically break into many short humps.
    humps == 1 || (letters.len() >= 4 * humps && short_humps <= 2)
}

fn sensitive_key(key: &str) -> bool {
    // A qualified key can end in a sensitive name assembled from several words.
    let bytes = key.as_bytes();
    let mut suffix = String::new();
    for (i, &byte) in bytes.iter().enumerate().rev() {
        if matches!(byte, b'-' | b'_' | b'.') {
            continue;
        }
        suffix.insert(0, char::from(byte));
        if SENSITIVE_KEYS.iter().all(|key| key.len() < suffix.len()) {
            break;
        }
        let starts_word = i == 0
            || matches!(bytes[i - 1], b'-' | b'_' | b'.')
            || (byte.is_ascii_uppercase()
                && (bytes[i - 1].is_ascii_lowercase()
                    || bytes[i - 1].is_ascii_digit()
                    || bytes.get(i + 1).is_some_and(u8::is_ascii_lowercase)));
        if starts_word
            && SENSITIVE_KEYS
                .iter()
                .any(|key| key.eq_ignore_ascii_case(&suffix))
        {
            return true;
        }
    }
    false
}

fn add_field_matches<'a>(
    matches: &mut BTreeMap<usize, Match<'a>>,
    value: &'a str,
    protected: &[(usize, usize)],
) {
    for field in QUOTED_FIELD.captures_iter(value) {
        let name = field
            .iter()
            .skip(1)
            .flatten()
            .next()
            .expect("field name matched");
        if !sensitive_key(name.as_str()) {
            continue;
        }
        let assignment = field.get(0).expect("field matched");
        let rest = &value[assignment.end()..];
        let rest = if field.get(1).is_some() && assignment.as_str().ends_with(':') {
            rest.trim_start_matches([' ', '\t', '\r', '\n'])
        } else {
            rest.trim_start_matches([' ', '\t'])
        };
        let start = value.len() - rest.len();
        let Some(quoted) = QUOTED_VALUE
            .captures(rest)
            .or_else(|| ESCAPED_QUOTED_VALUE.captures(rest))
            .or_else(|| QUOTED_PROSE_VALUE.captures(rest))
        else {
            continue;
        };
        let secret = quoted
            .get(1)
            .or_else(|| quoted.get(2))
            .expect("quoted value matched");
        if !secret.is_empty() {
            add_match(
                matches,
                value,
                start + secret.start(),
                start + secret.end(),
                "structured",
                protected,
            );
        }
    }
    for field in BARE_FIELD.captures_iter(value) {
        let name = field
            .get(1)
            .or_else(|| field.get(2))
            .expect("field name matched");
        let secret = field.get(3).expect("bare value matched");
        // A trailing shell terminator belongs to the assignment, not the value.
        let word = if field.get(1).is_some() {
            secret.as_str().strip_suffix(';').unwrap_or(secret.as_str())
        } else {
            secret.as_str()
        };
        if !word.is_empty()
            && sensitive_key(name.as_str())
            && !(field.get(1).is_some() && word.starts_with(['=', '>']))
            && !word.ends_with([',', ';'])
        {
            add_match(
                matches,
                value,
                secret.start(),
                secret.start() + word.len(),
                "structured",
                protected,
            );
        }
    }
}

fn add_match<'a>(
    matches: &mut BTreeMap<usize, Match<'a>>,
    value: &'a str,
    start: usize,
    end: usize,
    kind: &'static str,
    protected: &[(usize, usize)],
) {
    let preceding_markers = protected.partition_point(|&(marker_start, _)| marker_start <= start);
    let within_marker = preceding_markers > 0 && end <= protected[preceding_markers - 1].1;
    if within_marker {
        return;
    }

    // A signature such as sk- runs up to whitespace in ordinary prose. Inside
    // a quoted field or URL, its surrounding syntax supplies the end boundary.
    if matches!(kind, "api_token" | "bearer_token" | "basic_auth")
        && let Some((_, field)) = matches.range(..=start).next_back()
        && start < field.end
        && match field.kind {
            "structured" => {
                let suffix = &value[field.end..];
                suffix.starts_with(['"', '\'']) || suffix.starts_with(r#"\""#)
            }
            "url_password" => value[field.end..].starts_with('@'),
            _ => false,
        }
    {
        return;
    }

    let mut start = start;
    let mut end = end;
    while let Some((&key, previous)) = matches.range(..end).next_back() {
        if previous.end <= start {
            break;
        }
        if previous.start <= start && previous.end >= end {
            return;
        }

        // Keep every byte covered by overlapping explicit rules.
        start = start.min(previous.start);
        end = end.max(previous.end);
        matches.remove(&key);
    }
    matches.insert(
        start,
        Match {
            start,
            end,
            kind,
            value: &value[start..end],
        },
    );
}

fn entropy(value: &str) -> f64 {
    let mut counts = HashMap::<u8, usize>::new();
    for byte in value.bytes() {
        *counts.entry(byte).or_default() += 1;
    }
    // Sum in first-occurrence order so rounding at the 4.0 threshold is deterministic.
    let mut seen = HashSet::new();
    value
        .bytes()
        .filter(|byte| seen.insert(*byte))
        .map(|byte| {
            let probability = counts[&byte] as f64 / value.len() as f64;
            -probability * probability.log2()
        })
        .sum()
}

fn apply(
    value: &str,
    matches: Vec<Match<'_>>,
    hmac: impl Fn(&[u8]) -> [u8; 32],
) -> RedactionResult {
    let digests: Vec<String> = matches
        .iter()
        .map(|matched| {
            // This string-only array has the same UTF-8 representation as canonicalPayloadBytes.
            let bytes =
                serde_json::to_vec(&["memnive-redaction", "v1", matched.kind, matched.value])
                    .expect("serializing an array of strings into a Vec cannot fail");
            hex(&hmac(&bytes))
        })
        .collect();
    let mut by_prefix = HashMap::<&str, HashSet<&str>>::new();
    for digest in &digests {
        by_prefix.entry(&digest[..32]).or_default().insert(digest);
    }
    let mut output = String::with_capacity(value.len());
    let mut counts = BTreeMap::new();
    let mut ranges = Vec::with_capacity(matches.len());
    let mut byte_offset = 0;
    let mut utf16_offset = 0;
    for (matched, digest) in matches.into_iter().zip(&digests) {
        let fingerprint = if by_prefix[&digest[..32]].len() > 1 {
            digest
        } else {
            &digest[..32]
        };
        let gap = &value[byte_offset..matched.start];
        output.push_str(gap);
        write!(output, "[REDACTED:{}:{fingerprint}]", matched.kind)
            .expect("writing into a String cannot fail");

        let start = utf16_offset + gap.encode_utf16().count();
        let end = start + matched.value.encode_utf16().count();
        ranges.push(RedactionRange {
            start,
            end,
            kind: matched.kind,
        });
        *counts.entry(matched.kind).or_default() += 1;
        byte_offset = matched.end;
        utf16_offset = end;
    }
    output.push_str(&value[byte_offset..]);
    RedactionResult {
        value: output,
        ranges,
        counts,
    }
}

fn hex(bytes: &[u8]) -> String {
    let mut output = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(&mut output, "{byte:02x}").expect("writing into a String cannot fail");
    }
    output
}

#[cfg(test)]
#[path = "redaction_tests.rs"]
mod redaction_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeated_redaction_preserves_complete_markers_and_scans_surrounding_secrets() {
        let markers = [
            "pem_private_key",
            "bearer_token",
            "basic_auth",
            "url_password",
            "api_token",
            "aws_access_key",
            "card_number",
            "high_entropy",
            "structured",
        ]
        .into_iter()
        .flat_map(|kind| [32, 64].map(|length| format!("[REDACTED:{kind}:{}]", "a".repeat(length))))
        .collect::<Vec<_>>();
        let text = format!("{} ghp_synthetic12345678901234567890", markers.join(" "));
        let first = redact_text(&text, |_| [7; 32]);
        assert!(!first.value.contains("ghp_synthetic"));
        for marker in &markers {
            assert!(first.value.contains(marker));
        }
        let second = redact_text(&first.value, |_| {
            panic!("a marker must not be hashed again")
        });
        assert_eq!(second.value, first.value);
        assert!(second.ranges.is_empty());
        assert!(second.counts.is_empty());
        for mixed in [
            format!("token={}suffix", markers[0]),
            format!(r#"{{"token":"{} new secret"}}"#, markers[0]),
        ] {
            let masked = redact_text(&mixed, |_| [8; 32]);
            assert_eq!(masked.counts["structured"], 1);
            assert!(!masked.value.contains("suffix"));
            assert!(!masked.value.contains("new secret"));
        }
        let extended = format!("Authorization: Bearer {}unmasked-suffix", markers[0]);
        let masked = redact_text(&extended, |_| [8; 32]);
        assert!(!masked.value.contains("unmasked-suffix"));
        assert_eq!(masked.counts["bearer_token"], 1);
        let malformed = format!("[REDACTED:unknown:{}]", "a".repeat(32));
        assert_ne!(redact_text(&malformed, |_| [9; 32]).value, malformed);
    }

    #[test]
    fn masks_assignment_values_and_preserves_their_syntax() {
        let marker = format!("[REDACTED:structured:{}]", "08".repeat(16));
        for (prefix, secret, suffix) in [
            ("DB_PASSWORD=", "hunter2", ""),
            ("DB_PASSWORD=", r#"abc"xyz"#, ""),
            ("password: ", "val'123", ""),
            ("TOKEN=", "ab`cd", ""),
            ("password: ", "`abc`", ""),
            ("DB_PASSWORD=", "some$thing", ""),
            ("export API_KEY=", "abc123", ""),
            ("TOKEN=", "s,3;m&4", ""),
            ("token=", "hello", ""),
            ("TOKEN=", "abc123", " # dev"),
            ("  TOKEN=", "abc123", " # dev"),
            ("  export TOKEN=", "abc123", " # dev"),
            ("TOKEN=", "abc123", "; # dev"),
            ("export TOKEN=", "abc#123", "\t# dev\r\nnext: public"),
            ("api-key: ", "tiny.a:b", ""),
            ("password: ", "hunter2", ""),
            ("password: ", "str", ""),
            ("\n  password: ", "hunter2", "\r\nnext: public"),
            ("_authToken=", "x", ""),
            ("{\"accessToken\":\n  \"", "x", "\"}"),
            ("{\"accessToken\"\r\n:\r\n  \"", "x", "\"}"),
            ("\"password\":\n\"", "unrelated text", "\""),
            (r#""accessToken": ""#, "x", r#"""#),
            ("refreshToken: '", "y", "'"),
            ("password='", "hunter2", "'を設定した"),
            ("PASSWORD='", "one'秘密'two", "'"),
            ("Code: consume(password => '", "it's private", "')"),
            ("secret: '", "can''t print", "'"),
            ("apiSecret='", "z", "'"),
            ("export CLIENT_SECRET='", "short secret", "'"),
            (r#"{"nested": {"private.key": ""#, r#"abc\" def"#, r#""}}"#),
        ] {
            let text = format!("{prefix}{secret}{suffix}");
            assert!(super::contains_secret(&text), "{text}");
            let result = redact_text(&text, |_| [8; 32]);
            assert_eq!(result.value, format!("{prefix}{marker}{suffix}"), "{text}");
            assert_eq!(result.counts["structured"], 1);
            assert!(
                redact_text(&result.value, |_| panic!(
                    "marker rehashed in {}",
                    result.value
                ))
                .ranges
                .is_empty()
            );
        }
    }

    #[test]
    fn preserves_code_operators_declarations_and_prose() {
        for text in [
            "struct Login {\n    token: Option<String>,\n}",
            "interface X { password: string; }",
            "interface X {\n  password: string;\n}",
            "  password: process.env.DB_PASSWORD,",
            "\tToken: os.Getenv(\"TOKEN\"),",
            "OpenAI(api_key=api_key)",
            "login(user, password=password)",
            "export GITHUB_TOKEN=$(gh auth token)",
            "Example: DB_PASSWORD=hunter2",
            "Use `DB_PASSWORD=hunter2` here",
            "https://example.org/?token=hello&topic=example",
            "if token == expected",
            r#"secret := os.Getenv("SECRET")"#,
            "fn login(password: &str) -> bool",
            "struct Config { token: String, secret: Option<String> }",
            "const token = await getToken(user);",
            "self.password = password",
            "The secret: we ship on Friday.",
            "password==expected",
            "password!=expected",
            "password<=expected",
            "password>=expected",
            "password=>unquoted",
            "password:=unquoted",
            "password= unquoted",
            "password =unquoted",
            "password:\nnext line",
        ] {
            assert_eq!(
                redact_text(text, |_| panic!("unexpected redaction in {text}")).value,
                text
            );
        }
    }

    #[test]
    fn only_shell_variable_names_start_unquoted_env_assignments() {
        for source in [
            "self.password=password",
            "api-key=example",
            "1_PASSWORD=example",
        ] {
            assert_eq!(
                redact_text(source, |_| panic!("unexpected redaction in {source}")).value,
                source
            );
        }

        let marker = format!("[REDACTED:structured:{}]", "08".repeat(16));
        for (prefix, suffix) in [
            ("DB_PASSWORD=", ""),
            ("_DB2_PASSWORD=", ""),
            ("  DB_PASSWORD=", ""),
            ("\texport API_KEY=", ""),
            (r#"self.password=""#, r#"""#),
            ("db.password: ", ""),
        ] {
            let input = format!("{prefix}example{suffix}");
            assert_eq!(
                redact_text(&input, |_| [8; 32]).value,
                format!("{prefix}{marker}{suffix}")
            );
        }
    }

    #[test]
    fn masks_quoted_assignments_indented_yaml_and_urls_with_empty_usernames() {
        for (prefix, suffix, kind) in [
            (r#"password => ""#, r#"""#, "structured"),
            ("password = '", "'", "structured"),
            ("{'password': '", "'}", "structured"),
            ("['password' => \"", "\"]", "structured"),
            ("[password => \"", "\"]", "structured"),
            ("'password' => '", "'", "structured"),
            (r#"{"password": ""#, r#""}"#, "structured"),
            ("redis://:", "@host", "url_password"),
        ] {
            let input = format!("{prefix}hunter2{suffix}");
            let masked = redact_text(&input, |_| [8; 32]);
            let expected = format!("{prefix}[REDACTED:{kind}:{}]{suffix}", "08".repeat(16));
            assert_eq!(masked.value, expected, "{input}");
            assert_eq!(masked.counts[kind], 1);
            assert!(
                redact_text(&masked.value, |_| panic!("marker rehashed"))
                    .ranges
                    .is_empty()
            );
        }
    }

    #[test]
    fn keeps_prose_and_requires_quotes_to_close_on_the_same_line() {
        for input in [
            "password: two secret words # comment",
            "password: 'unterminated",
            "DB_PASSWORD=\"unterminated",
            "password: it's a normal sentence.",
            "password: # comment\nnext: public",
            "apiSecret = 'unfinished\nIt's sunny today.'",
            "apiSecret = 'open but it's unfinished",
            "token = \"unfinished\r\n\"later text\"",
            "token = \"\\\nnot a continuation\"",
        ] {
            assert_eq!(
                redact_text(input, |_| panic!("unexpected redaction in {input}")).value,
                input
            );
        }
        let input = "'token': 'abc'\nIt's a public note with \"quotes\".";
        let result = redact_text(input, |_| [8; 32]);
        let marker = format!("[REDACTED:structured:{}]", "08".repeat(16));
        assert_eq!(
            result.value,
            format!("'token': '{marker}'\nIt's a public note with \"quotes\".")
        );
    }

    #[test]
    fn masks_basic_credentials_url_passwords_and_temporary_aws_keys() {
        let text = "🙂 Authorization: Basic YTpi\npostgres://user:p%40ss:word@host:5432/db ASIAABCDEFGHIJKLMNOP";
        let result = redact_text(text, |_| [8; 32]);
        let fingerprint = "08".repeat(16);
        assert_eq!(
            result.value,
            format!(
                "🙂 Authorization: Basic [REDACTED:basic_auth:{fingerprint}]\npostgres://user:[REDACTED:url_password:{fingerprint}]@host:5432/db [REDACTED:aws_access_key:{fingerprint}]"
            )
        );
        assert!(
            redact_text(&result.value, |_| panic!(
                "marker rehashed in {}",
                result.value
            ))
            .ranges
            .is_empty()
        );
    }

    #[test]
    fn overlapping_rules_mask_the_complete_secret_and_keep_its_delimiters() {
        let pem = "-----BEGIN PRIVATE KEY-----\nline one\nline two\n-----END PRIVATE KEY-----";
        for (prefix, value, suffix, kind) in [
            ("private_key=", pem, " afterwards", "pem_private_key"),
            ("private_key=\"", pem, "\"", "pem_private_key"),
            (
                "postgres://user:",
                "sk-abcdefghijklmnop",
                "@host/db",
                "url_password",
            ),
            (
                r#"{"token":""#,
                "ghp_abcdefghijklmnop",
                r#""}"#,
                "structured",
            ),
            (
                "secret=\"",
                "prefix Authorization: Basic eDp5 suffix",
                "\"",
                "structured",
            ),
        ] {
            let input = format!("{prefix}{value}{suffix}");
            let masked = redact_text(&input, |_| [8; 32]);
            let expected = format!("{prefix}[REDACTED:{kind}:{}]{suffix}", "08".repeat(16));
            assert_eq!(masked.value, expected, "{prefix}");
            assert!(
                redact_text(&masked.value, |_| panic!("marker rehashed"))
                    .ranges
                    .is_empty()
            );
        }
    }

    #[test]
    fn pem_private_key_headers_with_short_body_lines_are_fully_redacted() {
        for header in [
            "ENCRYPTED PRIVATE KEY",
            "DSA PRIVATE KEY",
            "RSA PRIVATE KEY",
            "PRIVATE KEY",
        ] {
            let input = format!("-----BEGIN {header}-----\nshort1\nshort2\n-----END {header}-----");
            let masked = redact_text(&input, |_| [8; 32]);
            assert_eq!(
                masked.value,
                format!("[REDACTED:pem_private_key:{}]", "08".repeat(16)),
                "{header}"
            );
            assert_eq!(masked.counts["pem_private_key"], 1, "{header}");
        }
    }

    #[test]
    fn ordinary_words_and_urls_remain_visible() {
        for text in [
            "あpassword=\"ordinary\"",
            "notpassword=\"ordinary\"",
            "message=the_password label: token status=secret",
            "notpassword=hello token_count: two private_keyboard=us",
            r#"{"text":"token", "description":"a password is required"}"#,
            "https://example.org:8080/folder/name:port@somewhere",
            "https://reader@example.org/search?topic=password",
            "ASIA123 ASIAABCDEFGHIJKLMNOPX",
        ] {
            assert_eq!(
                redact_text(text, |_| panic!("unexpected redaction in {text}")).value,
                text
            );
        }
    }
}
