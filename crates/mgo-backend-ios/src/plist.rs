//! Minimal XML property-list codec for the usbmux and lockdown control
//! channels.
//!
//! Only the value types those two documented protocols use are supported:
//! string, integer, boolean, real, data, array and dictionary. The encoder and
//! parser are written for this crate; no third-party plist implementation is
//! copied or adapted.
//!
//! The parser is deliberately strict. A malformed document is an
//! [`IosError::InvalidData`]; it is never treated as an empty or partial
//! message.

use std::collections::BTreeMap;

use crate::IosError;

pub(crate) const MAX_PLIST_BYTES: usize = 1024 * 1024;

const XML_HEADER: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n\
<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \
\"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n";

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Plist {
    String(String),
    Integer(i64),
    Bool(bool),
    Real(f64),
    Data(Vec<u8>),
    Array(Vec<Plist>),
    Dict(BTreeMap<String, Plist>),
}

impl Plist {
    pub(crate) fn dict(entries: impl IntoIterator<Item = (&'static str, Plist)>) -> Self {
        Self::Dict(
            entries
                .into_iter()
                .map(|(key, value)| (key.to_string(), value))
                .collect(),
        )
    }

    pub(crate) fn empty_dict() -> Self {
        Self::Dict(BTreeMap::new())
    }

    pub(crate) fn string(value: impl Into<String>) -> Self {
        Self::String(value.into())
    }

    // The integer constructor is only used to build the usbmux request and
    // response payloads, which live on the `cfg(unix)` path. On a non-Unix
    // target it is dead code, so it is gated with them rather than left to
    // fail a `-D warnings` clippy run.
    #[cfg(any(unix, test))]
    pub(crate) fn integer(value: i64) -> Self {
        Self::Integer(value)
    }

    pub(crate) fn get(&self, key: &str) -> Option<&Plist> {
        match self {
            Self::Dict(map) => map.get(key),
            _ => None,
        }
    }

    pub(crate) fn as_str(&self) -> Option<&str> {
        match self {
            Self::String(value) => Some(value),
            _ => None,
        }
    }

    pub(crate) fn as_i64(&self) -> Option<i64> {
        match self {
            Self::Integer(value) => Some(*value),
            _ => None,
        }
    }

    pub(crate) fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(value) => Some(*value),
            _ => None,
        }
    }

    pub(crate) fn as_array(&self) -> Option<&[Plist]> {
        match self {
            Self::Array(values) => Some(values),
            _ => None,
        }
    }

    pub(crate) fn as_dict(&self) -> Option<&BTreeMap<String, Plist>> {
        match self {
            Self::Dict(map) => Some(map),
            _ => None,
        }
    }
}

/// Encode a value as a complete XML property list document.
pub(crate) fn encode(value: &Plist) -> Vec<u8> {
    let mut document = String::with_capacity(256);
    document.push_str(XML_HEADER);
    document.push_str("<plist version=\"1.0\">\n");
    write_value(&mut document, value);
    document.push_str("\n</plist>\n");
    document.into_bytes()
}

fn write_value(document: &mut String, value: &Plist) {
    match value {
        Plist::String(text) => {
            document.push_str("<string>");
            write_escaped(document, text);
            document.push_str("</string>");
        }
        Plist::Integer(number) => {
            document.push_str("<integer>");
            document.push_str(&number.to_string());
            document.push_str("</integer>");
        }
        Plist::Bool(true) => document.push_str("<true/>"),
        Plist::Bool(false) => document.push_str("<false/>"),
        Plist::Real(number) => {
            document.push_str("<real>");
            document.push_str(&number.to_string());
            document.push_str("</real>");
        }
        Plist::Data(bytes) => {
            document.push_str("<data>");
            write_base64(document, bytes);
            document.push_str("</data>");
        }
        Plist::Array(values) => {
            document.push_str("<array>\n");
            for item in values {
                write_value(document, item);
                document.push('\n');
            }
            document.push_str("</array>");
        }
        Plist::Dict(map) => {
            document.push_str("<dict>\n");
            for (key, item) in map {
                document.push_str("<key>");
                write_escaped(document, key);
                document.push_str("</key>\n");
                write_value(document, item);
                document.push('\n');
            }
            document.push_str("</dict>");
        }
    }
}

