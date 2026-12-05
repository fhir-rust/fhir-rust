//! The order in which a value serializes its members.
//!
//! FHIR® XML requires an element's children in the order its definition lists
//! them (R6.15), and the models declare their fields in that order. The writer
//! works from a `serde_json::Value`, whose map sorts its keys, so the order is
//! recorded here by serializing a second time. Only names and positions are
//! kept; the values come from the `Value`.

use ::serde::ser::{self, Serialize};

/// The shape of a serialized value, with object members in serialization order.
pub(super) enum Order {
    /// A scalar, or a position with nothing to order.
    Leaf,
    /// A sequence, item by item.
    Array(Vec<Order>),
    /// An object's members.
    Object(Vec<(String, Order)>),
}

impl Order {
    /// The order of `value`, or [`Order::Leaf`] if it does not serialize.
    pub(super) fn of<T: Serialize + ?Sized>(value: &T) -> Order {
        value.serialize(Recorder).unwrap_or(Order::Leaf)
    }

    /// The member named `key`.
    pub(super) fn member(&self, key: &str) -> &Order {
        match self {
            Order::Object(members) => members
                .iter()
                .find(|(name, _)| name == key)
                .map_or(&Order::Leaf, |(_, order)| order),
            _ => &Order::Leaf,
        }
    }

    /// The item at `index` of a sequence.
    pub(super) fn item(&self, index: usize) -> &Order {
        match self {
            Order::Array(items) => items.get(index).unwrap_or(&Order::Leaf),
            _ => &Order::Leaf,
        }
    }

    /// The member named `key`, to replace its order.
    pub(super) fn member_mut(&mut self, key: &str) -> Option<&mut Order> {
        match self {
            Order::Object(members) => members
                .iter_mut()
                .find(|(name, _)| name == key)
                .map(|(_, order)| order),
            _ => None,
        }
    }

    /// The item at `index`, to replace its order.
    pub(super) fn item_mut(&mut self, index: usize) -> Option<&mut Order> {
        match self {
            Order::Array(items) => items.get_mut(index),
            _ => None,
        }
    }

    /// The member names, in the order they were serialized.
    pub(super) fn names(&self) -> impl Iterator<Item = &str> {
        let members: &[(String, Order)] = match self {
            Order::Object(members) => members,
            _ => &[],
        };
        members.iter().map(|(name, _)| name.as_str())
    }
}

/// A failure reported by a `Serialize` implementation.
#[derive(Debug)]
pub(super) struct Failed;

impl std::fmt::Display for Failed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("serialization failed")
    }
}

impl std::error::Error for Failed {}

impl ser::Error for Failed {
    fn custom<T: std::fmt::Display>(_: T) -> Self {
        Failed
    }
}

struct Recorder;

/// A sequence or object being recorded. `variant` names the enum variant that
/// wraps it, for an externally tagged enum.
struct Open {
    items: Vec<Order>,
    members: Vec<(String, Order)>,
    key: Option<String>,
    variant: Option<&'static str>,
    sequence: bool,
}

impl Open {
    fn new(sequence: bool, variant: Option<&'static str>) -> Self {
        Open {
            items: Vec::new(),
            members: Vec::new(),
            key: None,
            variant,
            sequence,
        }
    }

    fn push_item<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Failed> {
        self.items.push(value.serialize(Recorder)?);
        Ok(())
    }

    fn push_member<T: Serialize + ?Sized>(&mut self, name: &str, value: &T) -> Result<(), Failed> {
        self.members
            .push((name.to_string(), value.serialize(Recorder)?));
        Ok(())
    }

    fn close(self) -> Order {
        let order = if self.sequence {
            Order::Array(self.items)
        } else {
            Order::Object(self.members)
        };
        wrap(self.variant, order)
    }
}

fn wrap(variant: Option<&'static str>, order: Order) -> Order {
    match variant {
        Some(name) => Order::Object(vec![(name.to_string(), order)]),
        None => order,
    }
}

macro_rules! scalars {
    ($($method:ident: $type:ty),* $(,)?) => {
        $(fn $method(self, _: $type) -> Result<Order, Failed> {
            Ok(Order::Leaf)
        })*
    };
}

impl ser::Serializer for Recorder {
    type Ok = Order;
    type Error = Failed;
    type SerializeSeq = Open;
    type SerializeTuple = Open;
    type SerializeTupleStruct = Open;
    type SerializeTupleVariant = Open;
    type SerializeMap = Open;
    type SerializeStruct = Open;
    type SerializeStructVariant = Open;

