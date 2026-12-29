//! Selective JSON decoding for the guest and its native comparison tests.
use serde::{
    Deserialize, Deserializer,
    de::{MapAccess, SeqAccess, Visitor, value::MapAccessDeserializer},
};
use std::{borrow::Cow, fmt};

/// serde_json's IgnoredAny accepts invalid UTF-8, lone surrogates, overflowing
/// numbers and deeper nesting. Visit discarded values to retain Value's validation.
#[derive(Default)]
pub(super) struct Discard;

impl<'de> Visitor<'de> for Discard {
    type Value = Self;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("JSON")
    }
    fn visit_unit<E>(self) -> Result<Self, E> {
        Ok(self)
    }
    fn visit_bool<E>(self, _: bool) -> Result<Self, E> {
        Ok(self)
    }
    fn visit_i64<E>(self, _: i64) -> Result<Self, E> {
        Ok(self)
    }
    fn visit_u64<E>(self, _: u64) -> Result<Self, E> {
        Ok(self)
    }
    fn visit_f64<E>(self, _: f64) -> Result<Self, E> {
        Ok(self)
    }
    fn visit_str<E>(self, _: &str) -> Result<Self, E> {
        Ok(self)
    }
    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self, M::Error> {
        while map.next_entry::<Self, Self>()?.is_some() {}
        Ok(self)
    }
    fn visit_seq<S: SeqAccess<'de>>(self, mut seq: S) -> Result<Self, S::Error> {
        while seq.next_element::<Self>()?.is_some() {}
        Ok(self)
    }
}

impl<'de> Deserialize<'de> for Discard {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(Self)
    }
}

#[derive(Default)]
pub(super) struct Count(pub usize);

pub(super) trait Elements<'de>: Sized {
    fn read<S: SeqAccess<'de>>(seq: S) -> Result<Self, S::Error>;
}
impl<'de> Elements<'de> for Count {
    fn read<S: SeqAccess<'de>>(mut seq: S) -> Result<Self, S::Error> {
        let mut count = 0;
        while seq.next_element::<Discard>()?.is_some() {
            count += 1;
        }
        Ok(Self(count))
    }
}
#[derive(Default)]
pub(super) enum Field<'a, O = Discard, A = Count> {
    #[default]
    Missing,
    Null,
    True,
    OtherScalar,
    Unsigned(u64),
    Text(Cow<'a, str>),
    Object(O),
    Array(A),
}
impl<O, A> Field<'_, O, A> {
    pub fn text(&self) -> Option<&str> {
        if let Self::Text(s) = self {
            Some(s)
        } else {
            None
        }
    }
    pub fn object(&self) -> Option<&O> {
        if let Self::Object(o) = self {
            Some(o)
        } else {
            None
        }
    }
    pub fn array(&self) -> Option<&A> {
        if let Self::Array(a) = self {
            Some(a)
        } else {
            None
        }
    }
    pub fn present(&self) -> bool {
        !matches!(self, Self::Missing)
    }
    pub fn nonnull(&self) -> bool {
        self.present() && !matches!(self, Self::Null)
    }
}

impl<'de: 'a, 'a, O: Deserialize<'de>, A: Elements<'de>> Visitor<'de> for Field<'a, O, A> {
    type Value = Self;
    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("JSON")
    }
    fn visit_unit<E>(self) -> Result<Self, E> {
        Ok(Self::Null)
    }
    fn visit_bool<E>(self, value: bool) -> Result<Self, E> {
        Ok(if value { Self::True } else { Self::OtherScalar })
    }
    fn visit_i64<E>(self, _: i64) -> Result<Self, E> {
        Ok(Self::OtherScalar)
    }
    fn visit_u64<E>(self, value: u64) -> Result<Self, E> {
        Ok(Self::Unsigned(value))
    }
    fn visit_f64<E>(self, _: f64) -> Result<Self, E> {
        Ok(Self::OtherScalar)
    }
    fn visit_borrowed_str<E>(self, s: &'de str) -> Result<Self, E> {
        Ok(Self::Text(Cow::Borrowed(s)))
    }
    fn visit_str<E>(self, s: &str) -> Result<Self, E> {
        Ok(Self::Text(Cow::Owned(s.to_owned())))
    }
    fn visit_map<M: MapAccess<'de>>(self, map: M) -> Result<Self, M::Error> {
        O::deserialize(MapAccessDeserializer::new(map)).map(Self::Object)
    }
    fn visit_seq<S: SeqAccess<'de>>(self, seq: S) -> Result<Self, S::Error> {
        A::read(seq).map(Self::Array)
    }
}
impl<'de: 'a, 'a, O: Deserialize<'de>, A: Elements<'de>> Deserialize<'de> for Field<'a, O, A> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_any(Self::Missing)
    }
}

pub(super) struct Members<T>(pub T);

impl<'de, T: Default + Visitor<'de, Value = Self>> Deserialize<'de> for Members<T> {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        d.deserialize_map(T::default())
    }
}

#[derive(Deserialize)]
pub(super) struct Key<'a>(#[serde(borrow)] pub Cow<'a, str>);

// Derived structs normally reject duplicate fields. Apply members in source
// order so the last occurrence wins, including when it has the wrong type.
macro_rules! fields {
    ($name:ident { $($key:literal => $field:ident : $ty:ty),* $(,)? }) => {
        #[derive(Default, serde::Deserialize)]
        #[serde(from = "Members<Self>", bound(deserialize = "'de: 'a"))]
        struct $name<'a> { $($field: $ty),* }
        impl<'a> From<Members<Self>> for $name<'a> {
            fn from(m: Members<Self>) -> Self { m.0 }
        }
        impl<'de: 'a, 'a> serde::de::Visitor<'de> for $name<'a> {
            type Value = Members<Self>;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("an object")
            }
            fn visit_map<M: serde::de::MapAccess<'de>>(mut self, mut map: M) -> Result<Self::Value, M::Error> {
                while let Some(input::Key(key)) = map.next_key()? {
                    match key.as_ref() {
                        $($key => self.$field = map.next_value()?,)*
                        _ => { map.next_value::<input::Discard>()?; }
                    }
                }
                Ok(Members(self))
            }
        }
    };
}
pub(super) use fields;
