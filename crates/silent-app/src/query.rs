use std::collections::HashMap;
use std::ops::Deref;

use serde::de::value::{Error as ValueError, StrDeserializer};
use serde::de::{self, DeserializeOwned, Deserializer, MapAccess, Visitor};

use crate::error::AppError;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Query<T>(pub T);

impl<T> Query<T> {
    pub fn new(value: T) -> Self {
        Self(value)
    }

    pub fn into_inner(self) -> T {
        self.0
    }
}

impl<T> From<T> for Query<T> {
    fn from(value: T) -> Self {
        Self(value)
    }
}

impl<T> Deref for Query<T> {
    type Target = T;

    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl<T> Query<T>
where
    T: DeserializeOwned,
{
    pub(crate) fn from_map(map: &HashMap<String, String>) -> Result<Self, AppError> {
        let entries: Vec<(&str, &str)> = map
            .iter()
            .map(|(key, value)| (key.as_str(), value.as_str()))
            .collect();
        T::deserialize(QueryDeserializer { entries })
            .map(Self)
            .map_err(|error| AppError::bad_request(format!("invalid query string: {error}")))
    }
}

struct QueryDeserializer<'a> {
    entries: Vec<(&'a str, &'a str)>,
}

impl<'de, 'a> Deserializer<'de> for QueryDeserializer<'a> {
    type Error = ValueError;

    fn deserialize_any<V>(self, visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        visitor.visit_map(QueryMapAccess {
            entries: self.entries.into_iter(),
            value: None,
        })
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
        bytes byte_buf option unit unit_struct newtype_struct seq tuple tuple_struct
        map struct enum identifier ignored_any
    }
}

struct QueryMapAccess<'a> {
    entries: std::vec::IntoIter<(&'a str, &'a str)>,
    value: Option<&'a str>,
}

impl<'de, 'a> MapAccess<'de> for QueryMapAccess<'a> {
    type Error = ValueError;

    fn next_key_seed<K>(&mut self, seed: K) -> Result<Option<K::Value>, Self::Error>
    where
        K: de::DeserializeSeed<'de>,
    {
        match self.entries.next() {
            Some((key, value)) => {
                self.value = Some(value);
                seed.deserialize(StrDeserializer::<ValueError>::new(key))
                    .map(Some)
            }
            None => Ok(None),
        }
    }

    fn next_value_seed<V>(&mut self, seed: V) -> Result<V::Value, Self::Error>
    where
        V: de::DeserializeSeed<'de>,
    {
        let value = self.value.take().unwrap_or_default();
        seed.deserialize(QueryValueDeserializer { value })
    }

    fn size_hint(&self) -> Option<usize> {
        Some(self.entries.len())
    }
}

struct QueryValueDeserializer<'a> {
    value: &'a str,
}

impl<'de, 'a> Deserializer<'de> for QueryValueDeserializer<'a> {
    type Error = ValueError;

    fn deserialize_any<V>(self, visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        visitor.visit_str(self.value)
    }

    fn deserialize_bool<V>(self, visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        match self.value {
            "true" | "1" => visitor.visit_bool(true),
            "false" | "0" => visitor.visit_bool(false),
            other => Err(de::Error::custom(format!(
                "invalid boolean value `{other}`"
            ))),
        }
    }

    fn deserialize_i8<V>(self, visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        self.parse_number::<V, i8>(visitor)
    }

    fn deserialize_i16<V>(self, visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        self.parse_number::<V, i16>(visitor)
    }

    fn deserialize_i32<V>(self, visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        self.parse_number::<V, i32>(visitor)
    }

    fn deserialize_i64<V>(self, visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        self.parse_number::<V, i64>(visitor)
    }

    fn deserialize_i128<V>(self, visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        self.parse_number::<V, i128>(visitor)
    }

    fn deserialize_u8<V>(self, visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        self.parse_number::<V, u8>(visitor)
    }

    fn deserialize_u16<V>(self, visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        self.parse_number::<V, u16>(visitor)
    }

    fn deserialize_u32<V>(self, visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        self.parse_number::<V, u32>(visitor)
    }

    fn deserialize_u64<V>(self, visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        self.parse_number::<V, u64>(visitor)
    }

    fn deserialize_u128<V>(self, visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        self.parse_number::<V, u128>(visitor)
    }

    fn deserialize_f32<V>(self, visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        self.parse_number::<V, f32>(visitor)
    }

    fn deserialize_f64<V>(self, visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        self.parse_number::<V, f64>(visitor)
    }

    fn deserialize_char<V>(self, visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        match self.value.chars().next() {
            Some(character) if self.value.chars().count() == 1 => visitor.visit_char(character),
            _ => Err(de::Error::custom("invalid character value")),
        }
    }

    fn deserialize_str<V>(self, visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        visitor.visit_str(self.value)
    }

    fn deserialize_string<V>(self, visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        visitor.visit_string(self.value.to_owned())
    }

    fn deserialize_bytes<V>(self, visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        visitor.visit_bytes(self.value.as_bytes())
    }

    fn deserialize_option<V>(self, visitor: V) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        if self.value.is_empty() {
            visitor.visit_none()
        } else {
            visitor.visit_some(self)
        }
    }

    fn deserialize_newtype_struct<V>(
        self,
        _name: &'static str,
        visitor: V,
    ) -> Result<V::Value, Self::Error>
    where
        V: Visitor<'de>,
    {
        visitor.visit_newtype_struct(self)
    }

    serde::forward_to_deserialize_any! {
        byte_buf unit unit_struct seq tuple tuple_struct map struct enum identifier ignored_any
    }
}

impl<'de, 'a> QueryValueDeserializer<'a> {
    fn parse_number<V, T>(self, visitor: V) -> Result<V::Value, ValueError>
    where
        V: Visitor<'de>,
        T: std::str::FromStr,
        T::Err: std::fmt::Display,
        T: QueryNumber<'de, V>,
    {
        match self.value.parse::<T>() {
            Ok(number) => number.visit(visitor),
            Err(error) => Err(de::Error::custom(error)),
        }
    }
}

trait QueryNumber<'de, V: Visitor<'de>> {
    fn visit(self, visitor: V) -> Result<V::Value, ValueError>;
}

macro_rules! query_number {
    ($type:ty, $method:ident) => {
        impl<'de, V> QueryNumber<'de, V> for $type
        where
            V: Visitor<'de>,
        {
            fn visit(self, visitor: V) -> Result<V::Value, ValueError> {
                visitor.$method(self)
            }
        }
    };
}

query_number!(i8, visit_i8);
query_number!(i16, visit_i16);
query_number!(i32, visit_i32);
query_number!(i64, visit_i64);
query_number!(i128, visit_i128);
query_number!(u8, visit_u8);
query_number!(u16, visit_u16);
query_number!(u32, visit_u32);
query_number!(u64, visit_u64);
query_number!(u128, visit_u128);
query_number!(f32, visit_f32);
query_number!(f64, visit_f64);
