//! Offline ClickHouse RowBinary encode/decode for unit tests and the
//! `test-hooks` encoder of the e2e harness (no network).
//!
//! Mirrors the clickhouse crate's RowBinary layout so Map key order and
//! checkpoint wire bytes can be asserted without a live server. The upstream
//! `serialize_row_binary` / `deserialize_row` helpers are crate-private.

use serde::de::DeserializeOwned;
use serde::{
    Deserialize, Serialize,
    de::{self, DeserializeSeed, MapAccess, SeqAccess, Visitor},
    ser::{self, SerializeMap, SerializeSeq, SerializeStruct, SerializeTuple},
};
use std::fmt;

#[derive(Debug)]
pub(crate) struct RowBinaryError(String);

impl std::fmt::Display for RowBinaryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for RowBinaryError {}

impl ser::Error for RowBinaryError {
    fn custom<T: fmt::Display>(msg: T) -> Self {
        Self(msg.to_string())
    }
}

impl de::Error for RowBinaryError {
    fn custom<T: fmt::Display>(msg: T) -> Self {
        Self(msg.to_string())
    }
}

pub(crate) fn encode<T: Serialize>(value: &T) -> Result<Vec<u8>, RowBinaryError> {
    let mut buf = Vec::new();
    value.serialize(&mut RowBinarySerializer { buf: &mut buf })?;
    Ok(buf)
}

pub(crate) fn decode<'de, T: Deserialize<'de>>(bytes: &'de [u8]) -> Result<T, RowBinaryError> {
    let mut de = RowBinaryDeserializer { input: bytes };
    let value = T::deserialize(&mut de)?;
    if !de.input.is_empty() {
        return Err(RowBinaryError(format!(
            "{} trailing RowBinary bytes",
            de.input.len()
        )));
    }
    Ok(value)
}

#[allow(dead_code)] // used by checkpoint tests via type inference on owned values
pub(crate) fn decode_owned<T: DeserializeOwned>(bytes: &[u8]) -> Result<T, RowBinaryError> {
    decode(bytes)
}

fn put_leb128(buf: &mut Vec<u8>, mut value: u64) {
    loop {
        let mut byte = (value & 0x7f) as u8;
        value >>= 7;
        if value != 0 {
            byte |= 0x80;
        }
        buf.push(byte);
        if value == 0 {
            break;
        }
    }
}

fn get_leb128(input: &mut &[u8]) -> Result<u64, RowBinaryError> {
    let mut value = 0u64;
    let mut shift = 0u32;
    loop {
        if input.is_empty() {
            return Err(RowBinaryError("truncated LEB128".into()));
        }
        let byte = input[0];
        *input = &input[1..];
        let payload = u64::from(byte & 0x7f);
        if shift == 63 && (payload > 1 || byte & 0x80 != 0) {
            return Err(RowBinaryError("LEB128 overflows u64".into()));
        }
        value |= payload << shift;
        if byte & 0x80 == 0 {
            return Ok(value);
        }
        shift += 7;
    }
}

fn take<'a>(input: &mut &'a [u8], n: usize) -> Result<&'a [u8], RowBinaryError> {
    if input.len() < n {
        return Err(RowBinaryError(format!(
            "need {n} bytes, have {}",
            input.len()
        )));
    }
    let (head, tail) = input.split_at(n);
    *input = tail;
    Ok(head)
}

fn take_array<const N: usize>(input: &mut &[u8]) -> Result<[u8; N], RowBinaryError> {
    let mut bytes = [0; N];
    bytes.copy_from_slice(take(input, N)?);
    Ok(bytes)
}

struct RowBinarySerializer<'a> {
    buf: &'a mut Vec<u8>,
}

