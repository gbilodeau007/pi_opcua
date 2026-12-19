//! PLC data types (IEC 61131-3 / TIA Portal names) and how they map to OPC UA.
//!
//! This is the bridge between the PLC world (Bool, Int, DInt, Real, ...) and
//! OPC UA built-in types (Boolean, Int16, Int32, Float, ...). It is shared by the
//! server (to create variables) and the client (to turn typed text into values).

use std::fmt;
use std::str::FromStr;

use opcua::types::{DataTypeId, NodeId, UAString, Variant};
use serde::{Deserialize, Serialize};

/// A PLC elementary data type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub enum PlcType {
    Bool,
    Byte,
    Word,
    DWord,
    LWord,
    SInt,
    Int,
    DInt,
    LInt,
    USInt,
    UInt,
    UDInt,
    ULInt,
    Real,
    LReal,
    String,
}

impl PlcType {
    /// Every type, in display order.
    pub const ALL: [PlcType; 16] = [
        PlcType::Bool,
        PlcType::Byte,
        PlcType::Word,
        PlcType::DWord,
        PlcType::LWord,
        PlcType::SInt,
        PlcType::Int,
        PlcType::DInt,
        PlcType::LInt,
        PlcType::USInt,
        PlcType::UInt,
        PlcType::UDInt,
        PlcType::ULInt,
        PlcType::Real,
        PlcType::LReal,
        PlcType::String,
    ];

