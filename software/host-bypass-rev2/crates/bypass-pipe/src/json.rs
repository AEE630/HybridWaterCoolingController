//! A strict, dependency-free JSON **line** reader.
//!
//! Why this file exists instead of `serde_json`: this crate carries no external dependency at all
//! (measured rationale in `scratch/plan/p3-r-1-pipe-client-2026-10-18.md` §3.2), and the two
//! strictness properties the peer protocol needs are the two things a `Value`-shaped parser gives
//! only after the facts have already been merged — a duplicate key is silently overwritten, and a
//! JSON `null` in a reading slot becomes "absent", which is exactly the collapse §5 of this seat's
//! document refuses. So the tree here keeps **every** key in emission order and keeps `null` as its
//! own value. `src/codec.rs` is what turns a structural error into the peer's
//! `(code, class, field)` triple.
//!
//! Refusals, not repairs: unknown escapes, control characters inside a string, a second top-level
//! value, trailing garbage, a number that is not a legal JSON number, a number outside `i64` where
//! the grammar says integer, and a depth beyond [`MAX_DEPTH`] all end the parse. There is no
//! "best-effort" path, because a best-effort decode of a malformed line is how a wrong word reaches
//! the panel.

/// Nesting cap for untrusted input. The peer protocol never nests deeper than two levels
/// (`sample.channels[i]`, `hello.driver_installed`), so 16 is headroom, not a requirement — the
/// reason for having one at all is that a recursive descent parser on hostile bytes can otherwise
/// abort the process with a stack overflow, which is a worse outcome than a refusal.
pub const MAX_DEPTH: usize = 16;

/// One object member, kept in **emission order** so a duplicate is still visible.
#[derive(Debug, Clone, PartialEq)]
pub struct Pair {
    pub key: String,
    pub value: Json,
}

/// A parsed JSON value. `Int` and `Float` are separate cases on purpose: the peer protocol requires
/// integral counters (`seq`, `proto_gen`, `from_update_seq`) to be integers, and `1.5` must be
/// refused by name rather than quietly truncated the way `as i64` would.
#[derive(Debug, Clone, PartialEq)]
pub enum Json {
    /// A JSON `null` token. Distinct from "the key was not in the object": `get()` returns `None`
    /// only for the second case.
    Null,
    Bool(bool),
    Int(i64),
    Float(f64),
    Text(String),
    Arr(Vec<Json>),
    Obj(Vec<Pair>),
}

impl Json {
    pub fn object(&self) -> Option<&[Pair]> {
        match self {
            Json::Obj(members) => Some(members),
            _ => None,
        }
    }

    /// First value bound to `key`, or `None` when the object has no such key. A key bound to JSON
    /// `null` returns `Some(Json::Null)`, which is the whole reason this type carries [`Json::Null`].
    pub fn get(&self, key: &str) -> Option<&Json> {
        self.object()?
            .iter()
            .find(|pair| pair.key == key)
            .map(|pair| &pair.value)
    }

    pub fn key_names(&self) -> Vec<&str> {
        match self {
            Json::Obj(members) => members.iter().map(|pair| pair.key.as_str()).collect(),
            _ => Vec::new(),
        }
    }

    pub fn as_int(&self) -> Option<i64> {
        match self {
            Json::Int(value) => Some(*value),
            _ => None,
        }
    }

    pub fn as_float(&self) -> Option<f64> {
        match self {
            Json::Float(value) => Some(*value),
            _ => None,
        }
    }

