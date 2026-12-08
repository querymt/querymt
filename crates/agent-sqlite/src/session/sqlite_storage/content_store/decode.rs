//! Typed decoding of stored rows that reference shared content (design D4).
//!
//! The reference path ([`super::resolve_rows`]) parses such a row into a
//! `serde_json::Value`, substitutes its references and deserializes the
//! value: two passes over the row and a tree of allocations. [`Decoder`]
//! deserializes the stored text once, straight into the target type, and
//! hands the content of each reference to the target in place of the
//! reference string.
//!
//! It is a fast path with an exact fallback: the reference path stays the
//! definition of what a stored row means, and [`Decoder::decode`] returns
//! `None` for a row it cannot decode the same way, which the caller then
//! decodes by the reference path. The decoder follows the positions the
//! reference path walks ([`super::walk`]): only `$.data` of the record, not
//! its protected members, the tool list member element by element, and every
//! string value (not map key) below the other members. A string outside
//! those positions is passed through unchanged, as the reference path leaves
//! it.
//!
//! The fallback check counts strings. Every string that starts with `U+001E`
//! appears in the stored text as `"\u001e` (serde_json writes the control
//! character as that escape, and SQLite's `json_set` keeps escapes as they
//! are); [`scan`] counts that pattern where its quote opens a string, and
//! skips it where the quote is escaped (`\"` followed by `U+001E` inside a
//! string, the quote preceded by an odd number of backslashes). The decoder
//! counts the strings it
//! resolved or unescaped. When the two counts differ, some string that starts
//! with `U+001E` was in a position the decoder passed through (a protected
//! member, a field the target ignores, a map key, ...), and the row takes the
//! reference path. A row whose decoding fails takes it too, so errors are
//! always the reference path's.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::fmt;

use serde::Deserialize;
use serde::de::{
    self, DeserializeOwned, DeserializeSeed, Deserializer, EnumAccess, MapAccess, SeqAccess,
    VariantAccess, Visitor,
};
use serde_json::Value;

use super::{BLOB_PREFIX, ContentError, ESC, JSON_PREFIX, PROTECTED, reference_id};

/// How a string that starts with `U+001E` opens in serialized JSON.
const ESCAPED_OPEN: &str = "\"\\u001e";

/// Counts the strings of `text` that start with `U+001E` (see the module
/// documentation) and adds one use to `uses` for each blob id such a string
/// names. Ids are an upper bound of the references: a protected member or a
/// map key of the reference form is counted too, which only costs fetching
/// its blob when it exists.
pub(super) fn scan(text: &str, uses: &mut HashMap<i64, usize>) -> usize {
    let mut count = 0;
    let mut from = 0;
    while let Some(found) = text[from..].find(ESCAPED_OPEN) {
        let at = from + found;
        from = at + ESCAPED_OPEN.len();
        // A quote after an odd number of backslashes is an escaped quote
        // inside a string, not the opening of one.
        let backslashes = text.as_bytes()[..at]
            .iter()
            .rev()
            .take_while(|&&byte| byte == b'\\')
            .count();
        if backslashes % 2 == 1 {
            continue;
        }
        count += 1;
        let rest = &text[from..];
        let digits = rest
            .strip_prefix(&BLOB_PREFIX[ESC.len_utf8()..])
            .or_else(|| rest.strip_prefix(&JSON_PREFIX[ESC.len_utf8()..]));
        if let Some(digits) = digits {
            let end = digits
                .bytes()
                .position(|byte| !byte.is_ascii_digit())
                .unwrap_or(digits.len());
            if let Ok(id) = digits[..end].parse::<i64>() {
                *uses.entry(id).or_default() += 1;
            }
        }
    }
    count
}

/// The position of the value being read, as the reference path sees it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Ctx {
    /// The record: only its `data` member is walked.
    Root,
    /// `$.data`: walked member by member when it is an object.
    Data,
    /// A walked value: each string in it is a text slot.
    Text,
    /// The tool list member of `$.data`: each element of an array is a tool
    /// slot; any other value is walked as text.
    ToolList,
    /// One element of the tool list.
    Tool,
    /// A map key of the record or of `$.data`: recorded, not changed.
    Key,
}

