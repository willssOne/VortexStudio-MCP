//! Format version 10, written by Vortex Studio 0.11. Unlike 4 and 5 it is
//! self describing: a string table, then instances that carry named, typed
//! properties.
//!
//! ```text
//! "VRTX" 0x0A, then one zstd frame holding:
//!   varint n, n * (varint len, utf8)            string table
//!   varint n, n * instance
//! instance: class:str  parent_back:varint (0 = none)
//!           varint n, n * (name:str, value)     properties
//!           varint n, n * (name:str, value)     attributes
//! value:    0 false | 1 true | 2 zigzag varint | 3 f64 | 4 inline string
//!           5 table string | 6 vector3 | 7 vector2 | 8 position + quaternion
//!           9 position | 10 rgb | 11 udim (scale, zigzag offset)
//!           12 udim2 (udim x, udim y) | 14 enum (type:str, item:str)
//! ```
//!
//! `str` is a varint index into the table, floats are f32 unless said.
//! Properties at their default value are left out. Unknown value types are
//! refused, so a file is never rewritten with parts of it guessed.

use std::collections::HashMap;

pub const VERSION: u8 = 10;
const MAGIC: &[u8; 4] = b"VRTX";

#[derive(Debug, Clone, PartialEq)]
pub enum Value {
    Bool(bool),
    Int(i64),
    Num(f64),
    /// `shared` strings are stored as a table index.
    Str {
        text: String,
        shared: bool,
    },
    Vector3([f32; 3]),
    Vector2([f32; 2]),
    UDim(UDim),
    UDim2([UDim; 2]),
    /// Quaternion x, y, z, w. None is the identity.
    CFrame {
        pos: [f32; 3],
        rot: Option<[f32; 4]>,
    },
    Color([f32; 3]),
    Enum {
        kind: String,
        item: String,
    },
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct UDim {
    pub scale: f32,
    pub offset: i64,
}

pub type Fields = Vec<(String, Value)>;

#[derive(Debug, Clone, PartialEq)]
pub struct Instance {
    pub class: String,
    /// Index into `Doc::instances`.
    pub parent: Option<usize>,
    pub props: Fields,
    pub attrs: Fields,
}

impl Instance {
    pub fn new(class: &str, parent: Option<usize>) -> Self {
        Self {
            class: class.into(),
            parent,
            props: Vec::new(),
            attrs: Vec::new(),
        }
    }

    pub fn prop(&self, name: &str) -> Option<&Value> {
        self.props.iter().find(|(n, _)| n == name).map(|(_, v)| v)
    }

    pub fn text(&self, name: &str) -> Option<&str> {
        match self.prop(name) {
            Some(Value::Str { text, .. }) => Some(text),
            _ => None,
        }
    }

    /// Services have no Name property, they are called after their class.
    pub fn name(&self) -> &str {
        self.text("Name").unwrap_or(&self.class)
    }
}

pub fn set(fields: &mut Fields, name: &str, value: Option<Value>) {
    let at = fields.iter().position(|(n, _)| n == name);
    match (at, value) {
        (Some(i), Some(v)) => fields[i].1 = v,
        (Some(i), None) => {
            fields.remove(i);
        }
        (None, Some(v)) => fields.push((name.into(), v)),
        (None, None) => {}
    }
}

#[derive(Debug, Clone, Default, PartialEq)]
pub struct Doc {
    /// Kept in file order so an untouched project re-encodes byte for byte.
    pub strings: Vec<String>,
    pub instances: Vec<Instance>,
}

type Result<T> = std::result::Result<T, String>;

pub fn decode(file: &[u8]) -> Result<Doc> {
    decode_payload(&unwrap(file)?)
}

pub fn unwrap(file: &[u8]) -> Result<Vec<u8>> {
    if file.len() < 5 || &file[..4] != MAGIC {
        return Err("not a .vrtx file (missing VRTX header)".into());
    }
    if file[4] != VERSION {
        return Err(format!(
            "this is format version {}, this fork edits version {VERSION} (Studio 0.11). Open it in Studio and use Export a Copy to upgrade it.",
            file[4]
        ));
    }
    let mut out = Vec::new();
    let z = zstd::Decoder::new(&file[5..]).map_err(|e| e.to_string())?;
    std::io::Read::read_to_end(&mut std::io::Read::take(z, 512 << 20), &mut out)
        .map_err(|e| format!("couldn't decompress: {e}"))?;
    Ok(out)
}

pub fn encode(doc: &Doc) -> Result<Vec<u8>> {
    let payload = encode_payload(doc)?;
    let mut out = MAGIC.to_vec();
    out.push(VERSION);
    out.extend(zstd::encode_all(&payload[..], 3).map_err(|e| e.to_string())?);
    Ok(out)
}

struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
    strings: Vec<String>,
}

