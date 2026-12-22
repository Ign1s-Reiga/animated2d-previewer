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
    if (Walk { at: "skeleton", found: &mut found }).deserialize(&mut de).is_err() {
        return (Vec::new(), 0);
    }
    (found.paths, found.total)
}

struct Found {
    paths: Vec<String>,
    total: usize,
    limit: usize,
}

/// One value, with the path that reached it.
struct Walk<'a> {
    at: &'a str,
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
            let at = format!("{}.{key}", self.at);
            if !seen.insert(key) {
                self.found.total += 1;
                if self.found.paths.len() < self.found.limit {
                    self.found.paths.push(at.clone());
                }
            }
            map.next_value_seed(Walk { at: &at, found: self.found })?;
        }
        Ok(())
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        let mut i = 0;
        loop {
            let at = format!("{}[{i}]", self.at);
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
    fn distinct_keys_and_unparseable_text_report_nothing() {
        assert_eq!(repeated_keys(br#"{"a":{"b":[1,{"c":null}]},"b":true}"#, 5), (Vec::new(), 0));
        assert_eq!(repeated_keys(b"{\"a\":", 5), (Vec::new(), 0));
    }
}