fn write_escaped(document: &mut String, text: &str) {
    for character in text.chars() {
        match character {
            '&' => document.push_str("&amp;"),
            '<' => document.push_str("&lt;"),
            '>' => document.push_str("&gt;"),
            '"' => document.push_str("&quot;"),
            '\'' => document.push_str("&apos;"),
            _ => document.push(character),
        }
    }
}

fn write_base64(document: &mut String, bytes: &[u8]) {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    for chunk in bytes.chunks(3) {
        let first = chunk[0];
        let second = chunk.get(1).copied().unwrap_or(0);
        let third = chunk.get(2).copied().unwrap_or(0);
        document.push(ALPHABET[(first >> 2) as usize] as char);
        document.push(ALPHABET[(((first & 0x03) << 4) | (second >> 4)) as usize] as char);
        if chunk.len() > 1 {
            document.push(ALPHABET[(((second & 0x0f) << 2) | (third >> 6)) as usize] as char);
        } else {
            document.push('=');
        }
        if chunk.len() > 2 {
            document.push(ALPHABET[(third & 0x3f) as usize] as char);
        } else {
            document.push('=');
        }
    }
}

/// Parse a complete XML property list document.
pub(crate) fn decode(bytes: &[u8]) -> Result<Plist, IosError> {
    if bytes.is_empty() || bytes.len() > MAX_PLIST_BYTES {
        return Err(IosError::InvalidData);
    }
    let text = std::str::from_utf8(bytes).map_err(|_| IosError::InvalidData)?;
    let mut parser = Parser {
        input: text,
        position: 0,
    };
    parser.skip_prolog()?;
    parser.skip_whitespace();
    if parser.peek_tag_name() != Some("plist") {
        return Err(IosError::InvalidData);
    }
    let self_closing = parser.open_tag("plist")?;
    if self_closing {
        return Err(IosError::InvalidData);
    }
    parser.skip_whitespace();
    let value = parser.parse_value()?;
    parser.skip_whitespace();
    parser.close_tag("plist")?;
    parser.skip_whitespace();
    if parser.position != parser.input.len() {
        return Err(IosError::InvalidData);
    }
    Ok(value)
}

struct Parser<'a> {
    input: &'a str,
    position: usize,
}

