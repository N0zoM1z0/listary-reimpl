//! uniffi 0.28 value serialization (the `RustBuffer` wire format).
//!
//! Big-endian integers; `bool` is one byte; strings inside compound values
//! are `i32 length + UTF-8`; `Option` is a 0/1 byte then the value; `Vec`
//! is `i32 count + items`; enums are a 1-based `i32` variant index followed
//! by fields; records are their fields in declaration order. A top-level
//! `String` argument is passed as raw UTF-8 without a length prefix.

#[derive(Default)]
pub struct Writer(pub Vec<u8>);

impl Writer {
    pub fn bool(&mut self, v: bool) -> &mut Self {
        self.0.push(v as u8);
        self
    }
    pub fn u32(&mut self, v: u32) -> &mut Self {
        self.0.extend_from_slice(&v.to_be_bytes());
        self
    }
    pub fn i32(&mut self, v: i32) -> &mut Self {
        self.0.extend_from_slice(&v.to_be_bytes());
        self
    }
    pub fn i64(&mut self, v: i64) -> &mut Self {
        self.0.extend_from_slice(&v.to_be_bytes());
        self
    }
    pub fn u64(&mut self, v: u64) -> &mut Self {
        self.0.extend_from_slice(&v.to_be_bytes());
        self
    }
    pub fn str(&mut self, s: &str) -> &mut Self {
        self.i32(s.len() as i32);
        self.0.extend_from_slice(s.as_bytes());
        self
    }
    pub fn opt_str(&mut self, s: Option<&str>) -> &mut Self {
        match s {
            None => self.0.push(0),
            Some(s) => {
                self.0.push(1);
                self.str(s);
            }
        }
        self
    }
    /// Enum discriminant from a 0-based Rust/C# index.
    pub fn variant(&mut self, zero_based: i32) -> &mut Self {
        self.i32(zero_based + 1)
    }
    pub fn strs(&mut self, v: &[String]) -> &mut Self {
        self.i32(v.len() as i32);
        for s in v {
            self.str(s);
        }
        self
    }
}

pub struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    pub fn new(buf: &'a [u8]) -> Self {
        Reader { buf, pos: 0 }
    }
    fn take(&mut self, n: usize) -> Result<&'a [u8], String> {
        let end = self.pos.checked_add(n).filter(|&e| e <= self.buf.len()).ok_or("buffer underrun")?;
        let s = &self.buf[self.pos..end];
        self.pos = end;
        Ok(s)
    }
    pub fn bool(&mut self) -> Result<bool, String> {
        Ok(self.take(1)?[0] != 0)
    }
    pub fn i8(&mut self) -> Result<i8, String> {
        Ok(self.take(1)?[0] as i8)
    }
    pub fn u32(&mut self) -> Result<u32, String> {
        Ok(u32::from_be_bytes(self.take(4)?.try_into().unwrap()))
    }
    pub fn i32(&mut self) -> Result<i32, String> {
        Ok(i32::from_be_bytes(self.take(4)?.try_into().unwrap()))
    }
    pub fn u64(&mut self) -> Result<u64, String> {
        Ok(u64::from_be_bytes(self.take(8)?.try_into().unwrap()))
    }
    pub fn str(&mut self) -> Result<String, String> {
        let n = self.i32()?;
        let b = self.take(usize::try_from(n).map_err(|_| "negative length")?)?;
        String::from_utf8(b.to_vec()).map_err(|e| e.to_string())
    }
    pub fn opt_str(&mut self) -> Result<Option<String>, String> {
        Ok(if self.bool()? { Some(self.str()?) } else { None })
    }
    /// 0-based variant index.
    pub fn variant(&mut self) -> Result<i32, String> {
        Ok(self.i32()? - 1)
    }
    pub fn count(&mut self) -> Result<usize, String> {
        usize::try_from(self.i32()?).map_err(|_| "negative count".to_string())
    }
    pub fn done(&self) -> bool {
        self.pos == self.buf.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn roundtrip() {
        let mut w = Writer::default();
        w.str("中").opt_str(None).opt_str(Some("x")).variant(2).u64(7).bool(true);
        let mut r = Reader::new(&w.0);
        assert_eq!(r.str().unwrap(), "中");
        assert_eq!(r.opt_str().unwrap(), None);
        assert_eq!(r.opt_str().unwrap().as_deref(), Some("x"));
        assert_eq!(r.variant().unwrap(), 2);
        assert_eq!(r.u64().unwrap(), 7);
        assert!(r.bool().unwrap());
        assert!(r.done());
    }
}