    /// The PLC name, e.g. `DInt`.
    pub fn name(self) -> &'static str {
        match self {
            PlcType::Bool => "Bool",
            PlcType::Byte => "Byte",
            PlcType::Word => "Word",
            PlcType::DWord => "DWord",
            PlcType::LWord => "LWord",
            PlcType::SInt => "SInt",
            PlcType::Int => "Int",
            PlcType::DInt => "DInt",
            PlcType::LInt => "LInt",
            PlcType::USInt => "USInt",
            PlcType::UInt => "UInt",
            PlcType::UDInt => "UDInt",
            PlcType::ULInt => "ULInt",
            PlcType::Real => "Real",
            PlcType::LReal => "LReal",
            PlcType::String => "String",
        }
    }

    /// The OPC UA built-in data type used for this PLC type.
    pub fn data_type_id(self) -> DataTypeId {
        match self {
            PlcType::Bool => DataTypeId::Boolean,
            PlcType::Byte | PlcType::USInt => DataTypeId::Byte,
            PlcType::SInt => DataTypeId::SByte,
            PlcType::Int => DataTypeId::Int16,
            PlcType::DInt => DataTypeId::Int32,
            PlcType::LInt => DataTypeId::Int64,
            PlcType::Word | PlcType::UInt => DataTypeId::UInt16,
            PlcType::DWord | PlcType::UDInt => DataTypeId::UInt32,
            PlcType::LWord | PlcType::ULInt => DataTypeId::UInt64,
            PlcType::Real => DataTypeId::Float,
            PlcType::LReal => DataTypeId::Double,
            PlcType::String => DataTypeId::String,
        }
    }

    /// The PLC type for an OPC UA data type node id (as read from a variable's
    /// `DataType` attribute). Unsigned types come back as the "number" names
    /// (USInt, UInt, ...), since OPC UA does not tell Byte and USInt apart.
    pub fn from_data_type(id: &NodeId) -> Option<PlcType> {
        if id.namespace != 0 {
            return None;
        }
        let n = match &id.identifier {
            opcua::types::Identifier::Numeric(n) => *n,
            _ => return None,
        };
        let t = match n {
            x if x == DataTypeId::Boolean as u32 => PlcType::Bool,
            x if x == DataTypeId::SByte as u32 => PlcType::SInt,
            x if x == DataTypeId::Byte as u32 => PlcType::USInt,
            x if x == DataTypeId::Int16 as u32 => PlcType::Int,
            x if x == DataTypeId::UInt16 as u32 => PlcType::UInt,
            x if x == DataTypeId::Int32 as u32 => PlcType::DInt,
            x if x == DataTypeId::UInt32 as u32 => PlcType::UDInt,
            x if x == DataTypeId::Int64 as u32 => PlcType::LInt,
            x if x == DataTypeId::UInt64 as u32 => PlcType::ULInt,
            x if x == DataTypeId::Float as u32 => PlcType::Real,
            x if x == DataTypeId::Double as u32 => PlcType::LReal,
            x if x == DataTypeId::String as u32 => PlcType::String,
            _ => return None,
        };
        Some(t)
    }

    /// The PLC type that matches a value already held in a variant.
    pub fn of_variant(v: &Variant) -> Option<PlcType> {
        Some(match v {
            Variant::Boolean(_) => PlcType::Bool,
            Variant::SByte(_) => PlcType::SInt,
            Variant::Byte(_) => PlcType::USInt,
            Variant::Int16(_) => PlcType::Int,
            Variant::UInt16(_) => PlcType::UInt,
            Variant::Int32(_) => PlcType::DInt,
            Variant::UInt32(_) => PlcType::UDInt,
            Variant::Int64(_) => PlcType::LInt,
            Variant::UInt64(_) => PlcType::ULInt,
            Variant::Float(_) => PlcType::Real,
            Variant::Double(_) => PlcType::LReal,
            Variant::String(_) => PlcType::String,
            _ => return None,
        })
    }

    /// Default (zero) value.
    pub fn default_value(self) -> Variant {
        match self {
            PlcType::String => Variant::String(UAString::from("")),
            _ => self.from_f64(0.0),
        }
    }

    /// Whether the type holds a number (everything but Bool and String).
    pub fn is_numeric(self) -> bool {
        !matches!(self, PlcType::Bool | PlcType::String)
    }

    /// Parse text into a value of this type.
    ///
    /// Accepts TRUE/FALSE/1/0/ON/OFF for Bool, decimal or `16#`/`0x` hex
    /// (and `2#`/`0b` binary) for integers, and decimal for Real/LReal.
    pub fn parse_value(self, text: &str) -> Result<Variant, String> {
        let t = text.trim();
        let bad = || format!("'{text}' is not a valid {}", self.name());
        match self {
            PlcType::Bool => match t.to_ascii_uppercase().as_str() {
                "TRUE" | "1" | "ON" => Ok(Variant::Boolean(true)),
                "FALSE" | "0" | "OFF" => Ok(Variant::Boolean(false)),
                _ => Err(bad()),
            },
            PlcType::Real => t.parse::<f32>().map(Variant::Float).map_err(|_| bad()),
            PlcType::LReal => t.parse::<f64>().map(Variant::Double).map_err(|_| bad()),
            PlcType::String => Ok(Variant::String(UAString::from(text))),
            _ => {
                let n = parse_int(t).ok_or_else(bad)?;
                self.from_i128(n)
                    .ok_or_else(|| format!("{text} is out of range for {}", self.name()))
            }
        }
    }

    /// Integer value checked against this type's range.
    pub fn from_i128(self, n: i128) -> Option<Variant> {
        fn fit<T: TryFrom<i128>>(n: i128) -> Option<T> {
            T::try_from(n).ok()
        }
        Some(match self {
            PlcType::Bool => Variant::Boolean(n != 0),
            PlcType::Byte | PlcType::USInt => Variant::Byte(fit(n)?),
            PlcType::SInt => Variant::SByte(fit(n)?),
            PlcType::Int => Variant::Int16(fit(n)?),
            PlcType::DInt => Variant::Int32(fit(n)?),
            PlcType::LInt => Variant::Int64(fit(n)?),
            PlcType::Word | PlcType::UInt => Variant::UInt16(fit(n)?),
            PlcType::DWord | PlcType::UDInt => Variant::UInt32(fit(n)?),
            PlcType::LWord | PlcType::ULInt => Variant::UInt64(fit(n)?),
            PlcType::Real => Variant::Float(n as f32),
            PlcType::LReal => Variant::Double(n as f64),
            PlcType::String => Variant::String(UAString::from(n.to_string())),
        })
    }

    /// A number converted to this type: rounded and clamped to the type's
    /// range for integers (used by the simulator).
    pub fn from_f64(self, x: f64) -> Variant {
        fn clamp(x: f64, lo: f64, hi: f64) -> f64 {
            if x.is_nan() {
                0.0
            } else {
                x.round().clamp(lo, hi)
            }
        }
        match self {
            PlcType::Bool => Variant::Boolean(x != 0.0),
            PlcType::Byte | PlcType::USInt => Variant::Byte(clamp(x, 0.0, u8::MAX as f64) as u8),
            PlcType::SInt => Variant::SByte(clamp(x, i8::MIN as f64, i8::MAX as f64) as i8),
            PlcType::Int => Variant::Int16(clamp(x, i16::MIN as f64, i16::MAX as f64) as i16),
            PlcType::DInt => Variant::Int32(clamp(x, i32::MIN as f64, i32::MAX as f64) as i32),
            PlcType::LInt => Variant::Int64(clamp(x, i64::MIN as f64, i64::MAX as f64) as i64),
            PlcType::Word | PlcType::UInt => Variant::UInt16(clamp(x, 0.0, u16::MAX as f64) as u16),
            PlcType::DWord | PlcType::UDInt => {
                Variant::UInt32(clamp(x, 0.0, u32::MAX as f64) as u32)
            }
            PlcType::LWord | PlcType::ULInt => {
                Variant::UInt64(clamp(x, 0.0, u64::MAX as f64) as u64)
            }
            PlcType::Real => Variant::Float(x as f32),
            PlcType::LReal => Variant::Double(x),
            PlcType::String => Variant::String(UAString::from(format!("{x}"))),
        }
    }
}