impl Parser<'_> {
    fn remaining(&self) -> &str {
        &self.input[self.position..]
    }

    fn starts_with(&self, needle: &str) -> bool {
        self.remaining().starts_with(needle)
    }

    fn expect(&mut self, needle: &str) -> Result<(), IosError> {
        if self.starts_with(needle) {
            self.position += needle.len();
            Ok(())
        } else {
            Err(IosError::InvalidData)
        }
    }

    fn skip_whitespace(&mut self) {
        while let Some(character) = self.remaining().chars().next() {
            if character.is_whitespace() {
                self.position += character.len_utf8();
            } else {
                break;
            }
        }
    }

    fn skip_prolog(&mut self) -> Result<(), IosError> {
        loop {
            self.skip_whitespace();
            if self.starts_with("<?") {
                let end = self.remaining().find("?>").ok_or(IosError::InvalidData)?;
                self.position += end + 2;
            } else if self.starts_with("<!DOCTYPE") {
                let end = self.remaining().find('>').ok_or(IosError::InvalidData)?;
                self.position += end + 1;
            } else if self.starts_with("<!--") {
                let end = self.remaining().find("-->").ok_or(IosError::InvalidData)?;
                self.position += end + 3;
            } else {
                return Ok(());
            }
        }
    }

    fn peek_tag_name(&self) -> Option<&str> {
        let rest = self.remaining().strip_prefix('<')?;
        if rest.starts_with('/') || rest.starts_with('?') || rest.starts_with('!') {
            return None;
        }
        let end = rest
            .find(|character: char| {
                character.is_ascii_whitespace() || character == '>' || character == '/'
            })
            .unwrap_or(rest.len());
        if end == 0 {
            return None;
        }
        Some(&rest[..end])
    }

    /// Consume `<name ...>` or `<name .../>`; returns `true` when self-closing.
    fn open_tag(&mut self, name: &str) -> Result<bool, IosError> {
        self.expect("<")?;
        self.expect(name)?;
        match self.remaining().chars().next() {
            Some(character)
                if character.is_ascii_whitespace() || character == '>' || character == '/' => {}
            _ => return Err(IosError::InvalidData),
        }
        let bytes = self.input.as_bytes();
        let mut index = self.position;
        while index < bytes.len() {
            match bytes[index] {
                b'>' => {
                    self.position = index + 1;
                    return Ok(false);
                }
                b'/' if bytes.get(index + 1) == Some(&b'>') => {
                    self.position = index + 2;
                    return Ok(true);
                }
                _ => index += 1,
            }
        }
        Err(IosError::InvalidData)
    }

    fn close_tag(&mut self, name: &str) -> Result<(), IosError> {
        self.expect("</")?;
        self.expect(name)?;
        self.skip_whitespace();
        self.expect(">")
    }

    fn text_element(&mut self, name: &str) -> Result<String, IosError> {
        if self.open_tag(name)? {
            return Ok(String::new());
        }
        let closing = format!("</{name}>");
        let start = self.position;
        let relative = self
            .remaining()
            .find(&closing)
            .ok_or(IosError::InvalidData)?;
        let end = self.position + relative;
        let raw = &self.input[start..end];
        self.position = end + closing.len();
        Ok(decode_entities(raw))
    }

    fn parse_value(&mut self) -> Result<Plist, IosError> {
        self.skip_whitespace();
        match self.peek_tag_name() {
            Some("dict") => self.parse_dict(),
            Some("array") => self.parse_array(),
            Some("string") => self.text_element("string").map(Plist::String),
            Some("integer") => {
                let text = self.text_element("integer")?;
                text.trim()
                    .parse::<i64>()
                    .map(Plist::Integer)
                    .map_err(|_| IosError::InvalidData)
            }
            Some("real") => {
                let text = self.text_element("real")?;
                text.trim()
                    .parse::<f64>()
                    .map(Plist::Real)
                    .map_err(|_| IosError::InvalidData)
            }
            Some("true") => {
                if !self.open_tag("true")? {
                    self.close_tag("true")?;
                }
                Ok(Plist::Bool(true))
            }
            Some("false") => {
                if !self.open_tag("false")? {
                    self.close_tag("false")?;
                }
                Ok(Plist::Bool(false))
            }
            Some("data") => {
                let text = self.text_element("data")?;
                base64_decode(&text).map(Plist::Data)
            }
            _ => Err(IosError::InvalidData),
        }
    }

    fn parse_dict(&mut self) -> Result<Plist, IosError> {
        if self.open_tag("dict")? {
            return Ok(Plist::empty_dict());
        }
        let mut map = BTreeMap::new();
        loop {
            self.skip_whitespace();
            if self.starts_with("</dict>") {
                self.position += "</dict>".len();
                break;
            }
            let key = self.text_element("key")?;
            self.skip_whitespace();
            let value = self.parse_value()?;
            map.insert(key, value);
        }
        Ok(Plist::Dict(map))
    }

    fn parse_array(&mut self) -> Result<Plist, IosError> {
        if self.open_tag("array")? {
            return Ok(Plist::Array(Vec::new()));
        }
        let mut values = Vec::new();
        loop {
            self.skip_whitespace();
            if self.starts_with("</array>") {
                self.position += "</array>".len();
                break;
            }
            values.push(self.parse_value()?);
        }
        Ok(Plist::Array(values))
    }
}

fn decode_entities(raw: &str) -> String {
    let mut decoded = String::with_capacity(raw.len());
    let mut characters = raw.chars();
    while let Some(character) = characters.next() {
        if character != '&' {
            decoded.push(character);
            continue;
        }
        let mut entity = String::new();
        let mut terminated = false;
        for next in characters.by_ref() {
            if next == ';' {
                terminated = true;
                break;
            }
            if entity.len() >= 10 {
                break;
            }
            entity.push(next);
        }
        if terminated {
            match entity.as_str() {
                "amp" => decoded.push('&'),
                "lt" => decoded.push('<'),
                "gt" => decoded.push('>'),
                "quot" => decoded.push('"'),
                "apos" => decoded.push('\''),
                _ => {
                    decoded.push('&');
                    decoded.push_str(&entity);
                    decoded.push(';');
                }
            }
        } else {
            decoded.push('&');
            decoded.push_str(&entity);
        }
    }
    decoded
}

