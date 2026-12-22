//! Keys that a JSON object repeats.
//!
//! serde_json keeps only the last value of a repeated key, so a skeleton that
//! names two skins, animations or attachments alike in one object would lose
//! the earlier one without a word. This walks the text once more, without
//! building values, and lists where a key repeats so the decoder can say so.
//! Spine's own runtimes differ here (the C# one keeps the last value too), so
//! the last value is kept and only reported.

use std::collections::HashSet;
use std::fmt;

use serde::de::{DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};

/// Paths of the repeated keys, in document order, at most `limit` of them,
/// and how many there are in all. Text that does not parse yields nothing:
/// the decoder has already refused it.
pub fn repeated_keys(bytes: &[u8], limit: usize) -> (Vec<String>, usize) {
    let mut found = Found { paths: Vec::new(), total: 0, limit };
    let mut de = serde_json::Deserializer::from_slice(bytes);
    if (Walk { at: &Path::Root, found: &mut found }).deserialize(&mut de).is_err() {
        return (Vec::new(), 0);
    }
    (found.paths, found.total)
}

/// Longest key, in characters, a reported path spells out.
const KEY_CHARS: usize = 64;

/// Where a value sits, as a chain back to the root. Nothing is formatted
/// unless a repeat is reported, so a large document costs no string copies.
enum Path<'a> {
    Root,
    Key(&'a str, &'a Path<'a>),
    Index(usize, &'a Path<'a>),
}

impl Path<'_> {
    fn render(&self) -> String {
        let mut parts = Vec::new();
        let mut at = self;
        loop {
            match at {
                Path::Root => break,
                Path::Key(key, up) => {
                    let head: String = key.chars().take(KEY_CHARS).collect();
                    let cut = if key.chars().nth(KEY_CHARS).is_some() { "..." } else { "" };
                    // Quoted where the key would break the line or blur the path.
                    if head.chars().any(|c| c.is_control() || matches!(c, '.' | '[' | ']' | '"')) {
                        parts.push(format!(".{head:?}{cut}"));
                    } else {
                        parts.push(format!(".{head}{cut}"));
                    }
                    at = up;
                }
                Path::Index(i, up) => {
                    parts.push(format!("[{i}]"));
                    at = up;
                }
            }
        }
        parts.reverse();
        format!("skeleton{}", parts.concat())
    }
}

struct Found {
    paths: Vec<String>,
    total: usize,
    limit: usize,
}

/// One value, with the path that reached it.
struct Walk<'a> {
    at: &'a Path<'a>,
    found: &'a mut Found,
}

impl<'de> DeserializeSeed<'de> for Walk<'_> {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Walk<'_> {
    type Value = ();

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("any JSON value")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        let mut seen = HashSet::new();
        while let Some(key) = map.next_key::<String>()? {
            let at = Path::Key(&key, self.at);
            if seen.contains(key.as_str()) {
                self.found.total += 1;
                if self.found.paths.len() < self.found.limit {
                    self.found.paths.push(at.render());
                }
            } else {
                seen.insert(key.clone());
            }
            map.next_value_seed(Walk { at: &at, found: self.found })?;
        }
        Ok(())
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        let mut i = 0;
        loop {
            let at = Path::Index(i, self.at);
            if seq.next_element_seed(Walk { at: &at, found: self.found })?.is_none() {
                return Ok(());
            }
            i += 1;
        }
    }

    fn visit_bool<E>(self, _: bool) -> Result<(), E> {
        Ok(())
    }

    fn visit_i64<E>(self, _: i64) -> Result<(), E> {
        Ok(())
    }

    fn visit_u64<E>(self, _: u64) -> Result<(), E> {
        Ok(())
    }

    fn visit_f64<E>(self, _: f64) -> Result<(), E> {
        Ok(())
    }

    fn visit_str<E>(self, _: &str) -> Result<(), E> {
        Ok(())
    }

    fn visit_unit<E>(self) -> Result<(), E> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn repeats_are_found_at_any_depth_and_counted_past_the_limit() {
        let text = br#"{"skins":{"blue":{},"blue":{"a":1,"a":2}},"list":[{"x":0,"x":1}],"ok":{"y":0}}"#;
        let (paths, total) = repeated_keys(text, 2);
        assert_eq!(paths, ["skeleton.skins.blue", "skeleton.skins.blue.a"]);
        assert_eq!(total, 3, "the one past the limit is still counted");
    }

    #[test]
    fn a_long_repeated_key_is_shortened_in_its_path() {
        let key = "k".repeat(100);
        let text = format!(r#"{{"list":[{{"{key}":0,"{key}":1}}]}}"#);
        let (paths, _) = repeated_keys(text.as_bytes(), 5);
        assert_eq!(paths, [format!("skeleton.list[0].{}...", "k".repeat(KEY_CHARS))]);
    }

    #[test]
    fn keys_are_compared_unescaped_and_quoted_when_unsafe_to_print() {
        assert_eq!(repeated_keys(br#"{"a\u0062":1,"ab":2}"#, 5), (vec!["skeleton.ab".to_string()], 1));
        let (paths, _) = repeated_keys(br#"{"a\nb.c":1,"a\nb.c":2}"#, 5);
        assert_eq!(paths, [r#"skeleton."a\nb.c""#]);
    }

    #[test]
    fn distinct_keys_and_unparseable_text_report_nothing() {
        assert_eq!(repeated_keys(br#"{"a":{"b":[1,{"c":null}]},"b":true}"#, 5), (Vec::new(), 0));
        assert_eq!(repeated_keys(b"{\"a\":", 5), (Vec::new(), 0));
    }
}