/// Shared content of one batch of rows and the state of the row being
/// decoded.
pub(super) struct Decoder {
    /// Content of every id [`scan`] found in the batch.
    blobs: RefCell<HashMap<i64, String>>,
    /// Uses of each id not decoded yet. The last use moves the content out
    /// of `blobs` instead of copying it. The counts are an upper bound, so a
    /// content is never moved out while a row still uses it.
    uses: RefCell<HashMap<i64, usize>>,
    /// The `$.data` member holding tool definitions in the current row.
    tool_key: Cell<Option<&'static str>>,
    /// Strings starting with `U+001E` resolved or unescaped in the current row.
    handled: Cell<usize>,
    /// The last map key read at the record or `$.data` level.
    key: RefCell<String>,
}

impl Decoder {
    pub(super) fn new(blobs: HashMap<i64, String>, uses: HashMap<i64, usize>) -> Self {
        Self {
            blobs: RefCell::new(blobs),
            uses: RefCell::new(uses),
            tool_key: Cell::new(None),
            handled: Cell::new(0),
            key: RefCell::new(String::new()),
        }
    }

    /// Decodes one stored text holding `escaped` strings that start with
    /// `U+001E` ([`scan`]), whose tool list member is `tool_key`. `None`
    /// when the row must be decoded by the reference path.
    pub(super) fn decode<T: DeserializeOwned>(
        &self,
        text: &str,
        tool_key: Option<&'static str>,
        escaped: usize,
    ) -> Option<T> {
        self.tool_key.set(tool_key);
        self.handled.set(0);
        let mut de = serde_json::Deserializer::from_str(text);
        let value = T::deserialize(Wrap {
            de: &mut de,
            ctx: Ctx::Root,
            cx: self,
        })
        .ok()?;
        de.end().ok()?;
        (self.handled.get() == escaped).then_some(value)
    }

    fn handled_one(&self) {
        self.handled.set(self.handled.get() + 1);
    }

    fn set_key(&self, key: &str) {
        let mut stored = self.key.borrow_mut();
        stored.clear();
        stored.push_str(key);
    }

    /// The position of the value of the last key read at the record level.
    fn record_member(&self) -> Option<Ctx> {
        (*self.key.borrow() == "data").then_some(Ctx::Data)
    }

    /// The position of the value of the last key read at the `$.data` level;
    /// `None` for a protected member, which is passed through.
    fn data_member(&self) -> Option<Ctx> {
        let key = self.key.borrow();
        if PROTECTED.contains(&key.as_str()) {
            None
        } else if Some(key.as_str()) == self.tool_key.get() {
            Some(Ctx::ToolList)
        } else {
            Some(Ctx::Text)
        }
    }

    /// One use of blob `id` as text: the content, moved out on its last use.
    fn take_text(&self, id: i64) -> Option<String> {
        let last = self.used(id);
        let mut blobs = self.blobs.borrow_mut();
        if last {
            blobs.remove(&id)
        } else {
            blobs.get(&id).cloned()
        }
    }

    /// Counts one use of `id`; whether it was the last one.
    fn used(&self, id: i64) -> bool {
        match self.uses.borrow_mut().get_mut(&id) {
            Some(left) => {
                *left = left.saturating_sub(1);
                *left == 0
            }
            None => false,
        }
    }

    /// The text slot string `text`, which starts with `U+001E`: the content
    /// of the blob it references, or the string without its escape.
    fn text_slot<'de, V: Visitor<'de>, E: de::Error>(
        &self,
        visitor: V,
        text: &str,
    ) -> Result<V::Value, E> {
        if text.starts_with(BLOB_PREFIX) {
            let id = reference_id(text, BLOB_PREFIX).map_err(E::custom)?;
            let content = self
                .take_text(id)
                .ok_or_else(|| E::custom(ContentError::MissingBlob(id)))?;
            self.handled_one();
            visitor.visit_string(content)
        } else {
            self.handled_one();
            visitor.visit_str(&text[ESC.len_utf8()..])
        }
    }

    /// A tool slot element: the definition it references, parsed, or the
    /// element itself when it is not a reference.
    fn tool_slot<E: de::Error>(&self, element: Value) -> Result<Value, E> {
        let Value::String(text) = &element else {
            return Ok(element);
        };
        if !text.starts_with(JSON_PREFIX) {
            return Ok(element);
        }
        let id = reference_id(text, JSON_PREFIX).map_err(E::custom)?;
        let definition = {
            let blobs = self.blobs.borrow();
            let content = blobs
                .get(&id)
                .ok_or_else(|| E::custom(ContentError::MissingBlob(id)))?;
            serde_json::from_str::<Value>(content).map_err(E::custom)?
        };
        if self.used(id) {
            self.blobs.borrow_mut().remove(&id);
        }
        self.handled_one();
        Ok(definition)
    }
}

