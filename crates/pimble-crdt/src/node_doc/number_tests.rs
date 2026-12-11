//! Numbers in a node document's `data`, as yrs 0.28 stores them: an integer
//! as `Number::Int`, anything else as `Number::Float`, and a document written
//! by yrs 0.27 (every whole number a double) read the same way.

use serde_json::json;
use yrs::{Any, Map, Number, Transact};

use super::*;

/// Integer plugin data saved to bytes and loaded again reads back as the
/// same integers, at the yrs level and as JSON; a whole float written as
/// `Number::Float` reads as the same value.
///
/// yrs 0.28 writes an integer past the 32-bit range as a double when a
/// double holds it exactly, so `large` comes back as `Number::Float` with
/// the integer's exact value, and reads as that integer.
#[test]
fn integer_data_round_trips_through_bytes_as_integers() {
    const COUNTS: [(&str, i64); 6] = [
        ("small", 3),
        ("negative", -7),
        ("large", 5_000_000_000),
        // Past 2^53, and no double holds it: lib0's 64-bit integer tag.
        ("past_a_double", 9_007_199_254_740_993),
        ("almost_max", i64::MAX - 1),
        ("min", i64::MIN),
    ];
    let counts: serde_json::Map<String, serde_json::Value> = COUNTS.iter().map(|(k, v)| (k.to_string(), json!(v))).collect();
    let mut doc = NodeDoc::new();
    doc.init("document", "Note", None, "2026-12-11T00:00:00Z").unwrap();
    doc.set_data("counts", &serde_json::Value::Object(counts.clone())).unwrap();
    {
        let data = doc.data_root();
        let mut txn = doc.ydoc().transact_mut();
        data.insert(&mut txn, "whole_float", Any::Number(Number::Float(2.0)));
    }
    let loaded = NodeDoc::load(&doc.save()).unwrap();

    let data = loaded.data_root();
    let txn = loaded.ydoc().transact();
    let Some(yrs::Out::YMap(stored)) = data.get(&txn, "counts") else { panic!("counts is not a map") };
    for (key, want) in COUNTS {
        match stored.get(&txn, key) {
            Some(yrs::Out::Any(Any::Number(n))) => assert_eq!(n.as_i64(), Some(want), "{key}: {n:?}"),
            other => panic!("{key} read back as {other:?}"),
        }
    }
    // Within 32 bits an integer keeps its kind too.
    assert!(matches!(stored.get(&txn, "small"), Some(yrs::Out::Any(Any::Number(Number::Int(3))))));
    match data.get(&txn, "whole_float") {
        Some(yrs::Out::Any(Any::Number(n))) => {
            assert_eq!(n.as_f64(), Some(2.0));
            assert_eq!(n.as_i64(), Some(2));
        }
        other => panic!("whole_float read back as {other:?}"),
    }
    drop(txn);

    let json = loaded.data_json();
    assert_eq!(json["counts"], serde_json::Value::Object(counts));
    for (key, _) in COUNTS {
        assert!(json["counts"][key].is_i64(), "{key}: {}", json["counts"][key]);
    }
    assert_eq!(json["whole_float"], json!(2));
}

/// The `data` root holding raw values, saved and loaded again: what this
/// version writes (`Number::Int` for an integer) beside what yrs 0.27 wrote
/// (every whole number a double, which reads back as `Number::Float`).
fn data_with_raw(values: &[(&str, Any)]) -> NodeDoc {
    let doc = NodeDoc::new();
    let data = doc.data_root();
    let mut txn = doc.ydoc().transact_mut();
    for (key, value) in values {
        data.insert(&mut txn, *key, value.clone());
    }
    drop(txn);
    NodeDoc::load(&doc.save()).unwrap()
}