/// A variant as a number, if it holds one (Bool gives 0/1).
pub fn variant_as_f64(v: &Variant) -> Option<f64> {
    Some(match v {
        Variant::Boolean(b) => *b as u8 as f64,
        Variant::SByte(x) => *x as f64,
        Variant::Byte(x) => *x as f64,
        Variant::Int16(x) => *x as f64,
        Variant::UInt16(x) => *x as f64,
        Variant::Int32(x) => *x as f64,
        Variant::UInt32(x) => *x as f64,
        Variant::Int64(x) => *x as f64,
        Variant::UInt64(x) => *x as f64,
        Variant::Float(x) => *x as f64,
        Variant::Double(x) => *x,
        _ => return None,
    })
}

/// Convert a variant to another PLC type (used when a simulated tag mirrors a
/// tag of a different type).
pub fn convert_variant(v: &Variant, to: PlcType) -> Variant {
    if PlcType::of_variant(v) == Some(to) {
        return v.clone();
    }
    match (v, to) {
        (Variant::String(s), PlcType::String) => Variant::String(s.clone()),
        (_, PlcType::String) => Variant::String(UAString::from(format_variant(v))),
        (Variant::String(s), _) => to
            .parse_value(s.as_ref())
            .unwrap_or_else(|_| to.default_value()),
        _ => to.from_f64(variant_as_f64(v).unwrap_or(0.0)),
    }
}

/// Human-friendly text for a value: `TRUE`/`FALSE`, plain numbers, strings in
/// quotes.
pub fn format_variant(v: &Variant) -> String {
    match v {
        Variant::Empty => "<empty>".into(),
        Variant::Boolean(b) => if *b { "TRUE" } else { "FALSE" }.into(),
        Variant::String(s) => format!("'{}'", s.as_ref()),
        Variant::Float(x) => format!("{x}"),
        Variant::Double(x) => format!("{x}"),
        Variant::Array(a) => {
            let shown: Vec<String> = a.values.iter().take(8).map(format_variant).collect();
            let more = if a.values.len() > 8 { ", ..." } else { "" };
            format!("[{}{more}] ({} items)", shown.join(", "), a.values.len())
        }
        Variant::ExtensionObject(_) => "<structure>".into(),
        other => {
            let text = format!("{other}");
            if text.chars().count() > 80 {
                format!("{}...", text.chars().take(77).collect::<String>())
            } else {
                text
            }
        }
    }
}