    /// A number in either representation. The protocol's `value` slot is a JSON number that may be
    /// integral (`0`, `25`) or fractional (`26.4`), and both are the same kind of fact.
    pub fn as_number(&self) -> Option<f64> {
        match self {
            Json::Int(value) => Some(*value as f64),
            Json::Float(value) => Some(*value),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Json::Text(text) => Some(text.as_str()),
            _ => None,
        }
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Json::Bool(value) => Some(*value),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&[Json]> {
        match self {
            Json::Arr(items) => Some(items),
            _ => None,
        }
    }
}

/// Where a parse stopped, and at which byte. The offset is for the one-shot diagnostic slot only:
/// it never becomes a status word and never enters the periodic payload.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JsonErrorKind {
    Empty,
    /// Structural: an unexpected byte where a value, separator or key was required.
    Syntax,
    Trailing,
    Depth,
    /// A control character inside a string literal, or an unterminated literal.
    ControlInString,
    /// An escape sequence this grammar does not define, or a lone low surrogate.
    BadEscape,
    /// Bytes that are not valid UTF-8.
    BadUtf8,
    /// A number outside the grammar, or outside the range this reader represents (integer beyond
    /// `i64`, non-finite float).
    BadNumber,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct JsonError {
    pub kind: JsonErrorKind,
    pub offset: usize,
}

/// Parses exactly one JSON value and requires the input to contain nothing else but whitespace.
pub fn parse_one(text: &str) -> Result<Json, JsonError> {
    let bytes = text.as_bytes();
    let mut reader = Reader { bytes, at: 0, depth: 0 };
    reader.skip_space();
    if reader.at >= bytes.len() {
        return Err(JsonError { kind: JsonErrorKind::Empty, offset: reader.at });
    }
    let value = reader.value()?;
    reader.skip_space();
    if reader.at != bytes.len() {
        return Err(JsonError { kind: JsonErrorKind::Trailing, offset: reader.at });
    }
    Ok(value)
}

struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
    depth: usize,
}