impl Reader<'_> {
    fn take(&mut self, n: usize) -> Result<&[u8]> {
        let end = self.pos.checked_add(n).filter(|&e| e <= self.buf.len());
        let end = end.ok_or_else(|| format!("data ends early at byte {}", self.pos))?;
        let s = &self.buf[self.pos..end];
        self.pos = end;
        Ok(s)
    }

    fn varint(&mut self) -> Result<u64> {
        let mut out = 0u64;
        for shift in (0..64).step_by(7) {
            let b = self.take(1)?[0];
            out |= u64::from(b & 0x7f) << shift;
            if b < 0x80 {
                return Ok(out);
            }
        }
        Err(format!("number too long at byte {}", self.pos))
    }

    fn count(&mut self) -> Result<usize> {
        let n = self.varint()?;
        // every item takes at least one byte, so more than that is garbage
        if n > (self.buf.len() - self.pos) as u64 {
            return Err(format!("implausible count {n} at byte {}", self.pos));
        }
        Ok(n as usize)
    }

    fn inline(&mut self) -> Result<String> {
        let n = self.count()?;
        String::from_utf8(self.take(n)?.to_vec()).map_err(|_| "string is not UTF-8".into())
    }

    fn shared(&mut self) -> Result<String> {
        let i = self.varint()? as usize;
        self.strings
            .get(i)
            .cloned()
            .ok_or_else(|| format!("bad string index {i}"))
    }

    fn floats<const N: usize>(&mut self) -> Result<[f32; N]> {
        let mut out = [0.0; N];
        for v in &mut out {
            *v = f32::from_le_bytes(self.take(4)?.try_into().unwrap());
        }
        Ok(out)
    }

    fn udim(&mut self) -> Result<UDim> {
        let [scale] = self.floats()?;
        let z = self.varint()?;
        Ok(UDim {
            scale,
            offset: (z >> 1) as i64 ^ -((z & 1) as i64),
        })
    }

    fn value(&mut self) -> Result<Value> {
        let at = self.pos;
        Ok(match self.take(1)?[0] {
            0 => Value::Bool(false),
            1 => Value::Bool(true),
            2 => {
                let z = self.varint()?;
                Value::Int((z >> 1) as i64 ^ -((z & 1) as i64))
            }
            3 => Value::Num(f64::from_le_bytes(self.take(8)?.try_into().unwrap())),
            4 => Value::Str {
                text: self.inline()?,
                shared: false,
            },
            5 => Value::Str {
                text: self.shared()?,
                shared: true,
            },
            6 => Value::Vector3(self.floats()?),
            7 => Value::Vector2(self.floats()?),
            11 => Value::UDim(self.udim()?),
            12 => Value::UDim2([self.udim()?, self.udim()?]),
            8 => Value::CFrame {
                pos: self.floats()?,
                rot: Some(self.floats()?),
            },
            9 => Value::CFrame {
                pos: self.floats()?,
                rot: None,
            },
            10 => Value::Color(self.floats()?),
            14 => Value::Enum {
                kind: self.shared()?,
                item: self.shared()?,
            },
            t => {
                return Err(format!(
                    "value type {t} at byte {at} isn't decoded yet, refusing to touch this project"
                ));
            }
        })
    }

    fn fields(&mut self) -> Result<Fields> {
        let n = self.count()?;
        (0..n)
            .map(|_| Ok((self.shared()?, self.value()?)))
            .collect()
    }
}

pub fn decode_payload(payload: &[u8]) -> Result<Doc> {
    let mut r = Reader {
        buf: payload,
        pos: 0,
        strings: Vec::new(),
    };
    for _ in 0..r.count()? {
        let s = r.inline()?;
        r.strings.push(s);
    }
    let n = r.count()?;
    let mut instances = Vec::with_capacity(n.min(4096));
    for i in 0..n {
        let class = r.shared()?;
        let back = r.varint()? as usize;
        if back > i {
            return Err(format!("instance {i} has a parent outside the file"));
        }
        let parent = (back != 0).then(|| i - back);
        instances.push(Instance {
            class,
            parent,
            props: r.fields()?,
            attrs: r.fields()?,
        });
    }
    if r.pos != payload.len() {
        return Err(format!(
            "{} unexpected trailing bytes",
            payload.len() - r.pos
        ));
    }
    Ok(Doc {
        strings: r.strings,
        instances,
    })
}

struct Writer {
    out: Vec<u8>,
    strings: Vec<String>,
    index: HashMap<String, usize>,
}

impl Writer {
    fn varint(out: &mut Vec<u8>, mut v: u64) {
        while v >= 0x80 {
            out.push(v as u8 | 0x80);
            v >>= 7;
        }
        out.push(v as u8);
    }

    fn num(&mut self, v: u64) {
        Self::varint(&mut self.out, v);
    }

    fn shared(&mut self, s: &str) {
        let i = match self.index.get(s) {
            Some(&i) => i,
            None => {
                self.strings.push(s.into());
                self.index.insert(s.into(), self.strings.len() - 1);
                self.strings.len() - 1
            }
        };
        self.num(i as u64);
    }

    fn floats(&mut self, v: &[f32]) {
        for x in v {
            self.out.extend(x.to_le_bytes());
        }
    }

