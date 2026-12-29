use ckdata::response::{Document, Number};
use extendr_api::{Result, prelude::*};

// R reserves the smallest signed integer for NA. Keep larger counts exact
// even when they exceed the precision of an R double.
fn integer(n: i128) -> Robj {
    if n > i32::MIN as i128 && n <= i32::MAX as i128 {
        (n as i32).into()
    } else if n.abs() <= 1 << 53 {
        (n as f64).into()
    } else {
        n.to_string().into()
    }
}

pub(super) fn value(data: Document) -> Result<Robj> {
    Ok(match data {
        Document::Object(object) => {
            let (names, fields): (Vec<_>, Vec<_>) = object.into_iter().unzip();
            let values = fields.into_iter().map(value).collect::<Result<Vec<_>>>()?;
            List::from_names_and_values(names, values)?.into()
        }
        Document::Array(items) => {
            List::from_values(items.into_iter().map(value).collect::<Result<Vec<_>>>()?).into()
        }
        Document::String(s) => s.into(),
        Document::Number(Number::PosInt(n)) => integer(n.into()),
        Document::Number(Number::NegInt(n)) => integer(n.into()),
        Document::Number(Number::Float(n)) => n.into(),
        Document::Bool(b) => b.into(),
        Document::Null => ().into_robj(),
    })
}