impl<'a> Reader<'a> {
    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.at).copied()
    }

    fn err(&self, kind: JsonErrorKind) -> JsonError {
        JsonError { kind, offset: self.at }
    }

    fn skip_space(&mut self) {
        while matches!(self.peek(), Some(b' ') | Some(b'\t') | Some(b'\r')) {
            // A raw LF cannot appear here in practice: the framing layer splits lines on LF before
            // this parser is called. Accepting it would be harmless but would blur the "embedded LF
            // in a payload" refusal the peer protocol makes with `newline-in-line-payload`.
            self.at += 1;
        }
    }

    fn eat(&mut self, needle: u8) -> bool {
        if self.peek() == Some(needle) {
            self.at += 1;
            true
        } else {
            false
        }
    }

    fn literal(&mut self, word: &[u8]) -> bool {
        if self.bytes.len() - self.at < word.len() {
            return false;
        }
        if &self.bytes[self.at..self.at + word.len()] == word {
            self.at += word.len();
            return true;
        }
        false
    }

    fn value(&mut self) -> Result<Json, JsonError> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(self.err(JsonErrorKind::Depth));
        }
        let produced = match self.peek() {
            Some(b'{') => self.object(),
            Some(b'[') => self.array(),
            Some(b'"') => self.string().map(Json::Text),
            Some(b't') => {
                if self.literal(b"true") { Ok(Json::Bool(true)) } else { Err(self.err(JsonErrorKind::Syntax)) }
            }
            Some(b'f') => {
                if self.literal(b"false") { Ok(Json::Bool(false)) } else { Err(self.err(JsonErrorKind::Syntax)) }
            }
            Some(b'n') => {
                if self.literal(b"null") { Ok(Json::Null) } else { Err(self.err(JsonErrorKind::Syntax)) }
            }
            Some(b'-') | Some(b'0'..=b'9') => self.number(),
            _ => Err(self.err(JsonErrorKind::Syntax)),
        };
        self.depth -= 1;
        produced
    }

    fn object(&mut self) -> Result<Json, JsonError> {
        if !self.eat(b'{') {
            return Err(self.err(JsonErrorKind::Syntax));
        }
        let mut members = Vec::new();
        self.skip_space();
        if self.eat(b'}') {
            return Ok(Json::Obj(members));
        }
        loop {
            self.skip_space();
            let key = self.string()?;
            self.skip_space();
            if !self.eat(b':') {
                return Err(self.err(JsonErrorKind::Syntax));
            }
            self.skip_space();
            let value = self.value()?;
            members.push(Pair { key, value });
            self.skip_space();
            if self.eat(b',') {
                continue;
            }
            if self.eat(b'}') {
                return Ok(Json::Obj(members));
            }
            return Err(self.err(JsonErrorKind::Syntax));
        }
    }

    fn array(&mut self) -> Result<Json, JsonError> {
        if !self.eat(b'[') {
            return Err(self.err(JsonErrorKind::Syntax));
        }
        let mut items = Vec::new();
        self.skip_space();
        if self.eat(b']') {
            return Ok(Json::Arr(items));
        }
        loop {
            self.skip_space();
            items.push(self.value()?);
            self.skip_space();
            if self.eat(b',') {
                continue;
            }
            if self.eat(b']') {
                return Ok(Json::Arr(items));
            }
            return Err(self.err(JsonErrorKind::Syntax));
        }
    }

    /// Decodes a string literal, keeping the **raw** bytes for the UTF-8 check so a peer that sends
    /// invalid UTF-8 is refused rather than replaced.
    fn string(&mut self) -> Result<String, JsonError> {
        if !self.eat(b'"') {
            return Err(self.err(JsonErrorKind::Syntax));
        }
        let start = self.at;
        let mut out = String::new();
        let mut plain_from = start;
        loop {
            let byte = match self.peek() {
                Some(byte) => byte,
                None => return Err(self.err(JsonErrorKind::ControlInString)),
            };
            match byte {
                b'"' => {
                    self.copy_plain(&mut out, plain_from, self.at)?;
                    self.at += 1;
                    return Ok(out);
                }
                b'\\' => {
                    self.copy_plain(&mut out, plain_from, self.at)?;
                    self.at += 1;
                    let escaped = self.peek().ok_or(self.err(JsonErrorKind::BadEscape))?;
                    self.at += 1;
                    let decoded: char = match escaped {
                        b'"' => '"',
                        b'\\' => '\\',
                        b'/' => '/',
                        b'b' => '\u{8}',
                        b'f' => '\u{c}',
                        b'n' => '\n',
                        b'r' => '\r',
                        b't' => '\t',
                        b'u' => {
                            let first = self.hex4()?;
                            let code = if (0xDC00..0xE000).contains(&first) {
                                return Err(self.err(JsonErrorKind::BadEscape));
                            } else if (0xD800..0xDC00).contains(&first) {
                                if !self.eat(b'\\') || self.peek() != Some(b'u') {
                                    return Err(self.err(JsonErrorKind::BadEscape));
                                }
                                self.at += 1;
                                let second = self.hex4()?;
                                if !(0xDC00..0xE000).contains(&second) {
                                    return Err(self.err(JsonErrorKind::BadEscape));
                                }
                                0x10000 + ((first as u32 - 0xD800) << 10) + (second as u32 - 0xDC00)
                            } else {
                                first as u32
                            };
                            match char::from_u32(code) {
                                Some(ch) => {
                                    out.push(ch);
                                    plain_from = self.at;
                                    continue;
                                }
                                None => return Err(self.err(JsonErrorKind::BadEscape)),
                            }
                        }
                        _ => return Err(self.err(JsonErrorKind::BadEscape)),
                    };
                    out.push(decoded);
                    plain_from = self.at;
                }
                0x00..=0x1F => return Err(self.err(JsonErrorKind::ControlInString)),
                _ => self.at += 1,
            }
        }
    }

    fn copy_plain(&self, out: &mut String, from: usize, to: usize) -> Result<(), JsonError> {
        if to > from {
            let slice = std::str::from_utf8(&self.bytes[from..to])
                .map_err(|_| self.err(JsonErrorKind::BadUtf8))?;
            out.push_str(slice);
        }
        Ok(())
    }

    fn hex4(&mut self) -> Result<u16, JsonError> {
        if self.bytes.len() - self.at < 4 {
            return Err(self.err(JsonErrorKind::BadEscape));
        }
        let mut acc: u16 = 0;
        for _ in 0..4 {
            let byte = self.bytes[self.at];
            self.at += 1;
            let digit = match byte {
                b'0'..=b'9' => byte - b'0',
                b'a'..=b'f' => byte - b'a' + 10,
                b'A'..=b'F' => byte - b'A' + 10,
                _ => return Err(self.err(JsonErrorKind::BadEscape)),
            };
            acc = acc * 16 + u16::from(digit);
        }
        Ok(acc)
    }

    fn number(&mut self) -> Result<Json, JsonError> {
        let start = self.at;
        self.eat(b'-');
        match self.peek() {
            Some(b'0') => self.at += 1,
            Some(b'1'..=b'9') => while matches!(self.peek(), Some(b'0'..=b'9')) { self.at += 1 },
            _ => return Err(self.err(JsonErrorKind::BadNumber)),
        }
        let mut fractional = false;
        if self.peek() == Some(b'.') {
            fractional = true;
            self.at += 1;
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(self.err(JsonErrorKind::BadNumber));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) { self.at += 1 }
        }
        if matches!(self.peek(), Some(b'e') | Some(b'E')) {
            fractional = true;
            self.at += 1;
            if matches!(self.peek(), Some(b'+') | Some(b'-')) { self.at += 1 }
            if !matches!(self.peek(), Some(b'0'..=b'9')) {
                return Err(self.err(JsonErrorKind::BadNumber));
            }
            while matches!(self.peek(), Some(b'0'..=b'9')) { self.at += 1 }
        }
        let token = &self.bytes[start..self.at];
        let text = std::str::from_utf8(token).map_err(|_| self.err(JsonErrorKind::BadNumber))?;
        if fractional {
            let parsed: f64 = text.parse().map_err(|_| self.err(JsonErrorKind::BadNumber))?;
            if !parsed.is_finite() {
                return Err(self.err(JsonErrorKind::BadNumber));
            }
            return Ok(Json::Float(parsed));
        }
        match text.parse::<i64>() {
            Ok(value) => Ok(Json::Int(value)),
            // An integer that does not fit `i64` is refused instead of widened: the peer's own
            // reader (`FrameCodec.cs::LineReader.RequireInt`) uses `TryGetInt64` and answers
            // `bad_value` in exactly this case, so folding it into a float would let the two ends
            // disagree about one token.
            Err(_) => Err(self.err(JsonErrorKind::BadNumber)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{parse_one, Json, JsonErrorKind, Pair, MAX_DEPTH};

    #[test]
    fn a_number_and_a_null_are_different_values_and_never_merged() {
        let ok = parse_one(r#"{"a":0,"b":null,"c":26.4,"d":"x"}"#).expect("parses");
        assert_eq!(ok.get("a"), Some(&Json::Int(0)), "an integral number stays an Int");
        assert_eq!(ok.get("b"), Some(&Json::Null), "a present null is NOT the same as a missing key");
        assert_eq!(ok.get("c"), Some(&Json::Float(26.4)));
        assert_eq!(ok.get("c").and_then(Json::as_int), None, "a float is never read as an integer");
        assert_eq!(ok.get("d").and_then(Json::as_str), Some("x"));
        assert_eq!(ok.get("missing"), None, "absent is absent");
    }

    #[test]
    fn duplicate_keys_stay_visible_instead_of_last_wins() {
        let parsed = parse_one(r#"{"seq":1,"seq":2}"#).expect("parses");
        let names = parsed.key_names();
        assert_eq!(names, vec!["seq", "seq"], "the tree must still show both emissions");
        assert_eq!(parsed.get("seq"), Some(&Json::Int(1)), "first occurrence is not silently replaced");
    }

    #[test]
    fn key_order_is_preserved_because_the_peer_writer_fixes_it() {
        let parsed = parse_one(r#"{"msg":"bye","seq":3,"reason":"session_end"}"#).expect("parses");
        assert_eq!(parsed.key_names(), vec!["msg", "seq", "reason"]);
    }

    #[test]
    fn structural_errors_refuse_instead_of_repairing() {
        for (text, kind) in [
            ("", JsonErrorKind::Empty),
            ("[1", JsonErrorKind::Syntax),
            ("{\"a\":1,}", JsonErrorKind::Syntax),
            ("{\"a\":1} {\"b\":2}", JsonErrorKind::Trailing),
            // `01` is not one JSON number: the reader takes `0`, and the leftover digit then fails
            // the object grammar. Refused either way, and the refusal is structural, not repaired.
            ("{\"a\":01}", JsonErrorKind::Syntax),
            ("{\"a\":1.}", JsonErrorKind::BadNumber),
            ("{\"a\":+1}", JsonErrorKind::Syntax),
            ("{\"a\":NaN}", JsonErrorKind::Syntax),
            ("{\"a\":\"\\q\"}", JsonErrorKind::BadEscape),
            ("{\"a\":\"unclosed", JsonErrorKind::ControlInString),
            ("nul", JsonErrorKind::Syntax),
        ] {
            let error = parse_one(text).expect_err("must refuse");
            assert_eq!(error.kind, kind, "refusal of {text:?} should be {kind:?}, got {error:?}");
        }
    }

    #[test]
    fn an_empty_object_is_a_valid_json_value_and_not_a_json_error() {
        // The codec (`src/codec.rs`) is what refuses `{}` for the protocol reason `missing_field/msg`;
        // the reader itself must not pretend a syntactically legal empty object is malformed.
        assert_eq!(parse_one("{}").expect("legal JSON"), Json::Obj(Vec::new()));
    }

    #[test]
    fn an_integer_beyond_i64_and_a_non_finite_float_are_refused_not_folded() {
        assert_eq!(
            parse_one(r#"{"seq":99999999999999999999}"#).map(|_| ()).expect_err("refused").kind,
            JsonErrorKind::BadNumber
        );
        assert_eq!(
            parse_one(r#"{"value":1e999}"#).map(|_| ()).expect_err("refused").kind,
            JsonErrorKind::BadNumber,
            "1e999 would become +inf, and infinity is not a reading"
        );
    }

    #[test]
    fn escapes_and_utf8_survive_but_a_raw_control_byte_does_not() {
        let parsed = parse_one(r#"{"k":"line\nbreak \" \u00fc 温度"}"#).expect("parses");
        assert_eq!(parsed.get("k").and_then(Json::as_str), Some("line\nbreak \" ü 温度"));
        assert_eq!(
            parse_one("{\"\t\"}").expect_err("raw tab inside a string").kind,
            JsonErrorKind::ControlInString
        );
        assert_eq!(
            parse_one(r#""\ud83c""#).expect_err("lone high surrogate").kind,
            JsonErrorKind::BadEscape,
            "a dangling high surrogate has no legal character to become, so it is refused by name \
             instead of becoming U+FFFD and reaching a panel as an id"
        );
    }

    #[test]
    fn depth_is_capped_before_the_stack_is() {
        let deep = format!("{}x{}", "[".repeat(MAX_DEPTH + 2), "]".repeat(MAX_DEPTH + 2));
        assert_eq!(parse_one(&deep).expect_err("capped").kind, JsonErrorKind::Depth);
        let nested = format!("{}1{}", "[".repeat(4), "]".repeat(4));
        assert!(parse_one(&nested).is_ok(), "the protocol's real shapes stay far under the cap");
    }

    #[test]
    fn objects_and_arrays_carry_the_shapes_the_protocol_uses() {
        let parsed = parse_one(
            r#"{"channels":[{"id":"cpu/power/0/0","validity":"measured"}],"absent_channels":[]}"#,
        )
        .expect("parses");
        let channels = parsed.get("channels").and_then(Json::as_array).expect("array");
        assert_eq!(channels.len(), 1);
        assert_eq!(channels[0].get("id").and_then(Json::as_str), Some("cpu/power/0/0"));
        let absent = parsed.get("absent_channels").and_then(Json::as_array).expect("array");
        assert!(absent.is_empty(), "an empty absent list is a stated fact, not a missing key");
        let one = parse_one(r#"[1,2]"#).expect("top-level array parses");
        assert_eq!(
            one.object().map(<[Pair]>::len),
            None,
            "and the codec is the place that refuses a non-object root"
        );
    }
}