    scalars!(
        serialize_bool: bool, serialize_char: char, serialize_str: &str,
        serialize_bytes: &[u8], serialize_i8: i8, serialize_i16: i16,
        serialize_i32: i32, serialize_i64: i64, serialize_i128: i128,
        serialize_u8: u8, serialize_u16: u16, serialize_u32: u32,
        serialize_u64: u64, serialize_u128: u128, serialize_f32: f32,
        serialize_f64: f64,
    );

    fn serialize_none(self) -> Result<Order, Failed> {
        Ok(Order::Leaf)
    }

    fn serialize_some<T: Serialize + ?Sized>(self, value: &T) -> Result<Order, Failed> {
        value.serialize(self)
    }

    fn serialize_unit(self) -> Result<Order, Failed> {
        Ok(Order::Leaf)
    }

    fn serialize_unit_struct(self, _: &'static str) -> Result<Order, Failed> {
        Ok(Order::Leaf)
    }

    fn serialize_unit_variant(
        self,
        _: &'static str,
        _: u32,
        _: &'static str,
    ) -> Result<Order, Failed> {
        Ok(Order::Leaf)
    }

    fn serialize_newtype_struct<T: Serialize + ?Sized>(
        self,
        _: &'static str,
        value: &T,
    ) -> Result<Order, Failed> {
        value.serialize(self)
    }

    fn serialize_newtype_variant<T: Serialize + ?Sized>(
        self,
        _: &'static str,
        _: u32,
        variant: &'static str,
        value: &T,
    ) -> Result<Order, Failed> {
        Ok(wrap(Some(variant), value.serialize(self)?))
    }

    fn serialize_seq(self, _: Option<usize>) -> Result<Open, Failed> {
        Ok(Open::new(true, None))
    }

    fn serialize_tuple(self, _: usize) -> Result<Open, Failed> {
        Ok(Open::new(true, None))
    }

    fn serialize_tuple_struct(self, _: &'static str, _: usize) -> Result<Open, Failed> {
        Ok(Open::new(true, None))
    }

    fn serialize_tuple_variant(
        self,
        _: &'static str,
        _: u32,
        variant: &'static str,
        _: usize,
    ) -> Result<Open, Failed> {
        Ok(Open::new(true, Some(variant)))
    }

    fn serialize_map(self, _: Option<usize>) -> Result<Open, Failed> {
        Ok(Open::new(false, None))
    }

    fn serialize_struct(self, _: &'static str, _: usize) -> Result<Open, Failed> {
        Ok(Open::new(false, None))
    }

    fn serialize_struct_variant(
        self,
        _: &'static str,
        _: u32,
        variant: &'static str,
        _: usize,
    ) -> Result<Open, Failed> {
        Ok(Open::new(false, Some(variant)))
    }
}

macro_rules! sequence {
    ($trait:ident, $method:ident) => {
        impl ser::$trait for Open {
            type Ok = Order;
            type Error = Failed;

            fn $method<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Failed> {
                self.push_item(value)
            }

            fn end(self) -> Result<Order, Failed> {
                Ok(self.close())
            }
        }
    };
}

sequence!(SerializeSeq, serialize_element);
sequence!(SerializeTuple, serialize_element);
sequence!(SerializeTupleStruct, serialize_field);
sequence!(SerializeTupleVariant, serialize_field);

macro_rules! structure {
    ($trait:ident) => {
        impl ser::$trait for Open {
            type Ok = Order;
            type Error = Failed;

            fn serialize_field<T: Serialize + ?Sized>(
                &mut self,
                name: &'static str,
                value: &T,
            ) -> Result<(), Failed> {
                self.push_member(name, value)
            }

            fn end(self) -> Result<Order, Failed> {
                Ok(self.close())
            }
        }
    };
}

structure!(SerializeStruct);
structure!(SerializeStructVariant);

impl ser::SerializeMap for Open {
    type Ok = Order;
    type Error = Failed;

    fn serialize_key<T: Serialize + ?Sized>(&mut self, key: &T) -> Result<(), Failed> {
        // A map key is a string in JSON, which is the only form kept here.
        match ::serde_json::to_value(key) {
            Ok(::serde_json::Value::String(name)) => {
                self.key = Some(name);
                Ok(())
            }
            _ => Err(Failed),
        }
    }

    fn serialize_value<T: Serialize + ?Sized>(&mut self, value: &T) -> Result<(), Failed> {
        let name = self.key.take().ok_or(Failed)?;
        self.push_member(&name, value)
    }

    fn end(self) -> Result<Order, Failed> {
        Ok(self.close())
    }
}
