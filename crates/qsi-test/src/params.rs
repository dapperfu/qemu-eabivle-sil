// e200 fork only. Not an upstream QEMU file.

//! Scenario `parameters` and `${name}` substitution.
//!
//! A parameter is a scalar, or a generator drawn from the scenario's
//! seeded stream once per repetition:
//!
//! ```yaml
//! seed: 42
//! parameters:
//!   input_pin: "net:ADC1_AN6"
//!   level: 1.0V
//!   v_in: {uniform: [1.0V, 2.0V]}      # integer microvolts, inclusive
//!   glitch_at: {uniform: [10ms, 20ms]} # integer nanoseconds, inclusive
//!   edge: {choice: [rising, falling]}
//! ```
//!
//! Generators are drawn in the order the parameters are written, so a
//! seed and a repetition number fix every value. `$${` writes a literal
//! `${`. A reference to a parameter that does not exist is an error, not
//! an empty string.

use crate::rng::Rng;
use qsi_protocol::{parse_duration_ns, Microvolts};
use serde_yaml::{Mapping, Value};
use std::collections::BTreeMap;

/// Most nested `${}` references a parameter value may go through.
const MAX_DEPTH: usize = 8;

/// The values of one repetition, in the order they were written.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Parameters {
    order: Vec<String>,
    values: BTreeMap<String, Value>,
}

impl Parameters {
    /// Resolve `defs` (the scenario's `parameters` mapping), with
    /// `overrides` (from the command line) replacing definitions of the
    /// same name, drawing generators from `rng`.
    ///
    /// # Errors
    ///
    /// A non-string key, an unknown generator, a bad range or a
    /// reference to an undefined parameter; an override for a name the
    /// scenario does not define.
    pub fn resolve(
        defs: &Mapping,
        overrides: &BTreeMap<String, String>,
        rng: &mut Rng,
    ) -> Result<Self, String> {
        let mut out = Parameters::default();
        for (k, v) in defs {
            let name = k
                .as_str()
                .ok_or_else(|| format!("parameter name {k:?} is not a string"))?
                .to_string();
            if !valid_name(&name) {
                return Err(format!(
                    "parameter name {name} has characters other than letters, digits, _ and -"
                ));
            }
            // Draw even when overridden, so an override does not shift the
            // values of the parameters after it.
            let drawn = draw(&name, v, rng)?;
            let value = match overrides.get(&name) {
                Some(text) => scalar_from_text(text),
                None => drawn,
            };
            let value = match value {
                Value::String(s) => Value::String(out.substitute_str(&s, 0)?),
                other => other,
            };
            out.order.push(name.clone());
            out.values.insert(name, value);
        }
        for name in overrides.keys() {
            if !out.values.contains_key(name) {
                return Err(format!(
                    "--param {name}: the scenario has no parameter of that name"
                ));
            }
        }
        Ok(out)
    }

    /// The value of `name`, as text.
    pub fn get(&self, name: &str) -> Option<String> {
        self.values.get(name).map(scalar_text)
    }

    /// Every parameter as text, in the order written.
    pub fn as_pairs(&self) -> Vec<(String, String)> {
        self.order
            .iter()
            .map(|n| (n.clone(), scalar_text(&self.values[n])))
            .collect()
    }

    /// Replace `${name}` in every string of `tree`, except under its
    /// top-level `parameters` key. A string that is exactly one reference
    /// takes the parameter's YAML value, so `repeat: ${n}` stays a number.
    ///
    /// # Errors
    ///
    /// An undefined reference or an unterminated `${`.
    pub fn substitute_tree(&self, tree: &mut Value) -> Result<(), String> {
        match tree {
            Value::Mapping(map) => {
                for (k, v) in map.iter_mut() {
                    if k.as_str() == Some("parameters") {
                        continue;
                    }
                    self.substitute_value(v)?;
                }
                Ok(())
            }
            other => self.substitute_value(other),
        }
    }

