//! A small binary form for the facts of one file, written as text so that it
//! can sit in the JSON cache. A number takes one byte for each 7 bits, and
//! three bytes become four characters.

/// A value with a packed form.
pub trait Pack: Sized {
    fn put(&self, out: &mut Vec<u8>);
    /// Gives `None` when the bytes do not hold the value.
    fn get(r: &mut Reader) -> Option<Self>;
}

/// Reads packed bytes from the front.
pub struct Reader<'a>(&'a [u8]);

impl Reader<'_> {
    fn byte(&mut self) -> Option<u8> {
        let (first, rest) = self.0.split_first()?;
        self.0 = rest;
        Some(*first)
    }
}

impl Pack for u32 {
    fn put(&self, out: &mut Vec<u8>) {
        let mut v = *self;
        while v >= 0x80 {
            out.push(v as u8 | 0x80);
            v >>= 7;
        }
        out.push(v as u8);
    }

    fn get(r: &mut Reader) -> Option<Self> {
        let mut v: u32 = 0;
        for shift in (0..35).step_by(7) {
            let b = r.byte()?;
            v |= u32::from(b & 0x7f).checked_shl(shift)?;
            if b < 0x80 {
                return Some(v);
            }
        }
        None
    }
}

impl Pack for bool {
    fn put(&self, out: &mut Vec<u8>) {
        out.push(u8::from(*self));
    }

    fn get(r: &mut Reader) -> Option<Self> {
        Some(r.byte()? != 0)
    }
}

impl Pack for String {
    fn put(&self, out: &mut Vec<u8>) {
        (self.len() as u32).put(out);
        out.extend_from_slice(self.as_bytes());
    }

    fn get(r: &mut Reader) -> Option<Self> {
        let n = u32::get(r)? as usize;
        let (head, rest) = r.0.split_at_checked(n)?;
        r.0 = rest;
        String::from_utf8(head.to_vec()).ok()
    }
}

impl<T: Pack> Pack for Vec<T> {
    fn put(&self, out: &mut Vec<u8>) {
        (self.len() as u32).put(out);
        for x in self {
            x.put(out);
        }
    }

    fn get(r: &mut Reader) -> Option<Self> {
        let n = u32::get(r)? as usize;
        // Each item takes one byte at least, so a bad count stops here.
        if n > r.0.len() {
            return None;
        }
        (0..n).map(|_| T::get(r)).collect()
    }
}

impl<T: Pack> Pack for Option<T> {
    fn put(&self, out: &mut Vec<u8>) {
        self.is_some().put(out);
        if let Some(x) = self {
            x.put(out);
        }
    }

    fn get(r: &mut Reader) -> Option<Self> {
        Some(if bool::get(r)? {
            Some(T::get(r)?)
        } else {
            None
        })
    }
}

impl<A: Pack, B: Pack> Pack for (A, B) {
    fn put(&self, out: &mut Vec<u8>) {
        self.0.put(out);
        self.1.put(out);
    }

    fn get(r: &mut Reader) -> Option<Self> {
        Some((A::get(r)?, B::get(r)?))
    }
}

/// Implements `Pack` for a struct, field by field.
macro_rules! pack_struct {
    ($t:ident { $($f:ident),* }) => {
        impl Pack for $t {
            fn put(&self, out: &mut Vec<u8>) {
                $(self.$f.put(out);)*
            }
            fn get(r: &mut Reader) -> Option<Self> {
                Some(Self { $($f: Pack::get(r)?),* })
            }
        }
    };
}

/// Implements `Pack` for an enum: the number of the variant, then its values.
macro_rules! pack_enum {
    ($t:ident { $($n:literal => $v:ident $(($($a:ident),*))?),* }) => {
        impl Pack for $t {
            fn put(&self, out: &mut Vec<u8>) {
                match self {
                    $(Self::$v $(($($a),*))? => {
                        let tag: u32 = $n;
                        tag.put(out);
                        $($($a.put(out);)*)?
                    })*
                }
            }
            fn get(r: &mut Reader) -> Option<Self> {
                Some(match u32::get(r)? {
                    $($n => Self::$v $(($({ let $a = Pack::get(r)?; $a }),*))?,)*
                    _ => return None,
                })
            }
        }
    };
}

pub(crate) use {pack_enum, pack_struct};

const CHARS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

/// Packs `value` as text.
pub fn to_text<T: Pack>(value: &T) -> String {
    let mut bytes = Vec::new();
    value.put(&mut bytes);
    let mut out = String::with_capacity(bytes.len() * 4 / 3 + 4);
    for chunk in bytes.chunks(3) {
        let mut v = 0u32;
        for i in 0..3 {
            v = v << 8 | u32::from(chunk.get(i).copied().unwrap_or(0));
        }
        for i in 0..=chunk.len() {
            out.push(char::from(CHARS[(v >> (18 - 6 * i)) as usize & 63]));
        }
    }
    out
}

/// Reads a value back. Gives `None` when the text is not one packed `T`.
pub fn from_text<T: Pack>(text: &str) -> Option<T> {
    let mut bytes = Vec::with_capacity(text.len() * 3 / 4);
    for chunk in text.as_bytes().chunks(4) {
        let mut v = 0u32;
        for i in 0..4 {
            let six = match chunk.get(i) {
                None => 0,
                Some(c @ b'A'..=b'Z') => c - b'A',
                Some(c @ b'a'..=b'z') => c - b'a' + 26,
                Some(c @ b'0'..=b'9') => c - b'0' + 52,
                Some(b'-') => 62,
                Some(b'_') => 63,
                Some(_) => return None,
            };
            v = v << 6 | u32::from(six);
        }
        let n = chunk.len().checked_sub(1)?;
        bytes.extend_from_slice(&v.to_be_bytes()[1..=n]);
    }
    let mut r = Reader(&bytes);
    let value = T::get(&mut r)?;
    r.0.is_empty().then_some(value)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_strings_and_lists_survive_a_round_trip() {
        let v: Vec<(u32, String)> = [0, 127, 128, 300_000, u32::MAX]
            .iter()
            .map(|n| (*n, format!("é{n}")))
            .collect();
        for cut in 0..=v.len() {
            let part = v[..cut].to_vec();
            assert_eq!(from_text::<Vec<(u32, String)>>(&to_text(&part)), Some(part));
        }
    }

    #[test]
    fn a_damaged_text_gives_no_value() {
        let text = to_text(&vec![1u32, 2, 3]);
        assert_eq!(from_text::<Vec<u32>>(&text[..text.len() - 1]), None);
        assert_eq!(from_text::<Vec<u32>>(&format!("{text}AAAA")), None);
        assert_eq!(from_text::<Vec<u32>>("@@@@"), None);
        assert_eq!(from_text::<Vec<u32>>(""), None);
    }
}
