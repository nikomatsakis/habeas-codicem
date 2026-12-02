//! Outline selector syntax: `/`-separated `kind[name]` or `kind@hash` segments.

use std::fmt;

// {impl}`requirements.sdk.outlines.HASH_DIGITS`
/// Number of identity-hash hex digits in an anonymous segment.
pub const HASH_DIGITS: usize = 12;

// {impl}`requirements.sdk.outlines.selector_syntax.encoding`
/// Percent-encodes `%`, `[`, `]`, `/`, `#`, `@`, and whitespace as UTF-8 bytes.
// {cite}`habeas:util`
pub(crate) fn encode_name(name: &str) -> String {
    let mut encoded = String::with_capacity(name.len());
    for character in name.chars() {
        if matches!(character, '%' | '[' | ']' | '/' | '#' | '@') || character.is_whitespace() {
            let mut buffer = [0; 4];
            for byte in character.encode_utf8(&mut buffer).bytes() {
                encoded.push_str(&format!("%{byte:02X}"));
            }
        } else {
            encoded.push(character);
        }
    }
    encoded
}

/// Reverses [`encode_name`], rejecting malformed escapes and unescaped
/// delimiters.
pub(crate) fn decode_name(encoded: &str) -> Result<String, SelectorError> {
    let bytes = encoded.as_bytes();
    let mut decoded = Vec::with_capacity(bytes.len());
    let mut position = 0;
    while position < bytes.len() {
        match bytes[position] {
            b'%' => {
                let hex = encoded
                    .get(position + 1..position + 3)
                    .and_then(|hex| u8::from_str_radix(hex, 16).ok())
                    .ok_or_else(|| SelectorError::new(encoded, "malformed percent escape"))?;
                decoded.push(hex);
                position += 3;
            }
            b'[' | b']' | b'/' | b'#' | b'@' => {
                return Err(SelectorError::new(
                    encoded,
                    "delimiter characters in names must be percent-encoded",
                ));
            }
            byte => {
                decoded.push(byte);
                position += 1;
            }
        }
    }
    if encoded.chars().any(char::is_whitespace) {
        return Err(SelectorError::new(
            encoded,
            "whitespace in names must be percent-encoded",
        ));
    }
    String::from_utf8(decoded)
        .map_err(|_| SelectorError::new(encoded, "percent escapes are not UTF-8"))
}

// {impl}`requirements.sdk.outlines.Label`
/// A segment's label: a name, made of `/`-joined parts, or an identity hash.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Label {
    Named(Vec<String>),
    Hash(String),
}

// {impl}`requirements.sdk.outlines.Segment`
// {impl}`requirements.sdk.public_api`
/// One parsed selector segment.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct Segment {
    pub kind: String,
    pub label: Label,
    pub ordinal: Option<usize>,
}

// {impl}`requirements.sdk.outlines.Segment`
// {impl}`requirements.sdk.public_api`
impl Segment {
    pub fn new(kind: String, label: Label) -> Self {
        Self {
            kind,
            label,
            ordinal: None,
        }
    }

    pub fn ordinal(mut self, ordinal: usize) -> Self {
        self.ordinal = Some(ordinal);
        self
    }

    /// The segment without its `#N` ordinal.
    // {cite}`habeas:util`
    pub fn base(kind: &str, label: &Label) -> String {
        match label {
            Label::Named(parts) => format!(
                "{kind}[{}]",
                parts
                    .iter()
                    .map(|part| encode_name(part))
                    .collect::<Vec<_>>()
                    .join("/")
            ),
            Label::Hash(hash) => format!("{kind}@{hash}"),
        }
    }
}

// {impl}`requirements.sdk.outlines.Segment`
impl fmt::Display for Segment {
    // {cite}`habeas:util`
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&Self::base(&self.kind, &self.label))?;
        if let Some(ordinal) = self.ordinal {
            write!(formatter, "#{ordinal}")?;
        }
        Ok(())
    }
}

// {impl}`requirements.sdk.outlines.SelectorError`
// {impl}`requirements.sdk.public_api`
// {cite}`habeas:util`
/// An invalid selector.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct SelectorError {
    pub selector: String,
    pub message: String,
}

// {impl}`requirements.sdk.public_api`
impl SelectorError {
    // {impl}`requirements.sdk.outlines.SelectorError`
    // {cite}`habeas:util`
    pub fn new(selector: &str, message: impl Into<String>) -> Self {
        Self {
            selector: selector.to_owned(),
            message: message.into(),
        }
    }
}

// {impl}`requirements.sdk.outlines.SelectorError`
impl fmt::Display for SelectorError {
    // {cite}`habeas:util`
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "invalid outline selector {:?}: {}",
            self.selector, self.message
        )
    }
}

// {impl}`requirements.sdk.outlines.SelectorError`
impl std::error::Error for SelectorError {}

/// Splits a selector at `/` outside brackets.
fn split_segments(selector: &str) -> Result<Vec<&str>, SelectorError> {
    let mut segments = Vec::new();
    let mut depth = false;
    let mut start = 0;
    for (index, character) in selector.char_indices() {
        match character {
            '[' if depth => return Err(SelectorError::new(selector, "nested `[`")),
            '[' => depth = true,
            ']' if !depth => return Err(SelectorError::new(selector, "unmatched `]`")),
            ']' => depth = false,
            '/' if !depth => {
                segments.push(&selector[start..index]);
                start = index + 1;
            }
            _ => {}
        }
    }
    if depth {
        return Err(SelectorError::new(selector, "unclosed `[`"));
    }
    segments.push(&selector[start..]);
    Ok(segments)
}