    fn substitute_value(&self, v: &mut Value) -> Result<(), String> {
        match v {
            Value::String(s) => {
                if let Some(name) = whole_reference(s) {
                    let value = self
                        .values
                        .get(name)
                        .ok_or_else(|| format!("${{{name}}} is not a parameter"))?;
                    *v = value.clone();
                } else {
                    *s = self.substitute_str(s, 0)?;
                }
            }
            Value::Sequence(seq) => {
                for item in seq {
                    self.substitute_value(item)?;
                }
            }
            Value::Mapping(map) => {
                for (_, item) in map.iter_mut() {
                    self.substitute_value(item)?;
                }
            }
            Value::Tagged(t) => self.substitute_value(&mut t.value)?,
            Value::Null | Value::Bool(_) | Value::Number(_) => {}
        }
        Ok(())
    }

    /// `${name}` replaced in `text`.
    ///
    /// # Errors
    ///
    /// An undefined reference, an unterminated `${`, or references nested
    /// deeper than eight levels.
    pub fn substitute_str(&self, text: &str, depth: usize) -> Result<String, String> {
        if depth > MAX_DEPTH {
            return Err(format!("parameter references nest deeper than {MAX_DEPTH}"));
        }
        let mut out = String::with_capacity(text.len());
        let mut rest = text;
        while let Some(pos) = rest.find('$') {
            out.push_str(&rest[..pos]);
            let tail = &rest[pos..];
            if let Some(after) = tail.strip_prefix("$${") {
                out.push_str("${");
                rest = after;
            } else if let Some(after) = tail.strip_prefix("${") {
                let end = after
                    .find('}')
                    .ok_or_else(|| format!("unterminated ${{ in {text:?}"))?;
                let name = &after[..end];
                let value = self
                    .values
                    .get(name)
                    .ok_or_else(|| format!("${{{name}}} is not a parameter"))?;
                out.push_str(&self.substitute_str(&scalar_text(value), depth + 1)?);
                rest = &after[end + 1..];
            } else {
                out.push('$');
                rest = &tail[1..];
            }
        }
        out.push_str(rest);
        Ok(out)
    }
}

fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

fn whole_reference(s: &str) -> Option<&str> {
    let inner = s.strip_prefix("${")?.strip_suffix('}')?;
    if valid_name(inner) {
        Some(inner)
    } else {
        None
    }
}

fn scalar_from_text(text: &str) -> Value {
    match serde_yaml::from_str::<Value>(text) {
        Ok(v @ (Value::Bool(_) | Value::Number(_) | Value::String(_))) => v,
        _ => Value::String(text.to_string()),
    }
}

fn scalar_text(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::Null => String::new(),
        other => serde_yaml::to_string(other)
            .unwrap_or_default()
            .trim()
            .to_string(),
    }
}

fn draw(name: &str, def: &Value, rng: &mut Rng) -> Result<Value, String> {
    let Value::Mapping(map) = def else {
        return Ok(def.clone());
    };
    if map.len() != 1 {
        return Err(format!(
            "parameter {name}: a generator is one of uniform or choice"
        ));
    }
    let (k, v) = map.iter().next().expect("one entry");
    let list = v
        .as_sequence()
        .ok_or_else(|| format!("parameter {name}: the generator takes a list"))?;
    match k.as_str() {
        Some("uniform") => {
            if list.len() != 2 {
                return Err(format!("parameter {name}: uniform takes [low, high]"));
            }
            uniform(name, &list[0], &list[1], rng)
        }
        Some("choice") => {
            if list.is_empty() {
                return Err(format!("parameter {name}: choice of nothing"));
            }
            Ok(list[rng.index(list.len())].clone())
        }
        _ => Err(format!(
            "parameter {name}: unknown generator {k:?}; use uniform or choice"
        )),
    }
}

/// A quantity both ends of a `uniform` share.
enum Quantity {
    Ns(i64),
    Uv(i64),
    Int(i64),
}

fn quantity(v: &Value) -> Option<Quantity> {
    match v {
        Value::Number(n) => n.as_i64().map(Quantity::Int),
        Value::String(s) => {
            if let Ok(ns) = parse_duration_ns(s) {
                Some(Quantity::Ns(ns))
            } else if let Ok(uv) = Microvolts::parse(s) {
                Some(Quantity::Uv(uv.get()))
            } else {
                s.trim().parse::<i64>().ok().map(Quantity::Int)
            }
        }
        _ => None,
    }
}