    fn udim(&mut self, v: UDim) {
        self.floats(&[v.scale]);
        self.num(((v.offset << 1) ^ (v.offset >> 63)) as u64);
    }

    fn value(&mut self, v: &Value) {
        match v {
            Value::Bool(b) => self.out.push(u8::from(*b)),
            Value::Int(i) => {
                self.out.push(2);
                self.num(((i << 1) ^ (i >> 63)) as u64);
            }
            Value::Num(n) => {
                self.out.push(3);
                self.out.extend(n.to_le_bytes());
            }
            Value::Str {
                text,
                shared: false,
            } => {
                self.out.push(4);
                self.num(text.len() as u64);
                self.out.extend(text.as_bytes());
            }
            Value::Str { text, shared: true } => {
                self.out.push(5);
                self.shared(text);
            }
            Value::Vector3(v) => {
                self.out.push(6);
                self.floats(v);
            }
            Value::CFrame { pos, rot } => {
                self.out.push(if rot.is_some() { 8 } else { 9 });
                self.floats(pos);
                if let Some(q) = rot {
                    self.floats(q);
                }
            }
            Value::Color(c) => {
                self.out.push(10);
                self.floats(c);
            }
            Value::Vector2(v) => {
                self.out.push(7);
                self.floats(v);
            }
            Value::UDim(d) => {
                self.out.push(11);
                self.udim(*d);
            }
            Value::UDim2([x, y]) => {
                self.out.push(12);
                self.udim(*x);
                self.udim(*y);
            }
            Value::Enum { kind, item } => {
                self.out.push(14);
                self.shared(kind);
                self.shared(item);
            }
        }
    }

    fn fields(&mut self, f: &Fields) {
        self.num(f.len() as u64);
        for (name, value) in f {
            self.shared(name);
            self.value(value);
        }
    }
}

pub fn encode_payload(doc: &Doc) -> Result<Vec<u8>> {
    let mut w = Writer {
        out: Vec::new(),
        strings: doc.strings.clone(),
        index: doc
            .strings
            .iter()
            .enumerate()
            .map(|(i, s)| (s.clone(), i))
            .collect(),
    };
    w.num(doc.instances.len() as u64);
    for (i, inst) in doc.instances.iter().enumerate() {
        w.shared(&inst.class);
        match inst.parent {
            Some(p) if p < i => w.num((i - p) as u64),
            Some(_) => return Err("a child is listed before its parent".into()),
            None => w.num(0),
        }
        w.fields(&inst.props);
        w.fields(&inst.attrs);
    }
    // the table goes first in the file but is only complete once all is written
    let mut out = Vec::new();
    Writer::varint(&mut out, w.strings.len() as u64);
    for s in &w.strings {
        Writer::varint(&mut out, s.len() as u64);
        out.extend(s.as_bytes());
    }
    out.extend(w.out);
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_value_type_and_long_lengths_roundtrip() {
        let mut part = Instance::new("Part", None);
        part.props = vec![
            ("a".into(), Value::Bool(false)),
            ("b".into(), Value::Int(-300)),
            ("c".into(), Value::Num(0.25)),
            (
                "d".into(),
                Value::Str {
                    text: "x".repeat(40_000),
                    shared: false,
                },
            ),
            (
                "e".into(),
                Value::Str {
                    text: "Part".into(),
                    shared: true,
                },
            ),
            (
                "f".into(),
                Value::CFrame {
                    pos: [1.0; 3],
                    rot: Some([0.0, 0.0, 0.0, 1.0]),
                },
            ),
            (
                "g".into(),
                Value::Enum {
                    kind: "Material".into(),
                    item: "Wood".into(),
                },
            ),
        ];
        for i in 0..200 {
            part.attrs
                .push((format!("attr{i}"), Value::Color([0.5; 3])));
        }
        let child = Instance::new("Folder", Some(0));
        let doc = Doc {
            strings: vec![],
            instances: vec![part, child],
        };
        let bytes = encode_payload(&doc).unwrap();
        let back = decode_payload(&bytes).unwrap();
        assert_eq!(back.instances, doc.instances);
        assert_eq!(encode_payload(&back).unwrap(), bytes);
        for cut in [0, 1, 50, bytes.len() - 1] {
            assert!(decode_payload(&bytes[..cut]).is_err());
        }
    }

    #[test]
    fn external_v10_samples_roundtrip_byte_for_byte() {
        let Some(dir) = std::env::var_os("VRTX10_SAMPLES") else {
            return;
        };
        let mut seen = 0;
        for e in std::fs::read_dir(dir).unwrap().flatten() {
            let Ok(file) = std::fs::read(e.path()) else {
                continue;
            };
            if file.get(..5) != Some(b"VRTX\x0a") {
                continue;
            }
            let payload = unwrap(&file).unwrap();
            let doc = decode_payload(&payload).unwrap();
            assert_eq!(encode_payload(&doc).unwrap(), payload, "{:?}", e.path());
            seen += 1;
        }
        assert!(seen > 0);
        eprintln!("checked {seen} v10 samples");
    }
}