#[test]
fn whole_numbers_in_data_read_as_integers_whoever_wrote_them() {
    const SAFE: f64 = 9_007_199_254_740_991.0; // 2^53 - 1
    let doc = data_with_raw(&[
        ("number", Any::Number(Number::Float(3.0))),
        ("bigint", Any::Number(Number::Int(3))),
        ("negative", Any::Number(Number::Float(-7.0))),
        ("negative_int", Any::Number(Number::Int(-7))),
        ("zero", Any::Number(Number::Float(-0.0))),
        ("fraction", Any::Number(Number::Float(3.5))),
        ("safe", Any::Number(Number::Float(SAFE))),
        ("minus_safe", Any::Number(Number::Float(-SAFE))),
        ("past_safe", Any::Number(Number::Float(SAFE + 1.0))),
        ("minus_past_safe", Any::Number(Number::Float(-SAFE - 1.0))),
        ("big_bigint", Any::Number(Number::Int(i64::MAX))),
        ("past_i32", Any::Number(Number::Int(5_000_000_000))),
        ("past_2_63", Any::Number(Number::Float(1e19))),
        ("nan", Any::Number(Number::Float(f64::NAN))),
    ]);
    let data = doc.data_json();
    assert_eq!(data["number"], json!(3));
    assert_eq!(data["bigint"], json!(3));
    assert_eq!(data["negative"], json!(-7));
    assert_eq!(data["negative_int"], json!(-7));
    assert_eq!(data["past_i32"], json!(5_000_000_000_i64));
    assert_eq!(data["zero"], json!(0));
    assert_eq!(data["fraction"], json!(3.5));
    assert!(data["fraction"].is_f64());
    assert_eq!(data["safe"], json!(9_007_199_254_740_991_i64));
    assert_eq!(data["minus_safe"], json!(-9_007_199_254_740_991_i64));
    // A whole double is exactly one integer, past 2^53 too.
    assert_eq!(data["past_safe"], json!(9_007_199_254_740_992_i64));
    assert_eq!(data["minus_past_safe"], json!(-9_007_199_254_740_992_i64));
    // yrs 0.28 writes `i64::MAX` as the double 2^63 (its check that a double
    // holds the integer saturates), which no `i64` holds: it reads as a float.
    assert_eq!(data["big_bigint"].as_f64(), Some(9_223_372_036_854_775_808.0));
    assert!(data["big_bigint"].is_f64());
    assert_eq!(data["past_2_63"].as_f64(), Some(1e19));
    assert_eq!(data["nan"], json!(null));
    // A plugin's integer field takes what a newer peer wrote.
    assert_eq!(serde_json::from_value::<u32>(data["number"].clone()).unwrap(), 3);
    assert_eq!(serde_json::from_value::<f64>(data["fraction"].clone()).unwrap(), 3.5);
}

#[test]
fn a_plugin_s_float_stays_a_float_and_a_whole_float_reads_as_its_integer() {
    use super::{DataEdit::*, DataStep::*};
    let mut doc = NodeDoc::new();
    doc.set_data("v", &json!({"real": 3.5, "whole": 2.0, "int": 4})).unwrap();
    let loaded = NodeDoc::load(&doc.save()).unwrap();
    assert_eq!(loaded.data_json(), json!({"v": {"real": 3.5, "whole": 2, "int": 4}}));
    assert!(loaded.data_json()["v"]["real"].is_f64());
    // Setting what is there, as a float or as an integer, writes nothing.
    assert!(!doc.edit_data(&[Key("v"), Key("whole")], Set(&json!(2.0))).unwrap());
    assert!(!doc.edit_data(&[Key("v"), Key("whole")], Set(&json!(2))).unwrap());
    assert!(!doc.edit_data(&[Key("v"), Key("int")], Set(&json!(4.0))).unwrap());
    assert!(!doc.edit_data(&[Key("v"), Key("real")], Set(&json!(3.5))).unwrap());
    assert!(!doc.edit_data(&[Key("v")], Set(&json!({"real": 3.5, "whole": 2, "int": 4.0}))).unwrap());
    // A different value still writes.
    assert!(doc.edit_data(&[Key("v"), Key("real")], Set(&json!(3.25))).unwrap());
    assert!(doc.edit_data(&[Key("v"), Key("whole")], Set(&json!(2.5))).unwrap());
    assert!(doc.edit_data(&[Key("v")], Set(&json!({"real": 3.25, "whole": 2.5}))).unwrap());
}

#[test]
fn integers_past_a_double_are_never_taken_for_each_other() {
    use super::{DataEdit::*, DataStep::*};
    let mut doc = NodeDoc::new();
    doc.set_data("big", &json!(9_007_199_254_740_993_i64)).unwrap();
    assert_eq!(doc.data_json()["big"], json!(9_007_199_254_740_993_i64));
    // 2^53 + 1 and 2^53 are the same double, but different integers.
    assert!(doc.edit_data(&[Key("big")], Set(&json!(9_007_199_254_740_992_i64))).unwrap());
    assert_eq!(doc.data_json()["big"], json!(9_007_199_254_740_992_i64));
    // A whole float past 2^53 is exactly one integer, and reads as it (once
    // saved, yrs 0.28 writes both as the same double); a neighbouring integer
    // is still another value, and setting it writes.
    doc.set_data("big", &json!(9_007_199_254_740_992.0)).unwrap();
    assert_eq!(doc.data_json()["big"], json!(9_007_199_254_740_992_i64));
    assert!(!doc.edit_data(&[Key("big")], Set(&json!(9_007_199_254_740_992_i64))).unwrap());
    assert!(doc.edit_data(&[Key("big")], Set(&json!(9_007_199_254_740_993_i64))).unwrap());
    assert_eq!(doc.data_json()["big"], json!(9_007_199_254_740_993_i64));
}