/// A deserializer at a known position.
struct Wrap<'c, D> {
    de: D,
    ctx: Ctx,
    cx: &'c Decoder,
}

/// Forwards `deserialize_*` methods: a tool slot is read whole and replaced
/// by its definition; every other position forwards to the inner
/// deserializer with a visitor that knows the position.
macro_rules! forward_positioned {
    ($($method:ident($($arg:ident: $ty:ty),*);)*) => {$(
        fn $method<V: Visitor<'de>>(
            self,
            $($arg: $ty,)*
            visitor: V,
        ) -> Result<V::Value, D::Error> {
            if self.ctx == Ctx::Tool {
                let element = self.cx.tool_slot::<D::Error>(Value::deserialize(self.de)?)?;
                return element
                    .$method($($arg,)* visitor)
                    .map_err(de::Error::custom);
            }
            self.de.$method($($arg,)* WrapVisitor {
                inner: visitor,
                ctx: self.ctx,
                cx: self.cx,
            })
        }
    )*};
}

impl<'de, D: Deserializer<'de>> Deserializer<'de> for Wrap<'_, D> {
    type Error = D::Error;

    forward_positioned! {
        deserialize_any();
        deserialize_bool();
        deserialize_i8();
        deserialize_i16();
        deserialize_i32();
        deserialize_i64();
        deserialize_i128();
        deserialize_u8();
        deserialize_u16();
        deserialize_u32();
        deserialize_u64();
        deserialize_u128();
        deserialize_f32();
        deserialize_f64();
        deserialize_char();
        deserialize_str();
        deserialize_string();
        deserialize_bytes();
        deserialize_byte_buf();
        deserialize_option();
        deserialize_unit();
        deserialize_unit_struct(name: &'static str);
        deserialize_newtype_struct(name: &'static str);
        deserialize_seq();
        deserialize_tuple(len: usize);
        deserialize_tuple_struct(name: &'static str, len: usize);
        deserialize_map();
        deserialize_struct(name: &'static str, fields: &'static [&'static str]);
        deserialize_enum(name: &'static str, variants: &'static [&'static str]);
        deserialize_identifier();
    }

    /// A skipped value is not walked; a string in it that starts with
    /// `U+001E` makes the row take the reference path.
    fn deserialize_ignored_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, D::Error> {
        self.de.deserialize_ignored_any(visitor)
    }

    fn is_human_readable(&self) -> bool {
        self.de.is_human_readable()
    }
}

/// A visitor at a known position: resolves or unescapes text slot strings,
/// records keys, and carries the position into nested values.
struct WrapVisitor<'c, V> {
    inner: V,
    ctx: Ctx,
    cx: &'c Decoder,
}

impl<V> WrapVisitor<'_, V> {
    fn is_slot(&self, text: &str) -> bool {
        matches!(self.ctx, Ctx::Text | Ctx::ToolList) && text.starts_with(ESC)
    }

    fn record_key(&self, text: &str) {
        if self.ctx == Ctx::Key {
            self.cx.set_key(text);
        }
    }
}

impl<'c, V> WrapVisitor<'c, V> {
    /// The inner visitor, and a deserializer at this visitor's position.
    fn nested<D>(self, de: D) -> (V, Wrap<'c, D>) {
        let wrap = Wrap {
            de,
            ctx: self.ctx,
            cx: self.cx,
        };
        (self.inner, wrap)
    }
}

macro_rules! forward_scalars {
    ($($method:ident($ty:ty);)*) => {$(
        fn $method<E: de::Error>(self, value: $ty) -> Result<V::Value, E> {
            self.inner.$method(value)
        }
    )*};
}

impl<'de, V: Visitor<'de>> Visitor<'de> for WrapVisitor<'_, V> {
    type Value = V::Value;

    fn expecting(&self, formatter: &mut fmt::Formatter) -> fmt::Result {
        self.inner.expecting(formatter)
    }

    forward_scalars! {
        visit_bool(bool);
        visit_i8(i8);
        visit_i16(i16);
        visit_i32(i32);
        visit_i64(i64);
        visit_i128(i128);
        visit_u8(u8);
        visit_u16(u16);
        visit_u32(u32);
        visit_u64(u64);
        visit_u128(u128);
        visit_f32(f32);
        visit_f64(f64);
        visit_char(char);
        visit_bytes(&[u8]);
        visit_borrowed_bytes(&'de [u8]);
        visit_byte_buf(Vec<u8>);
    }

    fn visit_str<E: de::Error>(self, value: &str) -> Result<V::Value, E> {
        if self.is_slot(value) {
            return self.cx.text_slot(self.inner, value);
        }
        self.record_key(value);
        self.inner.visit_str(value)
    }

    fn visit_borrowed_str<E: de::Error>(self, value: &'de str) -> Result<V::Value, E> {
        if self.is_slot(value) {
            return self.cx.text_slot(self.inner, value);
        }
        self.record_key(value);
        self.inner.visit_borrowed_str(value)
    }

    fn visit_string<E: de::Error>(self, value: String) -> Result<V::Value, E> {
        if self.is_slot(&value) {
            return self.cx.text_slot(self.inner, &value);
        }
        self.record_key(&value);
        self.inner.visit_string(value)
    }

    fn visit_none<E: de::Error>(self) -> Result<V::Value, E> {
        self.inner.visit_none()
    }

    fn visit_unit<E: de::Error>(self) -> Result<V::Value, E> {
        self.inner.visit_unit()
    }

    fn visit_some<D: Deserializer<'de>>(self, de: D) -> Result<V::Value, D::Error> {
        let (inner, de) = self.nested(de);
        inner.visit_some(de)
    }

    fn visit_newtype_struct<D: Deserializer<'de>>(self, de: D) -> Result<V::Value, D::Error> {
        let (inner, de) = self.nested(de);
        inner.visit_newtype_struct(de)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<V::Value, A::Error> {
        let element = match self.ctx {
            Ctx::Text => Ctx::Text,
            Ctx::ToolList => Ctx::Tool,
            // An array as the record, as `$.data` or as a key is not walked.
            Ctx::Root | Ctx::Data | Ctx::Tool | Ctx::Key => return self.inner.visit_seq(seq),
        };
        self.inner.visit_seq(WrapSeq {
            seq,
            element,
            cx: self.cx,
        })
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<V::Value, A::Error> {
        let level = match self.ctx {
            Ctx::Root => Ctx::Root,
            Ctx::Data => Ctx::Data,
            Ctx::Text | Ctx::ToolList => Ctx::Text,
            Ctx::Tool | Ctx::Key => return self.inner.visit_map(map),
        };
        self.inner.visit_map(WrapMap {
            map,
            level,
            cx: self.cx,
        })
    }

    fn visit_enum<A: EnumAccess<'de>>(self, data: A) -> Result<V::Value, A::Error> {
        let level = match self.ctx {
            // `{"variant": content}` as `$.data` is a member named like the
            // variant.
            Ctx::Data => Ctx::Data,
            Ctx::Text | Ctx::ToolList => Ctx::Text,
            Ctx::Root | Ctx::Tool | Ctx::Key => return self.inner.visit_enum(data),
        };
        self.inner.visit_enum(WrapEnum {
            data,
            level,
            cx: self.cx,
        })
    }
}

/// A seed whose value is at a known position.
struct WrapSeed<'c, S> {
    seed: S,
    ctx: Ctx,
    cx: &'c Decoder,
}

impl<'de, S: DeserializeSeed<'de>> DeserializeSeed<'de> for WrapSeed<'_, S> {
    type Value = S::Value;

    fn deserialize<D: Deserializer<'de>>(self, de: D) -> Result<S::Value, D::Error> {
        self.seed.deserialize(Wrap {
            de,
            ctx: self.ctx,
            cx: self.cx,
        })
    }
}

/// An array whose elements are at one position.
struct WrapSeq<'c, A> {
    seq: A,
    element: Ctx,
    cx: &'c Decoder,
}

impl<'de, A: SeqAccess<'de>> SeqAccess<'de> for WrapSeq<'_, A> {
    type Error = A::Error;

    fn next_element_seed<S: DeserializeSeed<'de>>(
        &mut self,
        seed: S,
    ) -> Result<Option<S::Value>, A::Error> {
        self.seq.next_element_seed(WrapSeed {
            seed,
            ctx: self.element,
            cx: self.cx,
        })
    }

    fn size_hint(&self) -> Option<usize> {
        self.seq.size_hint()
    }
}

/// An object at the record level (`Root`), the `$.data` level (`Data`) or
/// inside a walked value (`Text`). At the first two levels each member's
/// position depends on its key.
struct WrapMap<'c, A> {
    map: A,
    level: Ctx,
    cx: &'c Decoder,
}

