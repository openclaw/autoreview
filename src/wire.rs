use serde::Serialize;
use serde_json::Value;
use std::io::{self, Write};

// Frozen guest envelopes and required-finding text both use json.dumps
// with ASCII escaping and spaces after commas and colons.
pub fn encode(value: &impl Serialize) -> Vec<u8> {
    let mut bytes = Vec::new();
    value
        .serialize(&mut serde_json::Serializer::with_formatter(
            &mut bytes, WireFormat,
        ))
        .expect("a JSON value always serializes to memory");
    bytes
}

// Python pads the exponent and writes its sign. Confidence values also
// appear in rendered verdicts and in the searchable finding JSON.
fn float(value: f64) -> String {
    let shortest = format!("{value:?}");
    let Some((mantissa, power)) = shortest.split_once('e') else {
        return shortest;
    };
    let exponent: i32 = power.parse().expect("floating point exponent");
    format!("{mantissa}e{exponent:+03}")
}
pub fn number(value: &Value) -> String {
    if value.is_f64() {
        float(value.as_f64().unwrap())
    } else {
        value.to_string()
    }
}

struct WireFormat;
impl serde_json::ser::Formatter for WireFormat {
    fn write_f64<W: ?Sized + Write>(&mut self, writer: &mut W, value: f64) -> io::Result<()> {
        writer.write_all(float(value).as_bytes())
    }
    fn write_string_fragment<W: ?Sized + Write>(
        &mut self,
        writer: &mut W,
        fragment: &str,
    ) -> io::Result<()> {
        let mut remaining = fragment;
        while let Some(i) = remaining.find(|c: char| c >= '\u{7f}') {
            writer.write_all(&remaining.as_bytes()[..i])?;
            let c = remaining[i..].chars().next().unwrap();
            for unit in c.encode_utf16(&mut [0; 2]) {
                write!(writer, "\\u{unit:04x}")?;
            }
            remaining = &remaining[i + c.len_utf8()..];
        }
        writer.write_all(remaining.as_bytes())
    }
    fn begin_array_value<W: ?Sized + Write>(
        &mut self,
        writer: &mut W,
        first: bool,
    ) -> io::Result<()> {
        if first {
            Ok(())
        } else {
            writer.write_all(b", ")
        }
    }
    fn begin_object_key<W: ?Sized + Write>(
        &mut self,
        writer: &mut W,
        first: bool,
    ) -> io::Result<()> {
        if first {
            Ok(())
        } else {
            writer.write_all(b", ")
        }
    }
    fn begin_object_value<W: ?Sized + Write>(&mut self, writer: &mut W) -> io::Result<()> {
        writer.write_all(b": ")
    }
}