impl ser::Serializer for &mut RowBinarySerializer<'_> {
    type Ok = ();
    type Error = RowBinaryError;
    type SerializeSeq = Self;
    type SerializeTuple = Self;
    type SerializeTupleStruct = ser::Impossible<(), RowBinaryError>;
    type SerializeTupleVariant = ser::Impossible<(), RowBinaryError>;
    type SerializeMap = Self;
    type SerializeStruct = Self;
    type SerializeStructVariant = ser::Impossible<(), RowBinaryError>;

    fn is_human_readable(&self) -> bool {
        false
    }

    fn serialize_bool(self, v: bool) -> Result<(), RowBinaryError> {
        self.buf.push(u8::from(v));
        Ok(())
    }

    fn serialize_i8(self, v: i8) -> Result<(), RowBinaryError> {
        self.buf.push(v as u8);
        Ok(())
    }

    fn serialize_i16(self, v: i16) -> Result<(), RowBinaryError> {
        self.buf.extend_from_slice(&v.to_le_bytes());
        Ok(())
    }

    fn serialize_i32(self, v: i32) -> Result<(), RowBinaryError> {
        self.buf.extend_from_slice(&v.to_le_bytes());
        Ok(())
    }

    fn serialize_i64(self, v: i64) -> Result<(), RowBinaryError> {
        self.buf.extend_from_slice(&v.to_le_bytes());
        Ok(())
    }

    fn serialize_u8(self, v: u8) -> Result<(), RowBinaryError> {
        self.buf.push(v);
        Ok(())
    }

    fn serialize_u16(self, v: u16) -> Result<(), RowBinaryError> {
        self.buf.extend_from_slice(&v.to_le_bytes());
        Ok(())
    }

    fn serialize_u32(self, v: u32) -> Result<(), RowBinaryError> {
        self.buf.extend_from_slice(&v.to_le_bytes());
        Ok(())
    }

    fn serialize_u64(self, v: u64) -> Result<(), RowBinaryError> {
        self.buf.extend_from_slice(&v.to_le_bytes());
        Ok(())
    }

    fn serialize_f32(self, v: f32) -> Result<(), RowBinaryError> {
        self.buf.extend_from_slice(&v.to_le_bytes());
        Ok(())
    }

    fn serialize_f64(self, v: f64) -> Result<(), RowBinaryError> {
        self.buf.extend_from_slice(&v.to_le_bytes());
        Ok(())
    }

    fn serialize_char(self, _v: char) -> Result<(), RowBinaryError> {
        Err(RowBinaryError("char unsupported".into()))
    }

    fn serialize_str(self, v: &str) -> Result<(), RowBinaryError> {
        put_leb128(self.buf, v.len() as u64);
        self.buf.extend_from_slice(v.as_bytes());
        Ok(())
    }

    fn serialize_bytes(self, v: &[u8]) -> Result<(), RowBinaryError> {
        put_leb128(self.buf, v.len() as u64);
        self.buf.extend_from_slice(v);
        Ok(())
    }

    fn serialize_none(self) -> Result<(), RowBinaryError> {
        // ClickHouse Nullable: 1 = NULL
        self.buf.push(1);
        Ok(())
    }

    fn serialize_some<T: Serialize + ?Sized>(self, value: &T) -> Result<(), RowBinaryError> {
        self.buf.push(0);
        value.serialize(self)
    }

    fn serialize_unit(self) -> Result<(), RowBinaryError> {
        Err(RowBinaryError("unit unsupported".into()))
    }

    fn serialize_unit_struct(self, _name: &'static str) -> Result<(), RowBinaryError> {
        Err(RowBinaryError("unit struct unsupported".into()))
    }

    fn serialize_unit_variant(
        self,
        _name: &'static str,
        _variant_index: u32,
        _variant: &'static str,
    ) -> Result<(), RowBinaryError> {
        Err(RowBinaryError("unit variant unsupported".into()))
    }

    fn serialize_newtype_struct<T: Serialize + ?Sized>(
        self,
        _name: &'static str,
        value: &T,
    ) -> Result<(), RowBinaryError> {
        value.serialize(self)
    }

    fn serialize_newtype_variant<T: Serialize + ?Sized>(
        self,
        _name: &'static str,
        _variant_index: u32,
        _variant: &'static str,
        _value: &T,
    ) -> Result<(), RowBinaryError> {
        Err(RowBinaryError("newtype variant unsupported".into()))
    }

    fn serialize_seq(self, len: Option<usize>) -> Result<Self::SerializeSeq, RowBinaryError> {
        let len = len.ok_or_else(|| RowBinaryError("seq needs length".into()))?;
        put_leb128(self.buf, len as u64);
        Ok(self)
    }

    fn serialize_tuple(self, _len: usize) -> Result<Self::SerializeTuple, RowBinaryError> {
        Ok(self)
    }

    fn serialize_tuple_struct(
        self,
        _name: &'static str,
        _len: usize,
    ) -> Result<Self::SerializeTupleStruct, RowBinaryError> {
        Err(RowBinaryError("tuple struct unsupported".into()))
    }

    fn serialize_tuple_variant(
        self,
        _name: &'static str,
        _variant_index: u32,
        _variant: &'static str,
        _len: usize,
    ) -> Result<Self::SerializeTupleVariant, RowBinaryError> {
        Err(RowBinaryError("tuple variant unsupported".into()))
    }

    fn serialize_map(self, len: Option<usize>) -> Result<Self::SerializeMap, RowBinaryError> {
        let len = len.ok_or_else(|| RowBinaryError("map needs length".into()))?;
        put_leb128(self.buf, len as u64);
        Ok(self)
    }

    fn serialize_struct(
        self,
        _name: &'static str,
        _len: usize,
    ) -> Result<Self::SerializeStruct, RowBinaryError> {
        Ok(self)
    }

    fn serialize_struct_variant(
        self,
        _name: &'static str,
        _variant_index: u32,
        _variant: &'static str,
        _len: usize,
    ) -> Result<Self::SerializeStructVariant, RowBinaryError> {
        Err(RowBinaryError("struct variant unsupported".into()))
    }
}