impl<'de, A: MapAccess<'de>> MapAccess<'de> for WrapMap<'_, A> {
    type Error = A::Error;

    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, A::Error> {
        if self.level == Ctx::Text {
            return self.map.next_key_seed(seed);
        }
        self.cx.key.borrow_mut().clear();
        self.map.next_key_seed(WrapSeed {
            seed,
            ctx: Ctx::Key,
            cx: self.cx,
        })
    }

    fn next_value_seed<S: DeserializeSeed<'de>>(&mut self, seed: S) -> Result<S::Value, A::Error> {
        let ctx = match self.level {
            Ctx::Root => self.cx.record_member(),
            Ctx::Data => self.cx.data_member(),
            _ => Some(Ctx::Text),
        };
        match ctx {
            Some(ctx) => self.map.next_value_seed(WrapSeed {
                seed,
                ctx,
                cx: self.cx,
            }),
            None => self.map.next_value_seed(seed),
        }
    }

    fn size_hint(&self) -> Option<usize> {
        self.map.size_hint()
    }
}

/// An enum at the `$.data` level (its variant names the member) or inside a
/// walked value.
struct WrapEnum<'c, A> {
    data: A,
    level: Ctx,
    cx: &'c Decoder,
}

impl<'c, 'de, A: EnumAccess<'de>> EnumAccess<'de> for WrapEnum<'c, A> {
    type Error = A::Error;
    type Variant = WrapVariant<'c, A::Variant>;

    fn variant_seed<S: DeserializeSeed<'de>>(
        self,
        seed: S,
    ) -> Result<(S::Value, Self::Variant), A::Error> {
        let (value, access, ctx) = if self.level == Ctx::Data {
            self.cx.key.borrow_mut().clear();
            let (value, access) = self.data.variant_seed(WrapSeed {
                seed,
                ctx: Ctx::Key,
                cx: self.cx,
            })?;
            (value, access, self.cx.data_member())
        } else {
            let (value, access) = self.data.variant_seed(seed)?;
            (value, access, Some(Ctx::Text))
        };
        Ok((
            value,
            WrapVariant {
                access,
                ctx,
                cx: self.cx,
            },
        ))
    }
}

