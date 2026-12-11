//! Numbers as yrs stores them, read as the `f64` a reader wants.
//!
//! yrs 0.28 holds a number as `Number::Int` or `Number::Float`. It writes an
//! integer as `Int`, and reads lib0's integer tag back as one; a document
//! written by yrs 0.27 holds every whole number a writer made from an `f64`
//! as a double, which reads back as `Float`. A reader that wants a number
//! takes both: matching one variant would miss what the other version wrote.

use yrs::{Any, Number, Out};

/// `n` as a double: an integer past 2^53 rounds to the nearest one, as
/// reading yrs 0.27's `BigInt` as a double did.
pub fn number_f64(n: Number) -> f64 {
    match n {
        Number::Int(i) => i as f64,
        Number::Float(f) => f,
    }
}

/// The number `any` holds, as a double; `None` when it holds something else.
pub fn any_f64(any: &Any) -> Option<f64> {
    match any {
        Any::Number(n) => Some(number_f64(*n)),
        _ => None,
    }
}

/// The number a read value holds, as a double; `None` when it is absent or
/// holds something else.
pub fn out_f64(out: Option<&Out>) -> Option<f64> {
    match out {
        Some(Out::Any(any)) => any_f64(any),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_kinds_read_as_the_same_double() {
        assert_eq!(any_f64(&Any::Number(Number::Int(3))), Some(3.0));
        assert_eq!(any_f64(&Any::Number(Number::Float(3.0))), Some(3.0));
        assert_eq!(any_f64(&Any::Number(Number::Float(2.5))), Some(2.5));
        assert_eq!(any_f64(&Any::Number(Number::Int(-7))), Some(-7.0));
        assert_eq!(any_f64(&Any::String("3".into())), None);
        assert_eq!(out_f64(Some(&Out::Any(Any::Number(Number::Int(4))))), Some(4.0));
        assert_eq!(out_f64(None), None);
    }
}