/// Parses one segment.
// {cite}`habeas:util`
fn parse_segment(selector: &str, segment: &str) -> Result<Segment, SelectorError> {
    let kind_end = segment
        .find(|character: char| !(character.is_ascii_alphanumeric() || "_-".contains(character)))
        .unwrap_or(segment.len());
    let kind = &segment[..kind_end];
    if kind.is_empty() {
        return Err(SelectorError::new(
            selector,
            format!("segment {segment:?} has no kind"),
        ));
    }
    let rest = &segment[kind_end..];
    let (label, rest) = if let Some(rest) = rest.strip_prefix('[') {
        let close = rest
            .find(']')
            .ok_or_else(|| SelectorError::new(selector, "unclosed `[`"))?;
        let parts = rest[..close]
            .split('/')
            .map(decode_name)
            .collect::<Result<Vec<_>, _>>()
            .map_err(|error| SelectorError::new(selector, error.message))?;
        (Label::Named(parts), &rest[close + 1..])
    } else if let Some(rest) = rest.strip_prefix('@') {
        let digits = rest
            .find(|character: char| !character.is_ascii_hexdigit())
            .unwrap_or(rest.len());
        if digits != HASH_DIGITS {
            return Err(SelectorError::new(
                selector,
                format!("segment {segment:?} must have {HASH_DIGITS} hex digits after `@`"),
            ));
        }
        (
            Label::Hash(rest[..digits].to_ascii_lowercase()),
            &rest[digits..],
        )
    } else {
        return Err(SelectorError::new(
            selector,
            format!("segment {segment:?} must be `kind[name]` or `kind@hash`"),
        ));
    };
    let ordinal = if rest.is_empty() {
        None
    } else {
        let ordinal = rest
            .strip_prefix('#')
            .and_then(|digits| digits.parse::<usize>().ok())
            .filter(|ordinal| *ordinal > 0)
            .ok_or_else(|| {
                SelectorError::new(
                    selector,
                    format!("segment {segment:?} has trailing text {rest:?}"),
                )
            })?;
        Some(ordinal)
    };
    Ok(Segment {
        kind: kind.to_owned(),
        label,
        ordinal,
    })
}

// {impl}`requirements.sdk.outlines.parse_selector`
// {impl}`requirements.sdk.outlines.selector_parser`
/// Parses a selector; the empty selector has no segments and selects the root.
pub fn parse_selector(selector: &str) -> Result<Vec<Segment>, SelectorError> {
    if selector.is_empty() {
        return Ok(Vec::new());
    }
    split_segments(selector)?
        .into_iter()
        .map(|segment| parse_segment(selector, segment))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::{Label, Segment, SelectorError, decode_name, encode_name, parse_selector};

    // {test}`requirements.sdk.outlines.selector_syntax.encoding`
    // {test}`requirements.sdk.outlines.selector_syntax`
    #[test]
    fn names_round_trip_through_percent_encoding() {
        let name = "a b/c[d]#e@f%g\té\u{a0}\u{3000}";
        let encoded = encode_name(name);
        assert_eq!(encoded, "a%20b%2Fc%5Bd%5D%23e%40f%25g%09é%C2%A0%E3%80%80");
        assert_eq!(decode_name(&encoded).unwrap(), name);
        assert!(decode_name("a/b").is_err());
        assert!(decode_name("%zz").is_err());
        assert!(decode_name("a b").is_err());
    }

    // {test}`requirements.sdk.outlines.selector_syntax.multipart`
    // {test}`requirements.sdk.outlines.selector_syntax.encoding`
    // {test}`requirements.sdk.outlines.selector_parser`
    // {test}`requirements.sdk.outlines.selector_syntax`
    // {test}`requirements.sdk.outlines.Label`
    // {test}`requirements.sdk.outlines.parse_selector`
    // {test}`requirements.sdk.outlines.Segment`
    // {test}`requirements.sdk.outlines.SelectorError`
    // {test}`requirements.sdk.public_api`
    #[test]
    fn parses_named_anonymous_and_ordinal_segments() {
        assert!(parse_selector("").unwrap().is_empty());
        let segments =
            parse_selector("impl[Thing/Trait%3CT%3E]/fn[run]#2/use@0123456789AB").unwrap();
        assert_eq!(
            segments[0].label,
            Label::Named(vec!["Thing".into(), "Trait<T>".into()])
        );
        assert_eq!(segments[0].kind, "impl");
        let label = Label::Named(vec!["a/b".into(), "c d".into()]);
        assert_eq!(Segment::base("impl", &label), "impl[a%2Fb/c%20d]");
        assert_eq!(
            segments[2].clone().ordinal(3).to_string(),
            "use@0123456789ab#3"
        );
        assert_eq!(segments[1].ordinal, Some(2));
        let plain = Segment::new("fn".into(), Label::Named(vec!["run".into()]));
        assert_eq!(plain.ordinal, None);
        assert_eq!(Segment::base(&plain.kind, &plain.label), "fn[run]");
        let numbered = plain.ordinal(2);
        assert_eq!(numbered.to_string(), "fn[run]#2");
        assert_eq!(numbered, segments[1]);
        assert_eq!(segments[2].label, Label::Hash("0123456789ab".into()));
        assert_eq!(segments[2].to_string(), "use@0123456789ab");
        for invalid in [
            "fn",
            "fn[run",
            "[run]",
            "fn[run]#0",
            "use@123",
            "use@0123456789zz",
            "use@0123456789abc",
            "fn[run]x",
            "a//b",
        ] {
            let error = parse_selector(invalid).unwrap_err();
            assert_eq!(error.selector, invalid);
            assert!(!error.message.is_empty());
            assert_eq!(error.clone(), SelectorError::new(invalid, &error.message));
            let displayed: &dyn std::error::Error = &error;
            assert!(displayed.to_string().contains(invalid));
            assert!(displayed.to_string().contains(&error.message));
        }
    }
}