/// Parse an integer in decimal, `16#FF` / `0xFF` hex, `2#1010` / `0b1010`
/// binary or `8#17` octal, with an optional sign and `_` separators.
pub fn parse_int(text: &str) -> Option<i128> {
    let s: String = text.trim().chars().filter(|c| *c != '_').collect();
    let (neg, s) = match s.strip_prefix('-') {
        Some(rest) => (true, rest.to_string()),
        None => (false, s.strip_prefix('+').unwrap_or(&s).to_string()),
    };
    let lower = s.to_ascii_lowercase();
    let (radix, digits) = if let Some(d) = lower.strip_prefix("16#").or(lower.strip_prefix("0x")) {
        (16, d)
    } else if let Some(d) = lower.strip_prefix("2#").or(lower.strip_prefix("0b")) {
        (2, d)
    } else if let Some(d) = lower.strip_prefix("8#").or(lower.strip_prefix("0o")) {
        (8, d)
    } else {
        (10, lower.as_str())
    };
    let n = i128::from_str_radix(digits, radix).ok()?;
    Some(if neg { -n } else { n })
}

impl fmt::Display for PlcType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

impl FromStr for PlcType {
    type Err = String;
    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let s = s.trim();
        PlcType::ALL
            .iter()
            .copied()
            .find(|t| t.name().eq_ignore_ascii_case(s))
            .or(match s.to_ascii_lowercase().as_str() {
                // OPC UA names are accepted too.
                "boolean" => Some(PlcType::Bool),
                "sbyte" => Some(PlcType::SInt),
                "int16" => Some(PlcType::Int),
                "uint16" => Some(PlcType::UInt),
                "int32" => Some(PlcType::DInt),
                "uint32" => Some(PlcType::UDInt),
                "int64" => Some(PlcType::LInt),
                "uint64" => Some(PlcType::ULInt),
                "float" => Some(PlcType::Real),
                "double" => Some(PlcType::LReal),
                _ => None,
            })
            .ok_or_else(|| {
                let names: Vec<&str> = PlcType::ALL.iter().map(|t| t.name()).collect();
                format!("unknown type '{s}' (use one of {})", names.join(", "))
            })
    }
}

impl TryFrom<String> for PlcType {
    type Error = String;
    fn try_from(s: String) -> Result<Self, Self::Error> {
        s.parse()
    }
}

impl From<PlcType> for String {
    fn from(t: PlcType) -> Self {
        t.name().to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_bools_and_ints() {
        assert_eq!(
            PlcType::Bool.parse_value("true").unwrap(),
            Variant::Boolean(true)
        );
        assert_eq!(
            PlcType::Bool.parse_value("0").unwrap(),
            Variant::Boolean(false)
        );
        assert_eq!(
            PlcType::Int.parse_value("-123").unwrap(),
            Variant::Int16(-123)
        );
        assert_eq!(
            PlcType::Word.parse_value("16#FFFF").unwrap(),
            Variant::UInt16(0xFFFF)
        );
        assert_eq!(
            PlcType::Byte.parse_value("0b1010").unwrap(),
            Variant::Byte(10)
        );
        assert!(PlcType::Int.parse_value("40000").is_err());
        assert!(PlcType::USInt.parse_value("-1").is_err());
        assert_eq!(
            PlcType::Real.parse_value("1.5").unwrap(),
            Variant::Float(1.5)
        );
    }

    #[test]
    fn type_names_round_trip() {
        for t in PlcType::ALL {
            assert_eq!(t.name().parse::<PlcType>().unwrap(), t);
            let dt: NodeId = t.data_type_id().into();
            let back = PlcType::from_data_type(&dt).unwrap();
            assert_eq!(back.data_type_id(), t.data_type_id());
        }
        assert_eq!("dint".parse::<PlcType>().unwrap(), PlcType::DInt);
        assert_eq!("Double".parse::<PlcType>().unwrap(), PlcType::LReal);
    }

    #[test]
    fn simulator_conversion_clamps() {
        assert_eq!(PlcType::Int.from_f64(1e9), Variant::Int16(i16::MAX));
        assert_eq!(PlcType::USInt.from_f64(-5.0), Variant::Byte(0));
        assert_eq!(PlcType::DInt.from_f64(2.6), Variant::Int32(3));
        assert_eq!(
            convert_variant(&Variant::Boolean(true), PlcType::Int),
            Variant::Int16(1)
        );
    }
}