fn base64_decode(raw: &str) -> Result<Vec<u8>, IosError> {
    let mut output = Vec::new();
    let mut chunk = [0u8; 4];
    let mut count = 0;
    for byte in raw.bytes() {
        if byte.is_ascii_whitespace() {
            continue;
        }
        let value = match byte {
            b'A'..=b'Z' => byte - b'A',
            b'a'..=b'z' => byte - b'a' + 26,
            b'0'..=b'9' => byte - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            b'=' => 64,
            _ => return Err(IosError::InvalidData),
        };
        chunk[count] = value;
        count += 1;
        if count == 4 {
            output.push((chunk[0] << 2) | (chunk[1] >> 4));
            if chunk[2] != 64 {
                output.push((chunk[1] << 4) | (chunk[2] >> 2));
            }
            if chunk[3] != 64 {
                output.push((chunk[2] << 6) | chunk[3]);
            }
            count = 0;
        }
    }
    if count != 0 {
        return Err(IosError::InvalidData);
    }
    Ok(output)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dict_round_trips_through_the_wire_document() {
        let value = Plist::dict([
            ("MessageType", Plist::string("Connect")),
            ("DeviceID", Plist::integer(7)),
            ("PortNumber", Plist::integer(42015)),
            ("Enabled", Plist::Bool(true)),
            (
                "DeviceList",
                Plist::Array(vec![Plist::string("one"), Plist::integer(2)]),
            ),
        ]);
        let encoded = encode(&value);
        let decoded = decode(&encoded).expect("round trip");
        assert_eq!(decoded, value);
    }

    #[test]
    fn text_is_escaped_and_unescaped_exactly() {
        let original = "mgo & <phone> \"quoted\" 'single'";
        let encoded = encode(&Plist::String(original.into()));
        let text = String::from_utf8(encoded).unwrap();
        assert!(text.contains("&amp;"));
        assert!(text.contains("&lt;phone&gt;"));
        assert!(!text.contains("<phone>"));
        assert_eq!(
            decode(text.as_bytes()).unwrap(),
            Plist::String(original.into())
        );
    }

    #[test]
    fn data_round_trips_through_base64() {
        let value = Plist::Data(vec![0x00, 0x01, 0x02, 0xfd, 0xfe, 0xff]);
        let encoded = encode(&value);
        assert_eq!(decode(&encoded).unwrap(), value);
    }

    #[test]
    fn malformed_documents_fail_closed() {
        assert_eq!(decode(b""), Err(IosError::InvalidData));
        assert_eq!(decode(b"<plist><dict>"), Err(IosError::InvalidData));
        assert_eq!(
            decode(b"<plist version=\"1.0\"><dict><key>a</key></dict></plist>"),
            Err(IosError::InvalidData)
        );
        assert_eq!(
            decode(b"<plist><integer>x</integer></plist>"),
            Err(IosError::InvalidData)
        );
        assert_eq!(decode(&[0xff, 0xfe]), Err(IosError::InvalidData));
    }

    #[test]
    fn doctype_and_surrounding_whitespace_are_accepted() {
        let document = br#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Type</key>
  <string>com.apple.mobile.lockdown</string>
</dict>
</plist>
"#;
        let decoded = decode(document).unwrap();
        assert_eq!(
            decoded.get("Type").and_then(Plist::as_str),
            Some("com.apple.mobile.lockdown")
        );
    }

    #[test]
    fn empty_containers_are_supported() {
        assert_eq!(
            decode(b"<plist><dict/></plist>").unwrap(),
            Plist::empty_dict()
        );
        assert_eq!(
            decode(b"<plist><array/></plist>").unwrap(),
            Plist::Array(Vec::new())
        );
    }
}