fn uniform(name: &str, lo: &Value, hi: &Value, rng: &mut Rng) -> Result<Value, String> {
    let bad =
        || format!("parameter {name}: uniform needs two durations, two voltages or two integers");
    Ok(
        match (quantity(lo).ok_or_else(bad)?, quantity(hi).ok_or_else(bad)?) {
            (Quantity::Ns(a), Quantity::Ns(b)) => {
                Value::String(format!("{}ns", rng.range_i64(a, b)))
            }
            (Quantity::Uv(a), Quantity::Uv(b)) => {
                Value::String(format!("{}uV", rng.range_i64(a, b)))
            }
            (Quantity::Int(a), Quantity::Int(b)) => Value::Number(rng.range_i64(a, b).into()),
            _ => return Err(bad()),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn defs(yaml: &str) -> Mapping {
        serde_yaml::from_str(yaml).unwrap()
    }

    #[test]
    fn substitutes_and_nests() {
        let p = Parameters::resolve(
            &defs("pin: net:PA3\nalias: ${pin}\nn: 3\n"),
            &BTreeMap::new(),
            &mut Rng::new(0),
        )
        .unwrap();
        assert_eq!(p.get("alias").unwrap(), "net:PA3");
        let mut tree: Value =
            serde_yaml::from_str("a: ${alias}\nrepeat: ${n}\nx: [\"$${lit}\", \"p=${pin}\"]")
                .unwrap();
        p.substitute_tree(&mut tree).unwrap();
        assert_eq!(tree["a"], Value::from("net:PA3"));
        assert_eq!(tree["repeat"], Value::from(3));
        assert_eq!(tree["x"][0], Value::from("${lit}"));
        assert_eq!(tree["x"][1], Value::from("p=net:PA3"));
    }

    #[test]
    fn undefined_reference_is_an_error() {
        let p = Parameters::default();
        let mut tree: Value = serde_yaml::from_str("a: ${nope}").unwrap();
        assert!(p.substitute_tree(&mut tree).unwrap_err().contains("nope"));
        assert!(p.substitute_str("x ${open", 0).is_err());
    }

    #[test]
    fn generators_are_seeded() {
        let d =
            defs("v: {uniform: [1.0V, 2.0V]}\nt: {uniform: [10ms, 20ms]}\ne: {choice: [a, b, c]}");
        let a = Parameters::resolve(&d, &BTreeMap::new(), &mut Rng::new(9)).unwrap();
        let b = Parameters::resolve(&d, &BTreeMap::new(), &mut Rng::new(9)).unwrap();
        assert_eq!(a, b);
        let v = Microvolts::parse(&a.get("v").unwrap()).unwrap().get();
        assert!((1_000_000..=2_000_000).contains(&v));
        let t = parse_duration_ns(&a.get("t").unwrap()).unwrap();
        assert!((10_000_000..=20_000_000).contains(&t));
        assert!(["a", "b", "c"].contains(&a.get("e").unwrap().as_str()));
    }

    #[test]
    fn overrides_replace_and_must_exist() {
        let d = defs("v: {uniform: [1V, 2V]}\nw: {uniform: [1V, 2V]}");
        let mut o = BTreeMap::new();
        o.insert("v".to_string(), "3V".to_string());
        let base = Parameters::resolve(&d, &BTreeMap::new(), &mut Rng::new(1)).unwrap();
        let p = Parameters::resolve(&d, &o, &mut Rng::new(1)).unwrap();
        assert_eq!(p.get("v").unwrap(), "3V");
        // The override did not shift the next draw.
        assert_eq!(p.get("w"), base.get("w"));
        o.insert("zz".into(), "1".into());
        assert!(Parameters::resolve(&d, &o, &mut Rng::new(1)).is_err());
    }

    #[test]
    fn bad_generators() {
        let mut r = Rng::new(0);
        let none = BTreeMap::new();
        assert!(Parameters::resolve(&defs("v: {uniform: [1V, 2ms]}"), &none, &mut r).is_err());
        assert!(Parameters::resolve(&defs("v: {gauss: [1, 2]}"), &none, &mut r).is_err());
        assert!(Parameters::resolve(&defs("v: {choice: []}"), &none, &mut r).is_err());
        assert!(Parameters::resolve(&defs("\"a b\": 1"), &none, &mut r).is_err());
    }
}