/// The content of an enum variant at a known position (`None`: passed
/// through).
struct WrapVariant<'c, A> {
    access: A,
    ctx: Option<Ctx>,
    cx: &'c Decoder,
}

impl<'de, A: VariantAccess<'de>> VariantAccess<'de> for WrapVariant<'_, A> {
    type Error = A::Error;

    fn unit_variant(self) -> Result<(), A::Error> {
        self.access.unit_variant()
    }

    fn newtype_variant_seed<S: DeserializeSeed<'de>>(self, seed: S) -> Result<S::Value, A::Error> {
        match self.ctx {
            Some(ctx) => self.access.newtype_variant_seed(WrapSeed {
                seed,
                ctx,
                cx: self.cx,
            }),
            None => self.access.newtype_variant_seed(seed),
        }
    }

    fn tuple_variant<V: Visitor<'de>>(self, len: usize, visitor: V) -> Result<V::Value, A::Error> {
        match self.ctx {
            Some(ctx) => self.access.tuple_variant(
                len,
                WrapVisitor {
                    inner: visitor,
                    ctx,
                    cx: self.cx,
                },
            ),
            None => self.access.tuple_variant(len, visitor),
        }
    }

    fn struct_variant<V: Visitor<'de>>(
        self,
        fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, A::Error> {
        match self.ctx {
            Some(ctx) => self.access.struct_variant(
                fields,
                WrapVisitor {
                    inner: visitor,
                    ctx,
                    cx: self.cx,
                },
            ),
            None => self.access.struct_variant(fields, visitor),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scan_counts_only_opening_quotes() {
        let mut uses = HashMap::new();
        // A reference, an escaped short text, and inside a short literal an
        // escaped quote followed by a reference look-alike.
        let text = r#"{"a":"\u001eqmt-blob:7","b":"\u001e\u001eshort","c":"x\"\u001eqmt-blob:9"}"#;
        assert_eq!(scan(text, &mut uses), 2);
        assert_eq!(uses, HashMap::from([(7, 1)]));

        // An escaped backslash before a quote leaves the quote unescaped.
        let mut uses = HashMap::new();
        let text = r#"["x\\","\u001eqmt-json:3"]"#;
        assert_eq!(scan(text, &mut uses), 1);
        assert_eq!(uses, HashMap::from([(3, 1)]));
    }
}
