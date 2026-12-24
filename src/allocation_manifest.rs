use super::{Assignment, ContextRef, Manifest};
use serde::de::{DeserializeSeed, Error, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::{Deserialize, Deserializer};
use std::collections::BTreeSet;
use std::io::{self, BufReader, Read};
use std::marker::PhantomData;

// Every assigned string must appear in its prompt. A JSON escape takes at
// most six bytes per decoded byte. Ignore JSON formatting whitespace so an
// indented manifest has exactly the same capacity as a compact one. Serde
// owns syntax validation; these counters only bound its temporary buffers.
struct Guarded<R> {
    input: R,
    maximum: usize,
    depth: usize,
    object_size: Option<usize>,
    string_size: Option<usize>,
    escape: bool,
}
impl<R: Read> Read for Guarded<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.input.read(buf)?;
        for &b in &buf[..n] {
            if self.string_size.is_none() && b.is_ascii_whitespace() {
                continue;
            }
            if let Some(size) = &mut self.object_size {
                *size += 1;
            }
            if self.object_size.is_some_and(|n| n > self.maximum)
                || self.string_size.is_some_and(|n| n > self.maximum)
            {
                return Err(io::Error::other(
                    "manifest field or assignment exceeds prompt capacity",
                ));
            }
            if let Some(size) = &mut self.string_size {
                *size += 1;
                if self.escape {
                    self.escape = false;
                } else if b == b'\\' {
                    self.escape = true;
                } else if b == b'"' {
                    self.string_size = None;
                }
                continue;
            }
            match b {
                b'"' => self.string_size = Some(0),
                b'{' | b'[' => {
                    if self.depth == 2 && b == b'{' {
                        self.object_size = Some(1);
                    }
                    self.depth += 1;
                }
                b'}' | b']' => {
                    self.depth = self.depth.saturating_sub(1);
                    if self.depth < 3 {
                        self.object_size = None;
                    }
                }
                _ => (),
            }
        }
        Ok(n)
    }
}

struct Entries<T>(usize, PhantomData<T>);

impl<'de, T: Deserialize<'de>> DeserializeSeed<'de> for Entries<T> {
    type Value = Vec<T>;
    fn deserialize<D: Deserializer<'de>>(self, de: D) -> Result<Self::Value, D::Error> {
        de.deserialize_seq(self)
    }
}
impl<'de, T: Deserialize<'de>> Visitor<'de> for Entries<T> {
    type Value = Vec<T>;
    fn expecting(&self, out: &mut std::fmt::Formatter) -> std::fmt::Result {
        out.write_str("an array of manifest records")
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
        let mut result = Vec::new();
        while result.len() < self.0 {
            let Some(item) = seq.next_element()? else {
                return Ok(result);
            };
            result.push(item);
        }
        if seq.next_element::<IgnoredAny>()?.is_some() {
            return Err(A::Error::custom(
                "allocation record count exceeds review capacity",
            ));
        }
        Ok(result)
    }
}

struct Fields {
    budget: usize,
    limit: usize,
}
impl<'de> Visitor<'de> for Fields {
    type Value = Manifest;
    fn expecting(&self, out: &mut std::fmt::Formatter) -> std::fmt::Result {
        out.write_str("a version 1 review-batches manifest")
    }
    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Manifest, A::Error> {
        let mut version = None;
        let mut base = None;
        let mut head = None;
        let mut bundle = None;
        let mut contexts = None;
        let mut batches = None;
        let mut seen = BTreeSet::new();
        while let Some(key) = map.next_key::<String>()? {
            if !seen.insert(key.clone()) {
                return Err(A::Error::custom("duplicate manifest key"));
            }
            match key.as_str() {
                "version" => version = Some(map.next_value()?),
                "base" => base = Some(map.next_value()?),
                "head" => head = Some(map.next_value()?),
                "bundle_sha256" => bundle = Some(map.next_value()?),
                "contexts" => {
                    // Every context's 40- or 64-byte blob ID is delivered in
                    // at least one pass; impossible counts need no allocation.
                    let maximum = self.limit.saturating_mul(self.budget) / 40;
                    contexts =
                        Some(map.next_value_seed(Entries::<ContextRef>(maximum, PhantomData))?);
                }
                "batches" => {
                    batches =
                        Some(map.next_value_seed(Entries::<Assignment>(self.limit, PhantomData))?)
                }
                _ => return Err(A::Error::custom("unknown review-batches manifest field")),
            }
        }
        let missing = || A::Error::custom("missing review-batches manifest field");
        Ok(Manifest {
            version: version.ok_or_else(missing)?,
            base: base.ok_or_else(missing)?,
            head: head.ok_or_else(missing)?,
            bundle_sha256: bundle.ok_or_else(missing)?,
            contexts: contexts.ok_or_else(missing)?,
            batches: batches.ok_or_else(missing)?,
        })
    }
}

pub(super) fn read(reader: impl Read, budget: usize, limit: usize) -> io::Result<Manifest> {
    let source = Guarded {
        input: reader,
        maximum: budget.saturating_add(256).saturating_mul(6),
        depth: 0,
        object_size: None,
        string_size: None,
        escape: false,
    };
    let mut de = serde_json::Deserializer::from_reader(BufReader::new(source));
    let result = de.deserialize_map(Fields { budget, limit })?;
    de.end()?;
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn admission_ignores_json_whitespace_and_stops_oversized_records() {
        let row = r#"{"name":"a","kind":"owner","changes":["a"],"contexts":[],"obligations":["\uD800","[\"}\\\"]"]}"#;
        let doc = |items: &str| {
            format!(
                r#"{{"version":1,"base":"b","head":"h","bundle_sha256":"s","contexts":[],"batches":[{items}]}}"#
            )
        };
        let formatted = doc(&row.replace(",", &format!(",{}", " ".repeat(8192))));
        assert!(read(formatted.as_bytes(), 200, 1).is_ok());
        assert!(read(doc(&format!("{row},{row}")).as_bytes(), 200, 1).is_err());
        let too_large = row.replace("owner", &"a".repeat(20000));
        assert!(read(doc(&too_large).as_bytes(), 200, 1).is_err());
    }
}