impl SerializeSeq for &mut RowBinarySerializer<'_> {
    type Ok = ();
    type Error = RowBinaryError;

    fn serialize_element<T: Serialize + ?Sized>(
        &mut self,
        value: &T,
    ) -> Result<(), RowBinaryError> {
        value.serialize(&mut **self)
    }

    fn end(self) -> Result<(), RowBinaryError> {
        Ok(())
    }
}

impl SerializeTuple for &mut RowBinarySerializer<'_> {
    type Ok = ();
    type Error = RowBinaryError;

    fn serialize_element<T: Serialize + ?Sized>(
        &mut self,
        value: &T,
    ) -> Result<(), RowBinaryError> {
        value.serialize(&mut **self)
    }

    fn end(self) -> Result<(), RowBinaryError> {
        Ok(())
    }
}

impl SerializeMap for &mut RowBinarySerializer<'_> {
    type Ok = ();
    type Error = RowBinaryError;

    fn serialize_key<T: Serialize + ?Sized>(&mut self, key: &T) -> Result<(), RowBinaryError> {
        key.serialize(&mut **self)
    }

    fn serialize_value<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), RowBinaryError> {
        value.serialize(&mut **self)
    }

    fn end(self) -> Result<(), RowBinaryError> {
        Ok(())
    }
}

impl SerializeStruct for &mut RowBinarySerializer<'_> {
    type Ok = ();
    type Error = RowBinaryError;

    fn serialize_field<T: Serialize + ?Sized>(
        &mut self,
        _key: &'static str,
        value: &T,
    ) -> Result<(), RowBinaryError> {
        value.serialize(&mut **self)
    }

    fn end(self) -> Result<(), RowBinaryError> {
        Ok(())
    }
}

struct RowBinaryDeserializer<'de> {
    input: &'de [u8],
}

impl<'de> RowBinaryDeserializer<'de> {
    fn read_size(&mut self) -> Result<usize, RowBinaryError> {
        let n = get_leb128(&mut self.input)?;
        usize::try_from(n).map_err(|_| RowBinaryError("size too large".into()))
    }
}

impl<'de> de::Deserializer<'de> for &mut RowBinaryDeserializer<'de> {
    type Error = RowBinaryError;

    fn is_human_readable(&self) -> bool {
        false
    }

    fn deserialize_any<V: Visitor<'de>>(self, _visitor: V) -> Result<V::Value, RowBinaryError> {
        Err(RowBinaryError("deserialize_any unsupported".into()))
    }

    fn deserialize_bool<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, RowBinaryError> {
        let byte = take(&mut self.input, 1)?[0];
        visitor.visit_bool(byte != 0)
    }

    fn deserialize_i8<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, RowBinaryError> {
        visitor.visit_i8(take(&mut self.input, 1)?[0] as i8)
    }

    fn deserialize_i16<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, RowBinaryError> {
        let bytes: [u8; 2] = take_array(&mut self.input)?;
        visitor.visit_i16(i16::from_le_bytes(bytes))
    }

    fn deserialize_i32<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, RowBinaryError> {
        let bytes: [u8; 4] = take_array(&mut self.input)?;
        visitor.visit_i32(i32::from_le_bytes(bytes))
    }

    fn deserialize_i64<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, RowBinaryError> {
        let bytes: [u8; 8] = take_array(&mut self.input)?;
        visitor.visit_i64(i64::from_le_bytes(bytes))
    }

    fn deserialize_u8<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, RowBinaryError> {
        visitor.visit_u8(take(&mut self.input, 1)?[0])
    }

    fn deserialize_u16<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, RowBinaryError> {
        let bytes: [u8; 2] = take_array(&mut self.input)?;
        visitor.visit_u16(u16::from_le_bytes(bytes))
    }

    fn deserialize_u32<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, RowBinaryError> {
        let bytes: [u8; 4] = take_array(&mut self.input)?;
        visitor.visit_u32(u32::from_le_bytes(bytes))
    }

    fn deserialize_u64<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, RowBinaryError> {
        let bytes: [u8; 8] = take_array(&mut self.input)?;
        visitor.visit_u64(u64::from_le_bytes(bytes))
    }

    fn deserialize_f32<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, RowBinaryError> {
        let bytes: [u8; 4] = take_array(&mut self.input)?;
        visitor.visit_f32(f32::from_le_bytes(bytes))
    }

    fn deserialize_f64<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, RowBinaryError> {
        let bytes: [u8; 8] = take_array(&mut self.input)?;
        visitor.visit_f64(f64::from_le_bytes(bytes))
    }

    fn deserialize_char<V: Visitor<'de>>(self, _visitor: V) -> Result<V::Value, RowBinaryError> {
        Err(RowBinaryError("char unsupported".into()))
    }

    fn deserialize_str<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, RowBinaryError> {
        let len = self.read_size()?;
        let bytes = take(&mut self.input, len)?;
        let text = std::str::from_utf8(bytes).map_err(|e| RowBinaryError(e.to_string()))?;
        visitor.visit_borrowed_str(text)
    }

    fn deserialize_string<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, RowBinaryError> {
        let len = self.read_size()?;
        let bytes = take(&mut self.input, len)?;
        let text = std::str::from_utf8(bytes).map_err(|e| RowBinaryError(e.to_string()))?;
        visitor.visit_string(text.to_owned())
    }

    fn deserialize_bytes<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, RowBinaryError> {
        let len = self.read_size()?;
        visitor.visit_borrowed_bytes(take(&mut self.input, len)?)
    }

    fn deserialize_byte_buf<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, RowBinaryError> {
        let len = self.read_size()?;
        visitor.visit_byte_buf(take(&mut self.input, len)?.to_vec())
    }

    fn deserialize_option<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, RowBinaryError> {
        match take(&mut self.input, 1)?[0] {
            0 => visitor.visit_some(self),
            1 => visitor.visit_none(),
            other => Err(RowBinaryError(format!("bad nullable tag {other}"))),
        }
    }

    fn deserialize_unit<V: Visitor<'de>>(self, _visitor: V) -> Result<V::Value, RowBinaryError> {
        Err(RowBinaryError("unit unsupported".into()))
    }

    fn deserialize_unit_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _visitor: V,
    ) -> Result<V::Value, RowBinaryError> {
        Err(RowBinaryError("unit struct unsupported".into()))
    }

    fn deserialize_newtype_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, RowBinaryError> {
        visitor.visit_newtype_struct(self)
    }

    fn deserialize_seq<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, RowBinaryError> {
        let len = self.read_size()?;
        visitor.visit_seq(RowBinarySeq {
            de: self,
            remaining: len,
        })
    }

    fn deserialize_tuple<V: Visitor<'de>>(
        self,
        len: usize,
        visitor: V,
    ) -> Result<V::Value, RowBinaryError> {
        visitor.visit_seq(RowBinarySeq {
            de: self,
            remaining: len,
        })
    }

    fn deserialize_tuple_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        len: usize,
        visitor: V,
    ) -> Result<V::Value, RowBinaryError> {
        visitor.visit_seq(RowBinarySeq {
            de: self,
            remaining: len,
        })
    }

    fn deserialize_map<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, RowBinaryError> {
        let remaining = self.read_size()?;
        visitor.visit_map(RowBinaryMap {
            de: self,
            remaining,
        })
    }

    fn deserialize_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, RowBinaryError> {
        visitor.visit_seq(RowBinarySeq {
            de: self,
            remaining: fields.len(),
        })
    }

    fn deserialize_enum<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _variants: &'static [&'static str],
        _visitor: V,
    ) -> Result<V::Value, RowBinaryError> {
        Err(RowBinaryError("enum unsupported".into()))
    }

    fn deserialize_identifier<V: Visitor<'de>>(
        self,
        _visitor: V,
    ) -> Result<V::Value, RowBinaryError> {
        Err(RowBinaryError("identifier unsupported".into()))
    }

    fn deserialize_ignored_any<V: Visitor<'de>>(
        self,
        _visitor: V,
    ) -> Result<V::Value, RowBinaryError> {
        Err(RowBinaryError("ignored_any unsupported".into()))
    }
}

struct RowBinarySeq<'a, 'de> {
    de: &'a mut RowBinaryDeserializer<'de>,
    remaining: usize,
}

impl<'de> SeqAccess<'de> for RowBinarySeq<'_, 'de> {
    type Error = RowBinaryError;

    fn next_element_seed<T: DeserializeSeed<'de>>(
        &mut self,
        seed: T,
    ) -> Result<Option<T::Value>, RowBinaryError> {
        if self.remaining == 0 {
            return Ok(None);
        }
        self.remaining -= 1;
        seed.deserialize(&mut *self.de).map(Some)
    }

    fn size_hint(&self) -> Option<usize> {
        Some(self.remaining)
    }
}

struct RowBinaryMap<'a, 'de> {
    de: &'a mut RowBinaryDeserializer<'de>,
    remaining: usize,
}

impl<'de> MapAccess<'de> for RowBinaryMap<'_, 'de> {
    type Error = RowBinaryError;

    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, RowBinaryError> {
        if self.remaining == 0 {
            return Ok(None);
        }
        self.remaining -= 1;
        seed.deserialize(&mut *self.de).map(Some)
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(
        &mut self,
        seed: V,
    ) -> Result<V::Value, RowBinaryError> {
        seed.deserialize(&mut *self.de)
    }

    fn size_hint(&self) -> Option<usize> {
        Some(self.remaining)
    }
}
